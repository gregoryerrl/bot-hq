import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { useQueryClient } from "@tanstack/react-query";
import { invoke } from "@tauri-apps/api/core";
import { useTauriQuery } from "./useInvoke";
import { usePromptcodes } from "./usePromptcodes";
import { draftKeyFor } from "../components/ChatInput";
import { isApproval, isTrayItem, type TrayRow } from "../components/HaltBanner";
import { useTrayStaging, stagedFor } from "../stores/trayStaging";
import type { StagedResponseView } from "../lib/bindings";
import { inTurn, picksDiffer, picksOver, stagedKey } from "../lib/staging";

/** A staged answer as the backend records it (rc3 D34). */
interface StagedPick {
  choice_id: string;
  picked: string;
}

/**
 * The session composer's wiring — what a page needs to put the classic
 * `ChatInput` under a session: the `#` and `/` pickers' reads, the Stage
 * toggle's backend state, and the send, stage, unstage, cancel and resume
 * paths. One implementation, called by the classic `SessionView` and by
 * Relay's session page, so the two can never send differently.
 *
 * Send: staged tray picks travel WITH the message as one user response
 * (`send_user_response`, answers recorded first, message last, one release);
 * without picks it is `broadcast_message`. A message never answers a card by
 * itself — only picks the user staged in the tray do.
 *
 * `trayRows` is the page's `list_session_tray` read (same key, so answering
 * anywhere invalidates both); the hook reads nothing a page already holds.
 */
export function useSessionComposer(sessionId: string, trayRows: TrayRow[]) {
  const queryClient = useQueryClient();

  // ideas.md 2026-08-24: the composer's `#` picker references internal
  // documents — THIS session's IPAV/custom docs (never another session's) and
  // the Context Library's agent-visible files. Picking inserts the reference
  // at pick time: a `(session doc: slug)` the agent resolves with
  // `session_doc_read`, or a CL file's absolute path the agent Reads verbatim.
  const { data: sessionDocs = [] } = useTauriQuery<
    { slug: string; phase: string | null }[]
  >("session_doc_search", { sessionId });
  const { data: clRows = [] } = useTauriQuery<
    {
      project_id: string;
      file_path: string;
      agent_visible: boolean;
      abs_path: string | null;
    }[]
  >("cl_index_search", {});
  // Keys are the TOKENS the box shows (round 13): always project-namespaced
  // for CL files (`#bot-hq/conventions.md`), `doc/<slug>` for this session's
  // docs — same-named files across projects stay tell-apart-able, and the
  // token round-trips to its expansion at Send.
  const docMentionables = useMemo(
    () => [
      ...sessionDocs.map((d) => ({
        key: `doc/${d.slug}`,
        label: d.phase ? `doc/${d.slug} (${d.phase})` : `doc/${d.slug}`,
        insert: `(session doc: ${d.slug})`,
      })),
      ...clRows
        .filter((r) => r.agent_visible && r.abs_path)
        .map((r) => ({
          key: `${r.project_id}/${r.file_path}`,
          label: `${r.project_id}/${r.file_path}`,
          insert: r.abs_path!,
        })),
    ],
    [sessionDocs, clRows],
  );
  const promptcodes = usePromptcodes();

  // rc3 D33: approvals are not parkable — they take the input slot. The gate
  // shows rows[0], and `tray_entries_for_session` is already `ORDER BY id ASC`,
  // so the row that has been blocking longest is the one asked first.
  const pendingApprovals = useMemo(
    () => trayRows.filter((r) => r.status === "pending" && isApproval(r)),
    [trayRows],
  );
  // rc3 D34: tray picks staged to travel with the next Send. Pruned against
  // the pending rows at Send time — a row answered or superseded elsewhere
  // must not be re-answered by a stale stage.
  const stagedMap = useTrayStaging((s) => stagedFor(s.staged, sessionId));
  const clearStaged = useTrayStaging((s) => s.clear);
  const handOver = useTrayStaging((s) => s.handOver);
  const currentPicks = useCallback(
    (from: Record<string, string> = stagedMap): StagedPick[] =>
      trayRows
        .filter(
          (r) => r.status === "pending" && isTrayItem(r) && from[r.choice_id],
        )
        .map((r) => ({ choice_id: r.choice_id, picked: from[r.choice_id]! })),
    [trayRows, stagedMap],
  );
  const stagedCount = useMemo(() => currentPicks().length, [currentPicks]);
  // Those on cards which only the user in person may answer (#151).
  const onlyYou = trayRows.filter(
    (r) => r.user_only_reason && currentPicks().some((p) => p.choice_id === r.choice_id),
  );
  // The backend has these now. A pick changed since the press stays held: its
  // new answer is not there.
  const taken = (picks: readonly StagedPick[]) => {
    const mine = stagedFor(useTrayStaging.getState().staged, sessionId);
    handOver(sessionId, picks.filter((p) => mine[p.choice_id] === p.picked).map((p) => p.choice_id));
  };

  // StageDeliverySync reads the slot once for the entire window.
  const { data: stagedResp = null, refetch: refetchStaged } = useTauriQuery<StagedResponseView | null>(
    "get_staged_response", { sessionId },
  );
  // A draft restored beside staged answers stays editable after a reload.
  // Answers staged on their own still have the existing Staged control.
  const [editingBeside, setEditingBeside] = useState<string | null>(null);
  useEffect(() => {
    const restored = localStorage.getItem(draftKeyFor(sessionId));
    setEditingBeside(previous => stagedResp && !stagedResp.text.trim() && (restored || previous === sessionId)
      ? sessionId : null);
  }, [sessionId, stagedResp]);
  const [localTick, setDeliveredTick] = useState(0);
  const deliveredTick = localTick + useTrayStaging((s) => s.delivered[sessionId] ?? 0);
  // Words that another box of this window took back leave this one, where it
  // shows that very response; two can hold the same words. No delivery: what
  // is staged beside them stays as it is.
  const [movedTick, setMovedTick] = useState(0);
  const shown = useRef<{ sessionId: string; id: string | null } | null>(null);
  useEffect(() => {
    // Answers left without a message put no words into the box.
    if (stagedResp?.text.trim()) shown.current = { sessionId, id: stagedResp.id ?? null };
  }, [sessionId, stagedResp]);
  const gone = useTrayStaging((s) => s.gone[sessionId]);
  useEffect(() => {
    if (!gone || shown.current?.sessionId !== sessionId || shown.current.id !== gone.id) return;
    shown.current = null;
    setMovedTick((t) => t + 1);
  }, [sessionId, gone]);
  // Picks staged AFTER the message was staged must ride too: re-stage with
  // the same text whenever the pick set changes while staged, so the backend
  // snapshot always equals what the tray shows as staged.
  //
  // **A DELIVERY also changes the pick set, and must not re-stage.** Delivery
  // calls `clearStaged`, which empties `stagedMap` and moves the key — so
  // this effect ran, saw the pick set shrink to zero beside a `stagedResp` the
  // refetch had not yet nulled, and re-staged the message that had just been
  // sent. That is why the composer would not stay clear: the box was not
  // refilling itself, the message was genuinely being put back. Guarded on the
  // tick rather than on `stagedResp` alone, so it does not depend on the
  // delivery handler's cache write winning a race with this render.
  //
  // **Keyed on the picks' VALUES, not their count** (round 12). The key used
  // to be `Object.keys(stagedMap).length`, so changing an already-staged
  // answer (option A, then B on the same row) never re-ran this — the backend
  // kept A and delivered A. `stagedKey` moves on add, remove AND change;
  // `picksDiffer` is the comparison (`lib/staging.ts`, tested).
  const stagedPicksKey = stagedKey(stagedMap);
  const deliveredAtRef = useRef(deliveredTick);
  // **Nobody pressed anything here**, so a pick on a card for the user alone
  // joins the staged response only by the press that made it just now. One they
  // left standing before waits for their own Send: another pick, or this page
  // opened again, does not take it along. It is held until the backend has it,
  // and written only over what is still staged: a message delivered meanwhile
  // is not staged anew, and the pick stays.
  const stagedBeforeRef = useRef<Record<string, string>>({});
  // Each with the run of the effect that added it. They go with it, also where
  // it failed: no later pick takes along one that was refused.
  const joiningRef = useRef(new Map<string, symbol>());
  // The picks undone here that the staged response can still hold.
  const undoneRef = useRef(new Set<string>());
  // What stands when a session's page opens was not picked just now. The page
  // can go from one session to another and stay.
  useEffect(() => {
    stagedBeforeRef.current = stagedMap;
    joiningRef.current.clear();
    undoneRef.current.clear();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [sessionId]);
  useEffect(() => {
    const before = stagedBeforeRef.current;
    stagedBeforeRef.current = stagedMap;
    const justDelivered = deliveredAtRef.current !== deliveredTick;
    deliveredAtRef.current = deliveredTick;
    const joining = joiningRef.current;
    const undone = undoneRef.current;
    for (const id of Object.keys(before)) undone.add(id);
    if (justDelivered) undone.clear();
    for (const id of Object.keys(stagedMap)) undone.delete(id);
    if (justDelivered || !stagedResp) joining.clear();
    if (justDelivered) return;
    if (!stagedResp) return;
    const run = Symbol();
    for (const p of currentPicks()) if (before[p.choice_id] !== p.picked) joining.set(p.choice_id, run);
    // The picks are read when it is this change's turn: another page of the
    // session can have staged an answer or taken one back since.
    const restage = async () => {
      const removed = new Set<string>();
      let previous: StagedPick[] = [];
      for (let attempt = 1; attempt <= 3; attempt++) {
        const now = await invoke<StagedResponseView | null>("get_staged_response", { sessionId });
        if (!now) return;
        // Delivery can prune an answered card and change the slot id between
        // read and write. Its event is queued behind us, so the tray can lag.
        for (const { choice_id } of previous) {
          if (!now.picks.some((p) => p.choice_id === choice_id)) removed.add(choice_id);
        }
        const { staged, held } = useTrayStaging.getState();
        const mine = stagedFor(staged, sessionId);
        const settled = (id: string) => removed.has(id) || trayRows.some((r) => r.choice_id === id && r.status !== "pending");
        const joins = currentPicks(mine).filter((p) =>
          !settled(p.choice_id) && (!held[sessionId]?.includes(p.choice_id) || joining.has(p.choice_id)),
        );
        const picks = picksOver(now.picks, joins, (id) => settled(id) || (undone.has(id) && !(id in mine)));
        try {
          if (picks.length === 0 && !now.text.trim()) {
            // Undoing the last answer leaves no response to deliver.
            await invoke("unstage_user_response", { sessionId, read: { held: now } });
            useTrayStaging.getState().tookBack(sessionId);
          } else if (picksDiffer(picks, now.picks)) {
            await invoke("stage_user_response", { sessionId, text: now.text, picks, read: { held: now } });
          }
        } catch (error) {
          if (attempt === 3) throw error;
          previous = now.picks;
          continue;
        }
        taken(joins);
        return;
      }
    };
    const joined = () => {
      for (const [id, by] of joining) if (by === run) joining.delete(id);
    };
    void inTurn(sessionId, () => restage().finally(joined))
      .catch(() => {})
      .then(() => refetchStaged());
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [stagedPicksKey, deliveredTick]);

  /** The props `ChatInput` takes from the session's composer state; the page
   *  adds its own (activity, busy labels, mentionables, pause line, close). */
  const inputProps = {
    draftKey: draftKeyFor(sessionId),
    sessionId,
    docMentionables,
    promptcodes,
    savePastedImage: async (bytes: Uint8Array, ext: string) =>
      // Vec<u8> crosses the IPC as a plain number array.
      await invoke<string>("save_pasted_file", {
        sessionId,
        bytes: Array.from(bytes),
        ext,
      }),
    stagedAnswers: stagedCount,
    onlyYou: onlyYou[0],
    staged: !!stagedResp && (!!stagedResp.text.trim() || editingBeside !== sessionId),
    stagedText: stagedResp?.text ?? null,
    // The box empties at either.
    deliveredTick: deliveredTick + movedTick,
    onStage: async (text: string) => {
      // Snapshot the currently staged tray picks with the message — the same
      // set a Send would carry (rc3 D34); the effect above re-stages if the
      // set changes while staged.
      const picks = currentPicks();
      try {
        await inTurn(sessionId, async () => {
          const now = await invoke<StagedResponseView | null>("get_staged_response", { sessionId });
          // Staged from another page of the session since this one read it.
          if (text && now?.text.trim()) throw new Error("a message is staged already");
          await invoke("stage_user_response", {
            sessionId,
            text: text || (now?.text ?? ""),
            picks: picksOver(now?.picks ?? [], picks),
            read: { held: now },
          });
          // Delivery waits its turn behind this press. Mark only a successful
          // write, before the refetch that may already see an empty slot.
          useTrayStaging.getState().markBox(sessionId, true);
          taken(picks);
        });
      } finally {
        await refetchStaged();
      }
    },
    onUnstage: async (saveDraft?: () => void) => {
      try {
        // After a change that is on its way, which would come back after it.
        await inTurn(sessionId, async () => {
          // What this page shows, whole, and nothing else: the box takes its
          // words for a draft again when this ends well, and words that were
          // delivered would be sent twice, those staged since be lost.
          const read = { held: stagedResp };
          const keep = stagedResp?.text.trim() && stagedResp.picks.length ? stagedResp : null;
          try {
            if (keep) {
              // After a reload these answers may exist only in the slot.
              // Keep their original picks and timestamps there, including
              // answers that only the user could give.
              await invoke("stage_user_response", { sessionId, text: "", picks: keep.picks, read });
            } else {
              await invoke("unstage_user_response", { sessionId, read });
            }
          } catch (e) {
            const now = await invoke<StagedResponseView | null>("get_staged_response", { sessionId });
            if (now) throw e;
            // The words the box shows have left it, as at a delivery: editable
            // again, they would be sent a second time.
            useTrayStaging.getState().tookBack(sessionId);
            setDeliveredTick((t) => t + 1);
            throw new Error("nothing is staged any more: it was delivered, or taken back elsewhere");
          }
          if (keep) {
            // Delivery must see no message, but a pick change still needs
            // a slot to edit even if the refresh fails. The pick effect
            // reads the actual slot and its new id before writing.
            const key = ["get_staged_response", { sessionId }];
            await queryClient.cancelQueries({ queryKey: key });
            queryClient.setQueryData(key, { ...keep, text: "" });
            useTrayStaging.getState().tookBack(sessionId);
            setEditingBeside(sessionId);
            saveDraft?.();
            return;
          }
          useTrayStaging.getState().tookBack(sessionId);
          saveDraft?.();
          // Those another page staged meanwhile too.
          const mine = stagedFor(useTrayStaging.getState().staged, sessionId);
          handOver(sessionId, trayRows.filter((r) => r.user_only_reason && mine[r.choice_id]).map((r) => r.choice_id), false);
        });
        joiningRef.current.clear();
      } finally {
        await refetchStaged();
      }
    },
    onSend: async (text: string) => {
      // rc3 D34: staged answers travel WITH the message as one user response
      // — answers recorded first, message last, one release.
      const picks = currentPicks();
      if (picks.length > 0) {
        await invoke("send_user_response", { sessionId, text, picks });
        handOver(sessionId, picks.map((p) => p.choice_id));
        clearStaged(sessionId);
        await queryClient.invalidateQueries({
          queryKey: ["list_session_tray", { sessionId }],
        });
      } else {
        await invoke("broadcast_message", { sessionId, text });
      }
    },
    onCancel: async () => {
      await invoke("cancel_session_turn", { sessionId });
    },
    onResume: async () => {
      await invoke("resume_session", { sessionId });
    },
  };

  return { pendingApprovals, stagedResp, inputProps };
}

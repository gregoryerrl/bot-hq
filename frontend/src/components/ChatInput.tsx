import { useEffect, useLayoutEffect, useRef, useState } from "react";
import { Button } from "./ui/Button";
import { Textarea } from "./ui/Textarea";
import { ErrorBanner } from "./ErrorBanner";
import { errorMessage } from "../hooks/useInvoke";
import { cn } from "../lib/cn";
import { authorColorClass } from "./authorColor";
import { UNKNOWN_PARTICIPANT } from "../lib/participants";
import {
  anyBusy,
  isLocked,
  useActivityStore,
  type AgentBusy,
  type SessionActivity,
} from "../stores/activity";
import { CHAT_PAGE, useChatStore } from "../stores/chat";
import { useStageRetry, useTrayStaging } from "../stores/trayStaging";
import { uriListToPaths } from "../lib/filePaste";
import { runningTool } from "../lib/runningTool";
import {
  expandComposerTokens,
  insideBacktickSpan,
  tokenSegments,
} from "../lib/tokenExpand";
import { CheckIcon, PauseIcon } from "./icons";
import { Chip } from "./ui/Chip";
import { ONLY_YOU_REFUSED, useOnlyYou } from "../relay/onlyYou";

/** One participant the `@` picker can insert (rc3 D17). */
type Mentionable = {
  /** What goes in the text, after the `@`. The backend parses this. */
  slug: string;
  /** What the user reads — the display rule's `ROLE · Model`. */
  label: string;
};

/** One row any sigil picker can offer: what to read, what to insert. */
type PickerItem = {
  /** The short handle after the sigil (`@slug` / `#doc-slug` / `/code`) —
   *  matched by prefix, printed as the mono hint. */
  key: string;
  /** What the user reads — role · model, a doc title, a code's first line. */
  label: string;
  /** The text the pick puts in the box (a trailing space is added for it). */
  insert: string;
};

/**
 * The sigil-token the caret is sitting in, or `null`.
 *
 * Generalized from the `@` walker (rc3 D17) for `#` documents and `/`
 * promptcodes — same walk, same boundaries, so the three pickers cannot
 * drift: walks BACK from the caret to the nearest sigil in `sigils`, giving
 * up at whitespace — `@adv|` is a live token and `@adv thoughts|` is not,
 * which is what makes a picker close by itself once the user moves on.
 *
 * The boundary rule matches the backend parser (`core::mentions`) rather than
 * approximating it: a sigil preceded by an alphanumeric is part of a word —
 * an email address for `@`, a path segment for `/`, `issue#5` for `#` — and
 * offering a picker there would suggest bot-hq is about to do something it
 * will not.
 */
function activeToken(
  text: string,
  caret: number,
  sigils: string,
): { sigil: string; start: number; query: string } | null {
  let i = caret;
  while (i > 0) {
    const ch = text[i - 1];
    if (sigils.includes(ch)) {
      const before = i >= 2 ? text[i - 2] : undefined;
      // `/` opens only at start-of-text or after whitespace (e052ae77): the
      // not-alphanumeric rule admitted `.`/`~`/`(`, so typing a path like
      // `./test` opened the picker over a segment that must stay a path.
      // Mirrors `expandComposerTokens` exactly — picker and expander must
      // agree on what is a token.
      if (ch === "/") {
        if (before !== undefined && !/\s/.test(before)) return null;
      } else if (before !== undefined && /[a-zA-Z0-9]/.test(before)) {
        return null;
      }
      return { sigil: ch, start: i - 1, query: text.slice(i, caret) };
    }
    if (/\s/.test(ch)) return null;
    i -= 1;
  }
  return null;
}

/**
 * Participants whose slug, or any WORD of whose label, starts with what has
 * been typed so far.
 *
 * **Word-prefix rather than substring**, which is not a detail: the label
 * carries the model (`EYES · Claude Opus 5`), so a substring match on `@e`
 * would offer every participant running Claud**e** — and the first of them,
 * not the one whose slug is `eyes`, is what Enter would then insert. Matching
 * the label at all is still worth it, because the user reads `EYES` and
 * `DeepSeek`, never the slug.
 */
function matchPickerItems(all: PickerItem[], query: string): PickerItem[] {
  const q = query.toLowerCase();
  if (!q) return all;
  return all.filter((m) => {
    if (m.key.toLowerCase().startsWith(q)) return true;
    return m.label
      .toLowerCase()
      .split(/[^a-z0-9]+/)
      .some((word) => word.startsWith(q));
  });
}

interface ChatInputProps {
  placeholder?: string;
  /** The send button's words, for a page where another composer stands beside
   *  this one and each must say where it sends. */
  sendLabel?: string;
  onSend: (text: string) => Promise<void> | void;
  /**
   * This session's participants, for the `@` picker (rc3 **D17**).
   *
   * **A picker rather than free text, and that is the design rather than a
   * nicety**: mentioning somebody who is not in the session becomes impossible
   * to EXPRESS, instead of an error to detect and report. Left undefined the
   * textarea behaves exactly as before — typing `@` opens nothing — which is
   * what every surface that is not a session chat wants.
   */
  mentionables?: Mentionable[];
  /**
   * Internal documents the `#` picker can reference — this session's IPAV /
   * custom docs and the Context Library's files (ideas.md, 2026-08-24). Picking
   * one inserts its `insert` text: an absolute path for a CL file (agents Read
   * it), a `(session doc: slug)` reference for a session doc (agents hold
   * `session_doc_read`). Insertion happens at pick time — what you see in the
   * box is exactly what sends; nothing expands later. Absent or empty, `#`
   * opens nothing.
   */
  docMentionables?: PickerItem[];
  /**
   * User-configured `/` promptcodes (Settings → Promptcodes; ideas.md,
   * 2026-08-24): short codes for prompts typed often. Picking one REPLACES the
   * token with the full prompt text — the box shows exactly what will send,
   * nothing expands later. Absent or empty, `/` opens nothing (so `foo/bar`
   * and `./bin` never summon a picker: a sigil preceded by an alphanumeric is
   * part of a word, and a query matching no code renders no listbox).
   */
  promptcodes?: { code: string; prompt: string }[];
  /**
   * Save clipboard IMAGE bytes and return the absolute path to insert
   * (ideas.md 2026-08-24 — paste files into the box). Supplied by the parent
   * because saving needs the session id; without it an image paste is ignored.
   * File paths (Finder copy, drag-drop) need no saving — they insert directly.
   */
  savePastedImage?: (bytes: Uint8Array, ext: string) => Promise<string>;
  /**
   * The session's activity. While `busy`/`cancelling` the textarea stays
   * writable but the submit slot becomes **Stage** (queued for the next turn
   * boundary) beside a turn-status line (which participants are working) and
   * Pause — the one interrupt. `idle` / `awaiting_user` show the textarea +
   * Send.
   */
  activity?: SessionActivity;
  /** Per-participant busy flags, for the turn-status line. The collapsed
   *  `activity` says "someone is busy"; this says which participants. */
  busy?: AgentBusy;
  /** rc3 D34: how many tray picks are staged to travel with this Send. When
   *  > 0, Send is enabled with an empty box — answering without commentary is
   *  a complete response — and a chip says what rides along. */
  stagedAnswers?: number;
  /** One of those cards that only the user in person may answer, if any is:
   *  then Send and Stage, which hand the answer over, take only their press. */
  onlyYou?: Parameters<typeof useOnlyYou>[0];
  /** Busy-map key -> what to PRINT for it (rc3 D10: `ROLE · Model`, never an
   *  agent name). `SessionView` resolves it through the session's roster.
   *  Without it the status line has no roster to consult and says so, rather
   *  than printing the internal key it happens to hold. */
  busyLabel?: (key: string) => string;
  /** Busy-map key -> the participant's slug. The busy map is slot-keyed
   *  (`#slot0`) and chat rows are authored by slug, so the status line's turn
   *  age, tool count and running tool are looked up through this. */
  busySlug?: (key: string) => string;
  /** Roster slot -> hue (rc3 D20), so two participants of one role are told
   *  apart by colour as well as by their ordinal. */
  authorHues?: Record<string, string>;
  /** Pause the in-flight turn (the Stop button — interrupts the agents and
   *  lands the session in `paused`). Without it a locked session shows the
   *  status line but no Stop. */
  onCancel?: () => Promise<void> | void;
  /** Resume a paused session (the paused bar's Resume button). The backend
   *  releases the latch, nudges the agents, and flushes anything held. */
  onResume?: () => Promise<void> | void;
  /** Who took the Pause and when (#199, `pausedByLine`): "by you at …";
   *  absent while it is unknown or held in memory only. */
  pausedBy?: string | null;
  /** Open the force-close flow from the paused bar (the parent owns the
   *  confirm dialog — same flow as the header ✕). */
  onClose?: () => void;
  /**
   * localStorage key for draft persistence. When set, the in-progress text
   * survives unmounts (navigating to another session / app restart): seeded
   * on mount, written through on change, cleared on successful send. The
   * parent must remount this component when the key changes (`key={...}`) —
   * the seed is a lazy initializer, not an effect.
   */
  draftKey?: string;
  /**
   * The session this composer belongs to — lets the "is working" line count
   * the working participant's tool calls from the chat (feedback #44/#45).
   */
  sessionId?: string;
  /**
   * The Stage toggle (2026-08-15). While the ring runs the box stays
   * WRITABLE — composing was never the hazard; landing mid-turn was — and
   * the Send slot becomes **Stage**: toggled on, the message locks and the
   * backend delivers it at the next turn boundary together with the staged
   * tray answers, exactly like a typed Send. Untoggling makes it editable
   * again. Pause remains the only interrupt.
   */
  staged?: boolean;
  /** The staged text, for rehydrating the box after a reload. */
  stagedText?: string | null;
  /** Increments each time a staged response DELIVERS, or is found gone when it
   *  is taken back — clears the box and the draft. */
  deliveredTick?: number;
  onStage?: (text: string) => Promise<void> | void;
  onUnstage?: (saveDraft: () => void) => Promise<void> | void;
}

/**
 * The localStorage key a session's composer draft persists under.
 *
 * One function because two production sites need the SAME string and nothing
 * kept them equal: `SessionView` both passes it as `draftKey` and removes it
 * when a staged delivery lands. Changing the format at one site would leave the
 * other reading a key nobody writes, and the delivered-draft clear would stop
 * silently — the failure has no symptom until a user notices their message came
 * back. One restatement too many for a fact that must never disagree with
 * itself.
 */
export function draftKeyFor(sessionId: string): string {
  return `bothq:draft:${sessionId}`;
}

/** Suffix deriving the attachment-map key from a draft key — ONE literal, so
 *  ChatInput (which only has the generic `draftKey` prop) and Providers
 *  (which clears by session id) cannot drift apart. */
export const DRAFT_FILES_SUFFIX = ":files";

/** Where a session's attachment token→path map persists (cce52574): the
 *  sibling of its composer draft, cleared everywhere the draft is. */
export function draftFilesKeyFor(sessionId: string): string {
  return `${draftKeyFor(sessionId)}${DRAFT_FILES_SUFFIX}`;
}

/** Parse a persisted attachment map; garbage reads as "no attachments". */
function readAttachedFiles(key: string | undefined): PickerItem[] {
  if (!key) return [];
  try {
    const parsed = JSON.parse(localStorage.getItem(key) ?? "[]") as unknown;
    if (!Array.isArray(parsed)) return [];
    return parsed.filter(
      (f): f is PickerItem =>
        typeof f === "object" &&
        f !== null &&
        typeof (f as { key?: unknown }).key === "string" &&
        typeof (f as { insert?: unknown }).insert === "string",
    );
  } catch {
    return [];
  }
}

export function ChatInput({
  placeholder,
  sendLabel = "Send",
  onSend,
  mentionables,
  docMentionables,
  promptcodes,
  savePastedImage,
  activity,
  busy,
  stagedAnswers = 0,
  onlyYou,
  busyLabel,
  busySlug,
  authorHues,
  onCancel,
  onResume,
  pausedBy = null,
  onClose,
  draftKey,
  sessionId,
  staged = false,
  stagedText = null,
  deliveredTick = 0,
  onStage,
  onUnstage,
}: ChatInputProps) {
  const [value, setValue] = useState(() =>
    draftKey ? (localStorage.getItem(draftKey) ?? "") : "",
  );
  const [sending, setSending] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [cancelling, setCancelling] = useState(false);
  const [resuming, setResuming] = useState(false);
  const textareaRef = useRef<HTMLTextAreaElement>(null);
  // Where the caret is, tracked because the `@` picker is about the token the
  // caret sits IN — not the last one in the string. Editing an earlier mention
  // has to reopen the picker there.
  const [caret, setCaret] = useState(0);
  const [highlight, setHighlight] = useState(0);
  // Escape dismisses the picker without dismissing the token: the user keeps
  // typing a slug the roster does not hold, which is their right. Cleared
  // whenever the token itself changes, so the next `@` opens normally.
  const [pickerDismissed, setPickerDismissed] = useState(false);
  // Files the user dropped/pasted into this composer (round 13): each gets a
  // short `#name.ext` token in the box and this map carries it back to the
  // real path at Send/Stage. **Persisted beside the draft** (cce52574): the
  // draft text survives a remount — switching sessions is the user's normal
  // workflow — so a memory-only map left the restored `#token` pixel-identical
  // to a live one while silently sending literal prose. Restored lazily like
  // the draft itself; cleared wherever the draft is.
  const filesKey = draftKey ? `${draftKey}${DRAFT_FILES_SUFFIX}` : undefined;
  const [attachedFiles, setAttachedFiles] = useState<PickerItem[]>(() =>
    readAttachedFiles(filesKey),
  );

  // A sigil is live only while it has something to offer — with no roster,
  // `@` opens nothing, exactly as before; same rule for `#`.
  const sigils =
    (mentionables && mentionables.length > 0 ? "@" : "") +
    (docMentionables && docMentionables.length > 0 ? "#" : "") +
    (promptcodes && promptcodes.length > 0 ? "/" : "");
  const rawToken = sigils ? activeToken(value, caret, sigils) : null;
  // Backticks escape every sigil (round 13): typing `` `/n-verify` `` is the
  // user SHOWING the token, and a picker over it would say otherwise.
  const token =
    rawToken && !insideBacktickSpan(value, rawToken.start) ? rawToken : null;
  const tokenItems: PickerItem[] =
    token === null
      ? []
      : token.sigil === "@"
        ? (mentionables ?? []).map((m) => ({
            key: m.slug,
            label: m.label,
            insert: `@${m.slug}`,
          }))
        : token.sigil === "#"
          ? [...(docMentionables ?? []), ...attachedFiles]
          : (promptcodes ?? []).map((c) => {
              const firstLine = c.prompt.split("\n", 1)[0] ?? "";
              return {
                key: c.code,
                label:
                  firstLine.length > 60
                    ? `${firstLine.slice(0, 59)}…`
                    : firstLine,
                insert: c.prompt,
              };
            });
  const matches = token ? matchPickerItems(tokenItems, token.query) : [];
  // The highlight backdrop's segments (round 13, decorative): live tokens
  // chip, dead ones stay plain — same walk as the Send-time expander.
  const displaySegments = tokenSegments(
    value,
    (mentionables ?? []).map((m) => m.slug),
    [...(docMentionables ?? []), ...attachedFiles],
    promptcodes ?? [],
  );
  const highlightsRef = useRef<HTMLDivElement>(null);
  const syncHighlightScroll = () => {
    const el = textareaRef.current;
    const hl = highlightsRef.current;
    if (el && hl) hl.scrollTop = el.scrollTop;
  };
  const pickerOpen = !!token && matches.length > 0 && !pickerDismissed;
  const active = matches[Math.min(highlight, matches.length - 1)];

  // Somebody is working. The box stays WRITABLE (the Stage toggle,
  // 2026-08-15) — rc3 D33's rule was always about messages LANDING mid-turn,
  // not about composing — but nothing SENDS while locked: the submit slot
  // becomes Stage, delivery waits for a turn boundary, and Pause stays the
  // only interrupt.
  const locked = isLocked(activity, busy);
  // Once the turn actually stops (activity leaves busy/cancelling) drop the
  // local "Cancelling…" spinner. v1 has no explicit backend cancelling state
  // (it goes busy → idle), so this is the post-press feedback.
  useEffect(() => {
    if (!locked) setCancelling(false);
  }, [locked]);
  const { refuse, refused } = useOnlyYou(onlyYou);
  const [localStaging, setLocalStaging] = useState(false);
  const staging = useTrayStaging((s) => sessionId ? !!s.staging[sessionId] : localStaging);
  const setStaging = (pending: boolean) => {
    if (sessionId) useTrayStaging.getState().setStaging(sessionId, pending);
    else setLocalStaging(pending);
  };
  // The press has handed off this value. Keep it intact through the reply
  // and refetch, even if the turn ends and Stage becomes Send meanwhile.
  // The same while its staged words are on their way into another box.
  // While a delivery is being reconciled a refetch may already show an
  // empty slot. Its old text must not be submitted again.
  const retryDelivery = useStageRetry(sessionId);
  const checking = useTrayStaging((s) => !!sessionId && s.checking.has(sessionId));
  const moving = useTrayStaging((s) => !!sessionId && sessionId in s.moving) || checking;
  // A delivery can end the turn and empty the slot in the same render.
  // Keep the old text locked until clearing it and releasing the box commit
  // together. A tick that predates this mount must not erase a newer draft.
  const [clearedTick, setClearedTick] = useState(deliveredTick);
  const clearing = clearedTick !== deliveredTick;
  const boxReadOnly = staging || staged || moving || clearing;
  // A fast delivery can empty the slot before its event arrives. The first
  // edit releases this mark, so it guards submission but not editing.
  const awaitingDelivery = useTrayStaging((s) => !!sessionId && !!s.stagedBox[sessionId]);
  // A double click can hit Staged twice, or hit Send or Stage where Staged
  // just stood. The ref guards presses even before the button redraws.
  const takingBack = useRef(false);
  const [takeBackLocked, setTakeBackLocked] = useState(false);
  const releaseTimer = useRef<number>();
  useEffect(() => () => {
    takingBack.current = false;
    window.clearTimeout(releaseTimer.current);
  }, []);
  const submitBlocked = boxReadOnly || awaitingDelivery || takeBackLocked;
  // Rehydrate the box from the backend's staged content (a reload while
  // staged). Only while staged — the box is readOnly then, so this can never
  // fight the user's typing. Only with words: answers staged without a message
  // leave what stands here, which was not sent (R166-F1).
  //
  // This effect is CORRECT and is not what refilled the box after a delivery:
  // its deps are `[staged, stagedText]`, and during the post-delivery window
  // neither changes, so it does not run. (Checked by kill test — guarding it
  // against a "just delivered" flag changed nothing.) The box refilled because
  // the delivered message was genuinely re-staged behind it; see the re-stage
  // effect in `SessionView`.
  useEffect(() => {
    if (staged && stagedText?.trim() && stagedText !== value) {
      setValue(stagedText);
    }
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [staged, stagedText]);

  const handleStage = async () => {
    if (!onStage || submitBlocked) return;
    const text = value.trim();
    if (!text && stagedAnswers === 0) return;
    setStaging(true);
    setError(null);
    try {
      // The box keeps the tokens; what leaves the composer is expanded. The
      // staged snapshot is therefore the EXPANDED text (a reload-while-staged
      // rehydrates it — the deliverable, not the shorthand).
      await onStage(
        expandComposerTokens(
          text,
          [...(docMentionables ?? []), ...attachedFiles],
          promptcodes ?? [],
        ),
      );
      // The text stays in the (now read-only) box — it IS the staged message.
      // But the DRAFT key is dropped: from here the backend holds the text
      // (`stagedText` rehydrates the box after a reload), and the key was what
      // put a delivered message back in the box when the delivery happened
      // with this session's view unmounted — on the dashboard, or in another
      // session — where no `session:stage_delivered` handler could clear it
      // (issues.md #3, the "sometimes"). Nothing to persist means nothing to
      // resurrect; `handleUnstage` writes the draft back when editing resumes.
      if (draftKey) localStorage.removeItem(draftKey);
    } catch (err) {
      setError(errorMessage(err));
    } finally {
      setStaging(false);
    }
  };

  const handleUnstage = async () => {
    if (!onUnstage || checking || clearing || takingBack.current) return;
    takingBack.current = true;
    setTakeBackLocked(true);
    setError(null);
    try {
      // Save at acceptance, before editing resumes. A delayed refresh
      // must never write these words back over a later edit or deletion.
      await onUnstage(() => {
        if (draftKey && value) localStorage.setItem(draftKey, value);
      });
    } catch (err) {
      setError(errorMessage(err));
    } finally {
      // Start the delay after the reply, even on failure. Editing can
      // resume as soon as the words return, independently of this latch.
      if (takingBack.current) {
        releaseTimer.current = window.setTimeout(() => {
          takingBack.current = false;
          setTakeBackLocked(false);
        }, 400);
      }
    }
  };

  const handleCancel = async () => {
    if (!onCancel || cancelling) return;
    setCancelling(true);
    try {
      await onCancel();
    } catch (err) {
      setError(errorMessage(err));
      setCancelling(false);
    }
  };

  // The session is paused (Stop landed): textarea stays open for a steer, and
  // the paused bar offers Resume / Close.
  const paused = activity === "paused";
  // #216 A4: how the Pause stands — the bar says when a turn is still
  // stopping, or a runtime was not seen to stop, or one it ended to exit.
  const pauseDetail = useActivityStore((s) =>
    sessionId ? s.pauseDetailBySession[sessionId] : undefined,
  );
  const pausedLine =
    pauseDetail === "turn_in_flight"
      ? " — a turn is still stopping."
      : pauseDetail === "stopping"
        ? " — its stop is still settling."
        : pauseDetail === "exit_unconfirmed"
        ? " — a runtime was not seen to stop or to exit."
        : " — agents halted.";
  // Drop the local "Resuming…" latch once the backend leaves paused.
  useEffect(() => {
    if (!paused) setResuming(false);
  }, [paused]);

  const handleResume = async () => {
    if (!onResume || resuming) return;
    setResuming(true);
    try {
      await onResume();
    } catch (err) {
      setError(errorMessage(err));
      setResuming(false);
    }
  };

  /** Replace the token the caret is in with its CANONICAL TOKEN + a space —
   *  `@slug` / `#key` / `/code` — never the expansion (round 13, the user:
   *  "I want to see the actual `#filehere` and `/promptcodehere`"). The
   *  expansion happens once, at Send/Stage, in `expandComposerTokens`. */
  const insertItem = (item: PickerItem) => {
    if (!token || boxReadOnly) return;
    const inserted = `${token.sigil}${item.key} `;
    const next = `${value.slice(0, token.start)}${inserted}${value.slice(caret)}`;
    const at = token.start + inserted.length;
    updateValue(next);
    setCaret(at);
    setHighlight(0);
    // The caret move has to wait for React to write the new value, or the
    // browser puts it at the end of the old string.
    requestAnimationFrame(() => {
      const el = textareaRef.current;
      if (!el) return;
      el.focus();
      el.setSelectionRange(at, at);
    });
  };

  /** Insert text at the caret (drop/paste of file paths), keeping the box
   *  editable state rules: a staged (read-only) box refuses the insert. */
  const insertAtCaret = (text: string) => {
    if (!text || boxReadOnly) return;
    const el = textareaRef.current;
    const at = el?.selectionStart ?? value.length;
    const next = `${value.slice(0, at)}${text}${value.slice(at)}`;
    updateValue(next);
    const after = at + text.length;
    setCaret(after);
    requestAnimationFrame(() => {
      const box = textareaRef.current;
      if (!box) return;
      box.focus();
      box.setSelectionRange(after, after);
    });
  };
  const insertAtCaretRef = useRef(insertAtCaret);
  insertAtCaretRef.current = insertAtCaret;

  /** Register dropped/pasted paths and insert their short `#` tokens at the
   *  caret — the sigil look the user asked for, instead of raw paths. Keys
   *  are sanitized basenames, deduped with `-2`-style suffixes against both
   *  earlier attachments and the document list. */
  const attachPaths = (paths: string[]) => {
    if (paths.length === 0 || boxReadOnly) return;
    // Computed OUTSIDE the state updater (review note on 9a43c5b): the
    // updater must stay pure — the first cut ran the caret insert inside it,
    // which was safe only because the insert read `value` non-functionally.
    // Drops are user-paced, so the closure read of `attachedFiles` cannot
    // race a second attach in the same tick.
    const prev = attachedFiles;
    const taken = new Set<string>([
      ...prev.map((f) => f.key),
      ...(docMentionables ?? []).map((d) => d.key),
    ]);
    const added: PickerItem[] = [];
    for (const path of paths) {
      const existing = prev.find((f) => f.insert === path);
      if (existing) {
        added.push(existing);
        continue;
      }
      const base = (path.split("/").pop() || "file").replace(/\s+/g, "-");
      let key = base;
      for (let n = 2; taken.has(key); n += 1) {
        const dot = base.lastIndexOf(".");
        key = dot > 0 ? `${base.slice(0, dot)}-${n}${base.slice(dot)}` : `${base}-${n}`;
      }
      taken.add(key);
      added.push({ key, label: key, insert: path });
    }
    const fresh = added.filter((f) => !prev.includes(f));
    if (fresh.length > 0) {
      const next = [...prev, ...fresh];
      setAttachedFiles(next);
      if (filesKey) localStorage.setItem(filesKey, JSON.stringify(next));
    }
    insertAtCaretRef.current(`${added.map((f) => `#${f.key}`).join(" ")} `);
  };

  const attachPathsRef = useRef(attachPaths);
  attachPathsRef.current = attachPaths;

  // Files dragged onto the window insert as short tokens. Tauri v2 keeps
  // dragDropEnabled on (HTML5 drop never fires) and its event carries real OS
  // paths — the thing a DOM drop cannot give. Registered while the composer is
  // mounted; the gate and closed-session bars unmount it, so a drop only ever
  // lands here when the box is on screen. Dynamic import + catch: outside a
  // Tauri webview (vitest/jsdom) registration quietly does nothing.
  useEffect(() => {
    let cancelled = false;
    let unlisten: (() => void) | null = null;
    void (async () => {
      try {
        const { getCurrentWebview } = await import("@tauri-apps/api/webview");
        const un = await getCurrentWebview().onDragDropEvent((event) => {
          if (event.payload.type !== "drop") return;
          const paths = event.payload.paths ?? [];
          if (paths.length > 0) attachPathsRef.current(paths);
        });
        if (cancelled) un();
        else unlisten = un;
      } catch {
        // Not running inside a Tauri webview — nothing to register.
      }
    })();
    return () => {
      cancelled = true;
      unlisten?.();
    };
  }, []);

  /** Paste: a Finder-copied file arrives as text/uri-list → insert its path;
   *  clipboard IMAGE data is saved via `savePastedImage` → insert the saved
   *  path. Plain text pastes fall through to the browser default. */
  const handlePaste = (e: React.ClipboardEvent<HTMLTextAreaElement>) => {
    if (boxReadOnly) return;
    const data = e.clipboardData;
    if (!data) return;
    const uriList = data.getData("text/uri-list");
    const paths = uriList ? uriListToPaths(uriList) : [];
    if (paths.length > 0) {
      e.preventDefault();
      attachPaths(paths);
      return;
    }
    if (!savePastedImage) return;
    const image = Array.from(data.items).find(
      (item) => item.kind === "file" && item.type.startsWith("image/"),
    );
    const file = image?.getAsFile();
    if (!file) return;
    e.preventDefault();
    void (async () => {
      try {
        const ext = (file.type.split("/")[1] ?? "png").replace("jpeg", "jpg");
        const bytes = new Uint8Array(await file.arrayBuffer());
        const path = await savePastedImage(bytes, ext);
        attachPathsRef.current([path]);
      } catch (err) {
        setError(errorMessage(err));
      }
    })();
  };

  const updateValue = (next: string) => {
    // A fast delivery can make the box editable before its event arrives.
    // The first edit makes the draft the user's again.
    if (sessionId && useTrayStaging.getState().stagedBox[sessionId]) {
      useTrayStaging.getState().tookBack(sessionId);
    }
    setValue(next);
    setPickerDismissed(false);
    if (!draftKey) return;
    // Drop the key entirely when the box is emptied so abandoned sessions
    // don't accumulate "" entries in localStorage.
    if (next) localStorage.setItem(draftKey, next);
    else {
      localStorage.removeItem(draftKey);
      // The attachment map travels with the draft (cce52574): an emptied box
      // has no tokens left for it to resolve.
      if (filesKey) localStorage.removeItem(filesKey);
      setAttachedFiles([]);
    }
  };

  useLayoutEffect(() => {
    if (!clearing) return;
    updateValue("");
    setClearedTick(deliveredTick);
  }, [clearing, deliveredTick]);

  // Auto-grow: reset to `auto` so scrollHeight reflects actual content height,
  // then clamp to 200px (~8 rows). Beyond that the textarea scrolls
  // internally instead of pushing the chat list off-screen. `scrollHeight` is
  // the padding box and the element is `border-box` with a 1px border, so the
  // two border widths are added back — without them the box sat 2px short of
  // its own content and always had a hair of internal scroll (round 11).
  useEffect(() => {
    const el = textareaRef.current;
    if (!el) return;
    el.style.height = "auto";
    el.style.height = `${Math.min(el.scrollHeight + 2, 200)}px`;
    syncHighlightScroll();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [value]);

  // Typed to what it uses (`preventDefault`) rather than `FormEvent`, so the
  // keyboard path can call it with its own event and no cast.
  const handleSubmit = async (e: { preventDefault(): void }) => {
    e.preventDefault();
    // The mark can have landed since the button was drawn.
    if (takingBack.current || submitBlocked || (sessionId && useTrayStaging.getState().stagedBox[sessionId])) return;
    // While the ring runs, submit means STAGE — nothing ever sends mid-turn.
    if (locked) {
      await handleStage();
      return;
    }
    const text = value.trim();
    // Staged answers make an empty Send meaningful (rc3 D34): the picks ARE
    // the response, and the backend requires text or at least one pick.
    if ((!text && stagedAnswers === 0) || sending) return;
    setSending(true);
    setError(null);
    try {
      await onSend(
        expandComposerTokens(
          text,
          [...(docMentionables ?? []), ...attachedFiles],
          promptcodes ?? [],
        ),
      );
      updateValue("");
    } catch (err) {
      // Keep `value` so the user can retry without retyping, and surface the
      // failure — a silent reject made the user think the message was sent.
      setError(errorMessage(err));
    } finally {
      setSending(false);
    }
  };

  // The browser makes a form's `submit` itself and calls it trusted, also when
  // a script clicked the button or asked for it. So with an answer staged that
  // only the user may give, the press is judged at the button (and at Enter),
  // and a `submit` that comes by itself is a script's.
  const pressSubmit = (e: React.MouseEvent) => {
    if (!onlyYou) return;
    e.preventDefault();
    if (!refuse(e)) void handleSubmit(e);
  };
  const submitted = (e: React.FormEvent) => {
    if (!onlyYou) return void handleSubmit(e);
    e.preventDefault();
    refuse({ nativeEvent: new Event("submit") } as React.SyntheticEvent);
  };

  return (
    <>
      {error && (
        <ErrorBanner
          label="Send failed:"
          message={error}
          onDismiss={() => setError(null)}
          className="mx-3 mt-2"
        />
      )}
      {paused && (
        <div className="flex items-center gap-2 border-b border-outline-variant bg-surface-container-low px-3 py-2">
          <span className="flex-1 font-code-sm text-code-sm text-muted">
            <span className="font-semibold text-on-surface">
              <PauseIcon className="mr-1 inline-block size-3 align-middle" />
              Paused
            </span>
            {pausedBy && <span> {pausedBy}</span>}
            {pausedLine}
            {!boxReadOnly && " Type below to steer, or"}
          </span>
          {onResume && (
            <Button
              type="button"
              variant="primary"
              onClick={handleResume}
              disabled={resuming}
              className="min-w-[5.5rem]"
              title="Wake the agents and continue where they left off"
            >
              {resuming ? "Resuming…" : "Resume"}
            </Button>
          )}
          {onClose && (
            <Button
              type="button"
              variant="danger"
              onClick={onClose}
              title="Force-close this session (confirmation follows)"
            >
              Close session
            </Button>
          )}
        </div>
      )}
      {/* Two rows, always: the box, then ONE footer row — status on the left
          (which participants are working / the Pause drain), the staged-answer
          chip beside it, Stage|Send and Pause on the right. Round 11: the
          buttons used to sit BESIDE the box, bottom-aligned, so an auto-grown
          textarea (2 → 8 rows) left a blank column above them that grew as the
          user typed, and the locked state spent a third row on the status
          line alone. */}
      <form onSubmit={submitted} className="flex flex-col gap-1.5 p-3">
        {/* `min-w-0`: a flex/grid child defaults to `min-width:auto` and a
            textarea's min-content is ~20 characters, so at the narrow end of
            the split the row overflowed the pane (round 11). */}
        <div className="relative min-w-0">
          {pickerOpen && (
            <ul
              role="listbox"
              aria-label={
                token?.sigil === "#"
                  ? "Mention a document"
                  : token?.sigil === "/"
                    ? "Insert a promptcode"
                    : "Mention a participant"
              }
              className="absolute bottom-full left-0 z-10 mb-1 max-h-48 w-full overflow-y-auto overflow-x-hidden rounded border border-outline-variant bg-surface-container-lowest py-1 shadow-lg"
            >
              {matches.map((m, i) => (
                <li key={m.key}>
                  <button
                    type="button"
                    role="option"
                    aria-selected={m.key === active?.key}
                    // `onMouseDown`, not `onClick`: a click blurs the
                    // textarea first, and the blur closes the picker before
                    // the click can land on it.
                    onMouseDown={(e) => {
                      e.preventDefault();
                      insertItem(m);
                    }}
                    onMouseEnter={() => setHighlight(i)}
                    // `min-w-0` + the per-span truncate: the label is
                    // USER-TYPED (rc3 D20), so this row's width is user
                    // controlled. A flex child defaults to `min-width:auto`
                    // and refuses to shrink below its content, so without
                    // this a long label widens the row past the picker and
                    // the container scrolls sideways — which the pair above
                    // now clips into invisibility rather than fixing.
                    className={cn(
                      "flex w-full min-w-0 items-baseline gap-2 px-3 py-1.5 text-left font-body-md text-body-md",
                      m.key === active?.key
                        ? "bg-surface-container-high text-on-surface"
                        : "text-on-surface-variant",
                    )}
                  >
                    <span
                      className={cn(
                        "truncate font-semibold",
                        authorColorClass(m.label, authorHues),
                      )}
                    >
                      {m.label}
                    </span>
                    <span className="shrink-0 font-code-sm text-code-sm opacity-60">
                      {token?.sigil}
                      {m.key}
                    </span>
                  </button>
                </li>
              ))}
            </ul>
          )}
          {/* The chip backdrop (round 13): a mirror of the box's text with
              LIVE tokens wrapped in tinted pills, painted behind a
              transparent-background textarea. Same padding/border metrics as
              the house Textarea so the pills sit under their glyphs; the
              mirror's own text is transparent — only the chips show. A dead
              token gets no chip, which is the honest signal (cce52574's
              residual made visible). */}
          <div
            ref={highlightsRef}
            aria-hidden
            data-testid="composer-highlights"
            className={cn(
              "pointer-events-none absolute inset-0 overflow-hidden",
              "whitespace-pre-wrap break-words rounded border border-transparent",
              "bg-surface-container px-2.5 py-1.5 font-body-md text-body-md text-transparent",
              staged && "opacity-80",
            )}
          >
            {displaySegments.map((seg, idx) =>
              seg.kind === "plain" ? (
                <span key={idx}>{seg.text}</span>
              ) : (
                <span
                  key={idx}
                  data-token={seg.kind}
                  className={cn(
                    "rounded-sm ring-1",
                    seg.kind === "mention" && "bg-primary/20 ring-primary/30",
                    seg.kind === "doc" && "bg-tertiary/20 ring-tertiary/30",
                    seg.kind === "code" && "bg-secondary/25 ring-secondary/35",
                  )}
                >
                  {seg.text}
                </span>
              ),
            )}
            {"\n"}
          </div>
          <Textarea
            ref={textareaRef}
            rows={2}
            placeholder={placeholder ?? "Message…"}
            value={value}
            onChange={(e) => {
              if (boxReadOnly) return;
              updateValue(e.target.value);
              setCaret(e.target.selectionStart ?? e.target.value.length);
            }}
            // Clicking or arrowing into an earlier `@token` reopens the
            // picker there, so a mention can be fixed rather than retyped.
            onSelect={(e) =>
              setCaret(e.currentTarget.selectionStart ?? 0)
            }
            onScroll={syncHighlightScroll}
            onPaste={handlePaste}
            onKeyDown={(e) => {
              // **The picker owns these keys while it is open**, and Enter
              // most of all: an open picker means the user is mid-mention,
              // so sending the message on Enter would fire it half-typed.
              if (pickerOpen) {
                if (e.key === "ArrowDown") {
                  e.preventDefault();
                  setHighlight((h) => (h + 1) % matches.length);
                  return;
                }
                if (e.key === "ArrowUp") {
                  e.preventDefault();
                  setHighlight(
                    (h) => (h - 1 + matches.length) % matches.length,
                  );
                  return;
                }
                if (e.key === "Enter" || e.key === "Tab") {
                  e.preventDefault();
                  if (active) insertItem(active);
                  return;
                }
                if (e.key === "Escape") {
                  e.preventDefault();
                  setPickerDismissed(true);
                  return;
                }
              }
              // Enter sends; Shift+Enter inserts a newline (so multi-line
              // messages aren't lost). ⌘/Ctrl+Enter also sends. Skip while an
              // IME is composing so multibyte input isn't cut mid-character.
              if (
                e.key === "Enter" &&
                !e.shiftKey &&
                !e.nativeEvent.isComposing
              ) {
                e.preventDefault();
                if (!refuse(e)) handleSubmit(e);
              }
            }}
            disabled={sending || activity === "cancelling"}
            readOnly={boxReadOnly}
            title={staged
              ? "Use Staged to take this message back to edit."
              : awaitingDelivery
                ? "Waiting for delivery confirmation. Edit to start a new draft."
                : `Enter to ${locked ? "stage" : "send"} · Shift+Enter for a newline`}
            className={cn(
              "relative w-full resize-none bg-transparent",
              staged && "opacity-80",
            )}
          />
        </div>
        {refused && (
          <p role="alert" className="font-code-sm text-code-sm text-error">
            {ONLY_YOU_REFUSED}
          </p>
        )}
        <div className="flex items-center gap-2">
          <div className="flex min-w-0 flex-1 flex-wrap items-center gap-x-2 gap-y-0.5 font-code-sm text-code-sm text-muted">
            {locked ? (
              <TurnStatus
                activity={activity}
                busy={busy}
                label={busyLabel}
                slugOf={busySlug}
                hues={authorHues}
                sessionId={sessionId}
              />
            ) : (
              <StillWorkingNotice busy={busy} label={busyLabel} hues={authorHues} />
            )}
            {retryDelivery && (
              <span role="alert">
                Could not confirm delivery.{" "}
                <button type="button" className="underline" onClick={retryDelivery}>Check again</button>
              </span>
            )}
            {staged && !checking && (
              // Feedback #45: a staged message said where it stood only in a
              // tooltip; the user pressed Pause to be heard.
              <span className="text-primary" data-testid="staged-caption">
                {paused
                  ? "· your message is staged: Resume delivers it, Staged gives it back to edit"
                  : locked
                    ? "· your message is queued — it lands when the current turn or orientation ends (Pause interrupts)"
                    : "· your message is staged and not delivered yet"}
              </span>
            )}
            {stagedAnswers > 0 && (
              <Chip tone="primary" title="Staged tray answers — they travel with this response as one Send">
                +{stagedAnswers} answer{stagedAnswers > 1 ? "s" : ""}
              </Chip>
            )}
          </div>
          {staged ? (
            <Button
              type="button"
              variant="secondary"
              disabled={checking || clearing || takeBackLocked}
              onClick={handleUnstage}
              className="min-w-[5.5rem]"
              title="Staged — take it back to edit."
            >
              Staged
              <CheckIcon className="size-3.5" />
            </Button>
          ) : locked ? (
            <Button
              type="submit"
              onClick={pressSubmit}
              variant="primary"
              disabled={
                (!value.trim() && stagedAnswers === 0) ||
                !onStage ||
                submitBlocked ||
                activity === "cancelling"
              }
              className="min-w-[5.5rem]"
              title="Queue this message — it delivers at the next turn break, never mid-turn. Pause is the interrupt."
            >
              {staging ? "Staging…" : "Stage"}
            </Button>
          ) : (
            <Button
              type="submit"
              onClick={pressSubmit}
              variant="primary"
              disabled={(!value.trim() && stagedAnswers === 0) || sending || submitBlocked}
              // Fixed min-width so the label cycle (Send → Sending… → Send)
              // doesn't dance the layout on every submit.
              className="min-w-[5.5rem]"
              title="Send — Enter · Shift+Enter for a newline"
            >
              {sending ? "Sending…" : sendLabel}
            </Button>
          )}
          {locked && onCancel && (
            <Button
              type="button"
              variant="danger"
              onClick={handleCancel}
              // Disabled while the cancel is in flight — either the local
              // press latency (`cancelling`) or the backend's explicit state.
              disabled={cancelling || activity === "cancelling"}
              className="min-w-[5.5rem]"
              // Named for what it IS (rc3 D33): the only interrupt in the
              // product. Everything else — a parked question, an approval, a
              // halt — is the session arriving somewhere, not being cut off.
              title="Pause the agents — the one interrupt. The session parks until you steer, resume, or close."
            >
              {cancelling || activity === "cancelling" ? "Pausing…" : "Pause"}
            </Button>
          )}
        </div>
      </form>
    </>
  );
}

// Which participants are mid-turn, as a labelled list — a broadcast can have
// every one of them busy at once. Shared by the locked turn-status line and the
// unlocked still-working notice so the two labels can never drift apart.
//
// One verb for everyone. The old line said Brian "is working" and Rain "is
// reviewing", which is bot-hq claiming to know what a role MEANS; it knows only
// that a participant's turn is in flight (rc3 D10/D11). The colour still comes
// from the slug, matching the same author's chat byline.
/** "45s", "12m", "1h 5m" — a turn's age at a glance. */
function formatElapsed(ms: number): string {
  const s = Math.max(0, Math.floor(ms / 1000));
  if (s < 60) return `${s}s`;
  if (s < 3600) return `${Math.floor(s / 60)}m`;
  return `${Math.floor(s / 3600)}h ${Math.floor((s % 3600) / 60)}m`;
}

function WorkerLine({
  busy,
  label,
  slugOf,
  hues,
  sessionId,
}: {
  busy?: AgentBusy;
  label?: (slug: string) => string;
  slugOf?: (key: string) => string;
  hues?: Record<string, string>;
  sessionId?: string;
}) {
  const workers = Object.entries(busy ?? {})
    .filter(([, isBusy]) => isBusy)
    .map(([slug]) => slug);
  // Feedback #44/#45: a long turn read as a stopped session. Its age counts
  // from the moment the turn was handed out, which the backend says, and is
  // re-rendered every 15 s.
  const started = useActivityStore((s) => (sessionId ? s.startedBySession[sessionId] : undefined));
  const now = Date.now();
  const [, setTick] = useState(0);
  useEffect(() => {
    if (workers.length === 0) return;
    const t = setInterval(() => setTick((n) => n + 1), 15_000);
    return () => clearInterval(t);
  }, [workers.length]);
  const messages = useChatStore((s) => (sessionId ? s.messages[sessionId] : undefined));
  // A turn's tool calls, counted among the rows the window holds; "+" when the
  // turn began before the oldest of them and older rows are not loaded.
  const toolsSince = (slug: string, start: number): string => {
    let tools = 0;
    let i = (messages?.length ?? 0) - 1;
    for (; i >= 0 && Date.parse(messages![i].created_at) >= start; i--) {
      if (messages![i].author === slug && messages![i].kind === "tool_use") tools += 1;
    }
    const more = i < 0 && (messages?.length ?? 0) >= CHAT_PAGE;
    return `${tools}${more ? "+" : ""} ${tools === 1 && !more ? "tool" : "tools"}`;
  };
  return (
    <>
      {workers.map((key, i) => {
        // Resolve ONCE: the label is both what this line prints and what tints
        // it, so a participant keeps one colour here and in its chat byline.
        // Tinting by `key` instead would tint by the busy map's slot key, which
        // no other surface holds — same participant, two colours.
        const shown = label?.(key) ?? UNKNOWN_PARTICIPANT;
        // The rows are authored by slug; the busy key may be a slot key.
        const slug = slugOf?.(key) ?? key;
        const running = sessionId ? runningTool(messages, slug) : null;
        const start = started?.[key];
        return (
          // `turn-worker`, `turn-line`: Relay keeps them on one line (relay.css).
          <span key={key} className="turn-worker flex min-w-0 items-center gap-1.5">
            {i > 0 && <span className="text-on-surface-variant/40">·</span>}
            <span className={cn("font-semibold", authorColorClass(shown, hues))}>
              {shown}
            </span>
            <span>is working</span>
            {start !== undefined && (
              <span className="text-on-surface-variant/70" data-testid="turn-age">
                · {formatElapsed(now - start)} · {toolsSince(slug, start)}
              </span>
            )}
            {running && (
              // Feedback #79/#91: what it is running, in the call's own words —
              // the liveness the CLI's "user hasn't heard from you" nudge used
              // to buy with a chat line.
              <span
                className="min-w-0 max-w-[32rem] truncate text-on-surface-variant/70"
                data-testid="running-tool"
                title={running.label}
              >
                · {running.label} ({formatElapsed(now - running.startedAt)})
                {running.others > 0 ? ` +${running.others} more` : ""}
              </span>
            )}
          </span>
        );
      })}
    </>
  );
}

/**
 * The input is UNLOCKED but a participant is still mid-turn.
 *
 * Under rc3 D33 that combination has exactly ONE cause left: **the user pressed
 * Pause and the busy flags are still draining.** `isLocked` now consults the
 * per-participant map, so a parked question no longer re-opens the box over a
 * running turn — which is what this notice originally existed to apologise for.
 *
 * Keeping the line for the Pause case is the point: the user chose the
 * interrupt, gets the box immediately, and this says the current tool call is
 * still unwinding, so the first reply may land a beat late.
 */
function StillWorkingNotice({
  busy,
  label,
  hues,
}: {
  busy?: AgentBusy;
  label?: (slug: string) => string;
  hues?: Record<string, string>;
}) {
  // Rendered only when the box is UNLOCKED and someone is busy — which
  // `isLocked` allows for exactly one activity, `paused` (round 10: the
  // former `awaiting_user` line and the "turn hasn't ended" arm were
  // unreachable, and are gone).
  if (!anyBusy(busy)) return null;
  return (
    <span className="flex min-w-0 flex-wrap items-center gap-x-1.5 gap-y-0.5">
      <span>Stopping ·</span>
      <WorkerLine busy={busy} label={label} hues={hues} />
      <span>— finishing the current tool.</span>
      <BouncingDots />
    </span>
  );
}

// Rendered in the composer's footer row while a turn is in flight (the
// textarea stays mounted and writable under the lock since the Stage toggle,
// 2026-08-15): which participants are working, with a little animated spice.
// The user Pauses to interrupt.
function TurnStatus({
  activity,
  busy,
  label,
  slugOf,
  hues,
  sessionId,
}: {
  activity?: SessionActivity;
  busy?: AgentBusy;
  label?: (slug: string) => string;
  slugOf?: (key: string) => string;
  hues?: Record<string, string>;
  sessionId?: string;
}) {
  // A cancel-in-flight reads as "Stopping…" regardless of who was busy.
  if (activity === "cancelling") {
    return <span className="animate-pulse">Stopping the turn…</span>;
  }
  return (
    <span className="turn-line flex min-w-0 flex-wrap items-center gap-x-1.5 gap-y-0.5">
      {anyBusy(busy) ? (
        <WorkerLine busy={busy} label={label} slugOf={slugOf} hues={hues} sessionId={sessionId} />
      ) : (
        // Locked but no per-agent flag yet (e.g. a stale snapshot): stay generic.
        <span>A participant is working</span>
      )}
      <BouncingDots />
    </span>
  );
}

// Three staggered bouncing dots — the "little spice". Decorative; `bg-current`
// inherits the status text colour.
function BouncingDots() {
  return (
    <span className="inline-flex items-end gap-0.5" aria-hidden>
      {[0, 1, 2].map((i) => (
        <span
          key={i}
          className="h-1 w-1 animate-bounce rounded-full bg-current"
          style={{ animationDelay: `${i * 150}ms` }}
        />
      ))}
    </span>
  );
}

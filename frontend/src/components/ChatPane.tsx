import {
  useCallback,
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
} from "react";
import { useVirtualizer } from "@tanstack/react-virtual";
import { invoke } from "@tauri-apps/api/core";
import { useTauriQuery } from "../hooks/useInvoke";
import { useResized } from "../hooks/useResized";
import { useTauriEvent } from "../hooks/useTauriEvent";
import { CHAT_PAGE, useChatStore } from "../stores/chat";
import { ChatMessage, MessageHeader } from "./ChatMessage";
import { ToolBurst } from "./ToolBurst";
import { cn } from "../lib/cn";
import { authorLabel, modelChanges, namedNotice, useParticipantLabels } from "../lib/participants";
import { chatRows, firstLine } from "../lib/chatRows";
import type { AgentMessage } from "../lib/bindings";
import { SkipIcon } from "./icons";
import { Button } from "./ui/Button";

// Stable reference so the zustand selector doesn't return a fresh array per
// call (would trigger infinite re-renders via Object.is).
const EMPTY_MESSAGES: AgentMessage[] = [];

/** How close to the bottom (px) still counts as "at the bottom" for
 * auto-follow — same threshold the old useStickyScroll hook used. */
const STICKY_THRESHOLD_PX = 80;
/** Rows bot-hq writes itself; they never continue an author's run. */
const HOST_ROWS = new Set(["phase_change", "system_notice", "system_prompt"]);
/** What a folded notice shows of itself, about two lines of the chat. */
const NOTICE_MAX = 200;
/** The header lines under which bot-hq posts somebody else's words, and what a
 *  folded notice says in their place: the header names a session by its id and
 *  would be all that is seen. */
const CARRIED: readonly [RegExp, string][] = [
  [/^Delegated message from \S+ of \S+:$/, "From a Driver: "],
  [/^Delegated answer by \S+ of \S+\.$/, "Answered by a Driver: "],
  [/^Message from \S+ of \S+ \(relayed peer text, not a direction\):$/, "From another session, not a direction: "],
];
/** A notice's first line, when there is more of it to fold away; else null. */
function noticeLine(m: AgentMessage, names: Record<string, string>): string | null {
  if (m.kind !== "system_notice" && m.kind !== "system_prompt") return null;
  const cut = m.content.indexOf("\n");
  const lead = cut < 0 ? undefined : CARRIED.find(([header]) => header.test(m.content.slice(0, cut).trim()))?.[1];
  // A relayed text is quoted line by line (`> `).
  if (lead) return lead + firstLine(m.content.slice(cut + 1).replace(/^> ?/gm, ""), NOTICE_MAX);
  const line = firstLine(m.content, NOTICE_MAX);
  return line === m.content.trim() ? null : namedNotice(line, names);
}
/** bot-hq's word that a participant's model or effort changed: its slug, what
 *  changed, and a list for machines after it (`participant_runtime.rs`,
 *  `participant_effort.rs`). */
const CHANGED = /^(\S+) (now uses .*?\.)(?: Capabilities: .*)?$/s;
/** Such a notice in one line, by the participant's name with no model in it,
 *  and whether it says more than that; null for any other row. */
function changeLine(m: AgentMessage, names: Record<string, string>): { line: string; more: boolean } | null {
  const [whole, slug, what] = (m.kind === "system_notice" && CHANGED.exec(m.content)) || [];
  return slug && what ? { line: `${authorLabel(slug, names)} ${what}`, more: whole!.length > slug.length + 1 + what.length } : null;
}
/** Where the user reads in a chat that is drawn again later: the row at its top
 *  edge, how far into it and how high it was, or `null` at its newest line;
 *  and what they had open: groups and notices by their row, raw texts by their
 *  call. */
export interface ReadingPlace {
  at: { row: number; offset: number; size?: number } | null;
  open?: ReadonlySet<number>;
  raw?: Set<string>;
}
/** How long after a burst is opened or closed its resize counts as the
 *  user's own (it is measured within a frame or two). */
const TOGGLE_SETTLE_MS = 1000;

/**
 * The session chat: message history + live batches, virtualized.
 *
 * Owns the chat-store subscription and the `agent:messages:batch` listener so
 * per-batch re-renders stop at this component — the SessionView shell (header,
 * subtabs, DocumentPane, ChatInput) no longer re-renders on every batch.
 * Rendering goes through `useVirtualizer`, so only the visible window (+
 * overscan) of a session's history exists in the DOM regardless of length.
 *
 * Preserved behaviors: auto-follow when the user is at the bottom, the
 * "↓ Jump to latest" pill when they've scrolled up, author-grouping of
 * consecutive messages, and tool-burst expansion — expand state lives HERE
 * (keyed by the burst's first row id, which a growing burst keeps) because
 * virtualized rows unmount when scrolled away, which would reset local state.
 */
export function ChatPane({
  sessionId,
  onViewFile,
  foldNotices = false,
  pendingToolLabel,
  place,
}: {
  sessionId: string;
  /** Opens a file named by a tool call in the session's file viewer (round 8). */
  onViewFile?: (path: string) => void;
  /** Draw a long notice of bot-hq as its first line, with a way to open it,
   *  each with its time, and name no model above a change of it (Relay's
   *  session page). */
  foldNotices?: boolean;
  pendingToolLabel?: string;
  /** Kept by whoever draws the chat, to open it again where it was read. Without
   *  one it opens at its newest line. */
  place?: ReadingPlace;
}) {
  // The mount read is the TAIL, not the whole history (round 8, N2): the
  // largest session held 3,412 rows / 6.5 MB, all of it pulled into one Vec
  // and across the IPC boundary on every mount, and the pane only ever shows
  // the bottom. Older pages arrive on demand via "Load older" below; a full
  // page (`length === CHAT_PAGE`) is what says there may be more.
  const { data: initialMsgs = [], isLoading: messagesLoading } = useTauriQuery<
    AgentMessage[]
  >(
    "get_session_messages",
    // `CHAT_PAGE + 1`: the extra row is a PROBE, not a rendered message — its
    // presence is what says older rows exist (`channel_page`'s `limit+1`
    // idiom). Trimmed before the store sees it.
    { sessionId, sinceId: null, limit: CHAT_PAGE + 1 },
    // Asked on every mount, however fresh the last answer is: nobody heard the
    // rows that came while no chat was drawn.
    { enabled: !!sessionId, refetchOnMount: "always" },
  );

  // rc3 D10: a message's stored `author` is a participant slug and is never
  // shown. The roster turns it into `ROLE · Model` for the byline.
  const { labels, names, hues } = useParticipantLabels(sessionId);

  const messages = useChatStore(
    (s) => s.messages[sessionId] ?? EMPTY_MESSAGES,
  );
  // Above its last change of model a participant is named without one: what is
  // there came from another. The newest rows are always loaded, so a later
  // change is always among them.
  const changes = useMemo(() => (foldNotices ? modelChanges(messages) : {}), [foldNotices, messages]);
  const nameAt = (author: string, id: number) =>
    authorLabel(author, Object.hasOwn(changes, author) && id < changes[author] ? names : labels);
  const setMessages = useChatStore((s) => s.setMessages);
  const applyBatch = useChatStore((s) => s.applyBatch);

  // "There may be more above": true until a page comes back short. Reset
  // when the mount read lands (a refetch on resync re-seeds the store).
  const [mayHaveOlder, setMayHaveOlder] = useState(false);
  const [loadingOlder, setLoadingOlder] = useState(false);
  // The last page asked for did not come. Nothing asks again by itself.
  const [olderFailed, setOlderFailed] = useState(false);
  useEffect(() => {
    if (initialMsgs.length > 0) {
      // The probe row (the oldest of CHAT_PAGE + 1) is dropped; a full probe
      // means there IS an older row, not "there might be".
      const more = initialMsgs.length > CHAT_PAGE;
      setMessages(sessionId, more ? initialMsgs.slice(1) : initialMsgs);
      setMayHaveOlder(more);
    }
  }, [initialMsgs, sessionId, setMessages]);
  const prependOlder = useChatStore((s) => s.prependOlder);
  const loadOlder = useCallback(async () => {
    const first = useChatStore.getState().messages[sessionId]?.[0];
    if (!first || loadingOlder) return;
    setLoadingOlder(true);
    setOlderFailed(false);
    try {
      const page = await invoke<AgentMessage[]>("get_session_messages", {
        sessionId,
        sinceId: null,
        beforeId: first.id,
        limit: CHAT_PAGE + 1,
      });
      // A newer first page took the place of the one this was asked before:
      // the rows between the two would be in neither.
      if (useChatStore.getState().messages[sessionId]?.[0]?.id !== first.id) return;
      // Same probe: a page of CHAT_PAGE + 1 means more remain; the probe row
      // is trimmed so exactly CHAT_PAGE rows are prepended.
      const more = page.length > CHAT_PAGE;
      prependOlder(sessionId, more ? page.slice(1) : page);
      setMayHaveOlder(more);
    } catch {
      // Leave the button; the next click retries.
      setOlderFailed(true);
    } finally {
      setLoadingOlder(false);
    }
  }, [sessionId, loadingOlder, prependOlder]);

  useTauriEvent<AgentMessage[]>(
    "agent:messages:batch",
    (batch) => {
      const forSession = batch.filter((m) => m.session_id === sessionId);
      if (forSession.length > 0) applyBatch(forSession);
    },
    [sessionId, applyBatch],
  );

  // The row in which the user just opened or closed something, and when: its own
  // growth must not scroll the chat (see the virtualizer's size-change rule below).
  const toggled = useRef<{ key: number; at: number } | null>(null);
  // The row in which the user opened or folded something, until its new height
  // is known.
  const changed = useRef<{ row: number; size: number | undefined; open: boolean } | null>(null);
  const change = (row: number, open: boolean) => {
    // Opening something is the user reading it: the chat stops following the
    // bottom, so the line stays where it was clicked and what it holds opens
    // below it. Pinned, the growth scrolled it up and out of view (seen in the
    // rig).
    setStuck(false);
    toggled.current = { key: row, at: Date.now() };
    changed.current = { row, size: sizeOf(row), open };
    // No scroll tells of this place.
    keepPlace();
  };
  // Lifted tool-burst expand state (see doc comment).
  const [expandedIds, setExpandedIds] = useState<ReadonlySet<number>>(() => new Set(place?.open));
  const onToggleExpand = (id: number) => {
    const next = new Set(expandedIds);
    if (!next.delete(id)) next.add(id);
    change(id, next.has(id));
    setExpandedIds(next);
    if (place) place.open = next;
  };
  const onRaw = (row: number, call: string, open: boolean) => {
    change(row, open);
    if (!place) return;
    place.raw ??= new Set();
    if (open) place.raw.add(call);
    else place.raw.delete(call);
  };

  // Passes compacted (feedback #13): `pass_turn` call/result rows hidden and a
  // run of pass lines folded into one "passed — A · B" row. Tool rows folded
  // into one burst per participant's run (the visual pass, S3). The
  // virtualizer counts the ROWS it renders, not the raw messages.
  const rows = useMemo(() => chatRows(messages), [messages]);

  const scrollRef = useRef<HTMLDivElement>(null);
  // The row read last, as the chat was left. It is taken for as high as it was:
  // a place deep in a tall row would else be looked for far below it, and the
  // row never drawn. And it stays taken for that, wherever the place goes: the
  // virtualizer keeps no measure of a row that is as high as it was taken for,
  // so another estimate later would draw the next rows over it.
  const [left] = useState(() => place?.at);
  const virtualizer = useVirtualizer({
    count: rows.length,
    getScrollElement: () => scrollRef.current,
    // Rough single-message height; measureElement corrects per row.
    estimateSize: (i) => (left?.row === rows[i].key && left.size) || 64,
    overscan: 8,
    getItemKey: (i) => rows[i].key,
  });
  // The virtualizer keeps the view steady when a row ABOVE it changes size by
  // scrolling the same amount. A burst the user just clicked sits at the top
  // edge, which counted as above: opening it scrolled its own line out of
  // view. Its growth now runs downward from where it was clicked.
  // Only for a moment after a click; the library's own rule (which also spares
  // re-measurements while scrolling up) applies the rest of the time.
  const fresh = toggled.current !== null && Date.now() - toggled.current.at < TOGGLE_SETTLE_MS;
  virtualizer.shouldAdjustScrollPositionOnItemSizeChange = fresh
    ? (item, _delta, instance) => item.key !== toggled.current?.key && item.start < (instance.scrollOffset ?? 0)
    : undefined;
  const totalSize = virtualizer.getTotalSize();

  // Sticky-bottom tracking (inlined from the retired useStickyScroll hook —
  // the pin effect below additionally needs `totalSize`, which only exists
  // after the virtualizer is constructed on this component's own ref).
  const [stuck, setStuck] = useState(!place?.at);
  // The position our own pin last set. Its scroll event arrives after rows
  // that measured taller in between have moved the bottom away; read as the
  // user's scroll, it unstuck a chat that had just opened (seen in the visual
  // pass's rig with a page of tool bursts). Only a scroll AWAY from the pinned
  // position is the user's.
  const pinnedTop = useRef<number | null>(null);
  useEffect(() => {
    const el = scrollRef.current;
    if (!el) return;
    const onScroll = () => {
      if (pinnedTop.current !== null && Math.abs(el.scrollTop - pinnedTop.current) < 1) return;
      // Kept under another surface it has no height: nobody scrolled it.
      if (place && el.closest("[hidden]")) return;
      pinnedTop.current = null;
      const distance = el.scrollHeight - el.scrollTop - el.clientHeight;
      const atEnd = distance < STICKY_THRESHOLD_PX;
      setStuck(atEnd);
      if (atEnd && place) place.at = null;
      if (!atEnd) keepPlace();
    };
    el.addEventListener("scroll", onScroll, { passive: true });
    return () => el.removeEventListener("scroll", onScroll);
  }, [place]);
  // For what runs between two drawings: every row as it is measured so far.
  const measured = useRef(virtualizer);
  const rowsNow = useRef(rows);
  measured.current = virtualizer;
  rowsNow.current = rows;
  const sizeOf = (row: number) => measured.current.measurementsCache.find((item) => item.key === row)?.size;
  /** Keeps the row at the top edge as the one that is read. */
  const keepPlace = () => {
    const el = scrollRef.current;
    const top = el && measured.current.measurementsCache.find((item) => item.end > el.scrollTop);
    if (place && top) place.at = { row: rowsNow.current[top.index].key, offset: el.scrollTop - top.start, size: top.size };
  };
  /** Puts the row read last back at the top edge, again as rows above it are
   *  measured, until the user scrolls on. A group is named by its first call,
   *  and older calls can have joined it since: where the rows reach past the one
   *  that is sought and it is not there, the row it stands in now is shown from
   *  its line on. */
  const putBack = () => {
    const el = scrollRef.current;
    const at = place?.at;
    const next = at ? rows.findIndex((r) => r.key > at.row) : 0;
    const index = next < 0 ? rows.length - 1 : next - 1;
    const item = virtualizer.measurementsCache[index];
    if (!el || !at || !item || el.closest("[hidden]")) return;
    el.scrollTop = item.start + (rows[index].key === at.row ? at.offset : 0);
    pinnedTop.current = el.scrollTop;
  };

  // Pin to the bottom while stuck. Re-runs when messages arrive AND when the
  // virtualizer's measured total grows (estimated rows measuring taller would
  // otherwise drift the view off the bottom). Layout effect: reposition
  // before paint so following a live stream doesn't jitter.
  const pin = () => {
    const el = scrollRef.current;
    if (!stuck && place?.at) putBack();
    if (!stuck || !el) return;
    el.scrollTop = el.scrollHeight;
    pinnedTop.current = el.scrollTop;
  };
  // A kept place is held by its row: the virtualizer's own correction would be
  // read as the user's scroll, and the place would drift with it.
  if (place && !stuck) virtualizer.shouldAdjustScrollPositionOnItemSizeChange = () => false;
  useLayoutEffect(pin, [messages.length, totalSize, stuck]);
  // At the end means at the end, also when no scroll led there and none is
  // left that could say so: after a fold by the distance a scroll goes by,
  // after an opening only when all of it is in view.
  const rowsRef = useRef<HTMLDivElement>(null);
  useLayoutEffect(() => {
    const el = scrollRef.current;
    const was = changed.current;
    if (!el || !rowsRef.current || !was) return;
    // A row that stands as high as before is not measured anew: nothing to wait for.
    const row = virtualizer.elementsCache.get(was.row);
    if (sizeOf(was.row) === was.size && row && Math.round(row.getBoundingClientRect().height) !== was.size) return;
    const near = was.open ? 2 : STICKY_THRESHOLD_PX;
    changed.current = null;
    if (stuck || rowsRef.current.offsetTop + totalSize - el.scrollTop - el.clientHeight >= near) return;
    if (place) place.at = null;
    setStuck(true);
  }, [totalSize, stuck, place, expandedIds, virtualizer]);
  // The row read last can be older than the page that opens the chat.
  const sought = place?.at?.row;
  const missing = sought !== undefined && rows.length > 0 && !stuck && rows[0].key > sought;
  useEffect(() => {
    if (missing && mayHaveOlder && !loadingOlder && !olderFailed) void loadOlder();
  }, [missing, mayHaveOlder, loadingOlder, olderFailed, loadOlder]);
  // And when a card or a growing composer under the chat takes of its height:
  // the newest lines went out of view then, and nothing said so.
  useResized(scrollRef, pin);

  const scrollToBottom = useCallback(() => {
    const el = scrollRef.current;
    if (!el) return;
    el.scrollTop = el.scrollHeight;
    pinnedTop.current = el.scrollTop;
    if (place) place.at = null;
    setStuck(true);
  }, [place]);

  const items = virtualizer.getVirtualItems();


  return (
    <div
      ref={scrollRef}
      className="relative min-h-0 flex-1 overflow-y-auto overflow-x-hidden px-4 py-3"
    >
      {messagesLoading && messages.length === 0 ? (
        <MessagesSkeleton />
      ) : messages.length === 0 ? (
        <p className="font-body-md text-body-md text-muted">
          No messages yet…
        </p>
      ) : (
        <>
        {place && olderFailed && (
          <p role="alert" className="mb-2 text-center font-body-sm text-body-sm text-error">
            The older messages could not be read{missing && ", so this is not where you left off"}.
          </p>
        )}
        {mayHaveOlder && (
          <div className="mb-2 flex justify-center">
            <Button
              variant="secondary"
              size="sm"
              onClick={() => void loadOlder()}
              disabled={loadingOlder}
            >
              {loadingOlder ? "Loading older…" : `Load ${CHAT_PAGE} older`}
            </Button>
          </div>
        )}
        <div
          ref={rowsRef}
          className="relative w-full"
          style={{ height: `${totalSize}px` }}
        >
          {items.map((vi) => {
            const row = rows[vi.index];
            const prevRow = vi.index > 0 ? rows[vi.index - 1] : null;
            if (row.kind === "passes") {
              return (
                <div
                  key={vi.key}
                  data-index={vi.index}
                  ref={virtualizer.measureElement}
                  className="absolute left-0 top-0 w-full"
                  style={{ transform: `translateY(${vi.start}px)` }}
                >
                  <PassLine authors={row.authors} nameOf={(author) => nameAt(author, row.key)} />
                </div>
              );
            }
            // The byline shows once per run of one author's rows: a burst
            // after that author's prose (or prose after its burst) reads as
            // the same turn. A phase change or a host notice always breaks the
            // run — a notice is stored with the synthetic author "user", and
            // the user's next message must still get its own byline.
            const prevAuthor =
              prevRow === null
                ? null
                : prevRow.kind === "burst"
                  ? prevRow.author
                  : prevRow.kind === "message" && !HOST_ROWS.has(prevRow.message.kind)
                    ? prevRow.message.author
                    : null;
            if (row.kind === "burst") {
              const grouped = prevAuthor === row.author;
              return (
                <div
                  key={vi.key}
                  data-index={vi.index}
                  ref={virtualizer.measureElement}
                  className="absolute left-0 top-0 w-full"
                  style={{ transform: `translateY(${vi.start}px)` }}
                >
                  <article className={grouped ? "mt-0" : "mt-3"}>
                    {!grouped && (
                      <MessageHeader label={nameAt(row.author, row.key)} createdAt={row.firstAt} hues={hues} />
                    )}
                    <ToolBurst
                      burst={row}
                      pendingLabel={pendingToolLabel}
                      expanded={expandedIds.has(row.key)}
                      onToggle={() => onToggleExpand(row.key)}
                      rawOpen={place?.raw}
                      onRaw={(call, open) => onRaw(row.key, call, open)}
                      onViewFile={onViewFile}
                    />
                  </article>
                </div>
              );
            }
            const m = row.message;
            const change = foldNotices ? changeLine(m, names) : null;
            const short = foldNotices ? (change?.line ?? noticeLine(m, names)) : null;
            const more = change ? change.more : short !== null;
            const open = more && expandedIds.has(row.key);
            return (
              <div
                key={vi.key}
                data-index={vi.index}
                ref={virtualizer.measureElement}
                className="absolute left-0 top-0 w-full"
                style={{ transform: `translateY(${vi.start}px)` }}
              >
                <ChatMessage
                  message={m}
                  // Opened, a notice is read as it is stored.
                  shown={open ? null : (short ?? namedNotice(m.content, names))}
                  dressed={foldNotices}
                  authorLabel={nameAt(m.author, m.id)}
                  authorHues={hues}
                  groupedWithPrev={!HOST_ROWS.has(m.kind) && prevAuthor === m.author}
                />
                {more && (
                  <div className="-mt-3 mb-4 text-center">
                    <Button
                      variant="link"
                      aria-expanded={open}
                      onClick={() => onToggleExpand(row.key)}
                      className="font-code-sm text-code-sm"
                    >
                      {open ? "show less" : "show the whole notice"}
                    </Button>
                  </div>
                )}
              </div>
            );
          })}
        </div>
        </>
      )}
      {!stuck && messages.length > 0 && (
        // Clear of the right edge, where a call's "raw" stands, and of the
        // middle, where "show the whole notice" does.
        <div className="pointer-events-none sticky bottom-0 flex justify-end pr-12 pt-2">
          <button
            type="button"
            onClick={scrollToBottom}
            className={cn(
              "pointer-events-auto inline-flex items-center gap-1 rounded-full",
              "border border-outline-variant bg-surface-container-highest px-3 py-1 font-code-sm text-code-sm text-on-surface shadow-lg",
              "hover:border-primary hover:text-on-surface transition-colors",
            )}
          >
            ↓ Jump to latest
          </button>
        </div>
      )}
    </div>
  );
}

/**
 * A run of passes as one muted line (feedback #13): "⏭ passed — HANDS · EYES".
 * The same participant passing several times in a row reads "HANDS ×3".
 */
function PassLine({
  authors,
  nameOf,
}: {
  authors: string[];
  nameOf: (author: string) => string;
}) {
  const runs: { author: string; count: number }[] = [];
  for (const a of authors) {
    const last = runs[runs.length - 1];
    if (last && last.author === a) last.count += 1;
    else runs.push({ author: a, count: 1 });
  }
  const text = runs
    .map((r) => `${nameOf(r.author)}${r.count > 1 ? ` ×${r.count}` : ""}`)
    .join(" · ");
  return (
    <div
      className="my-1.5 break-words text-center font-code-sm text-code-sm text-on-surface-variant"
      data-testid="pass-line"
    >
      <SkipIcon className="mr-1 inline-block size-3 align-middle" />
      passed — {text}
    </div>
  );
}

function MessagesSkeleton() {
  return (
    <div className="space-y-4">
      {[0, 1, 2].map((i) => (
        <div key={i} className="space-y-2">
          <div className="h-3 w-12 animate-pulse rounded bg-surface-container-high" />
          <div className="h-3 w-3/4 animate-pulse rounded bg-surface-container-high" />
          <div className="h-3 w-1/2 animate-pulse rounded bg-surface-container-high" />
        </div>
      ))}
    </div>
  );
}

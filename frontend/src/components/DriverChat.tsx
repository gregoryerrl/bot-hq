import { useCallback, useEffect, useLayoutEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { errorMessage, useTauriQuery } from "../hooks/useInvoke";
import type {
  DriverActivityView,
  DriverHistoryView,
  DriverRequestRecordView,
  DriverRequestView,
  DriverStatusView,
  DriverTurnView,
} from "../lib/bindings";
import {
  activityLabel,
  answerWords,
  answersFor,
  composerFor,
  deliveryNote,
  failureOf,
  mergeTurns,
  requestModel,
  speakerOf,
  standingOf,
  timeline,
  type Question,
} from "../lib/nativeDriver";
import { useDriverSend } from "../stores/driverSend";
import type { Note, Outcome } from "../lib/nativeTasks";
import { cn } from "../lib/cn";
import { ConfirmDialog } from "./ConfirmDialog";
import { DriverVoice } from "./DriverVoice";
import { Markdown } from "./Markdown";
import { NoteLines, OutcomeStrip } from "./PlannerParts";
import { RelativeTime } from "./RelativeTime";
import { Button } from "./ui/Button";
import { Chip } from "./ui/Chip";
import { Input } from "./ui/Input";
import { Textarea } from "./ui/Textarea";

// ============================================================================
// DriverChat — the panel of one project's Driver: where it stands, what was
// said and what it did, Codex's own requests to the user, and a box to write
// in. Its words and rules are `lib/nativeDriver.ts`'s; this file draws them
// and asks the backend.
//
// What it keeps:
//
// - **A message is one attempt, whole:** its own id, its text and the
//   conversation it was written for are fixed before anything is asked
//   (`stores/driverSend.ts`), and are kept until the backend has said what
//   became of it, also while this panel is away with its page. While that
//   is not known, the same text sent again asks about the same message, for
//   the same conversation: it is never quietly sent to another one. What
//   was written is never cleared before it was taken.
// - **A word names what it was shown for.** Stop turn names the conversation
//   and the turn that were on screen at the click, End conversation the
//   conversation. An asking is taken back when what it was about is no
//   longer there.
// - **Only a refusal says that nothing was done.** A call that fails in any
//   other way (its answer was lost, the keeper went away) is told as not
//   confirmed: the word may have been taken.
// - **A request is said to be shown only when it is.** Each card says so for
//   itself, once it is in view in a window that is to be seen, and no answer
//   can be clicked before the backend has taken that word. The backend's own
//   answer is what enables the card, and a word that did not arrive is said
//   again a few times. A word that was taken is never taken back.
// - **Nothing is read again from here.** The panel reads when the backend
//   says that something of the Driver changed (`native:driver`,
//   `Providers.tsx`).
//
// Its parent keys it by the project: a draft, an asking or an answer of one
// project never shows, or acts, under another.
// ============================================================================

/** What is asked for before it is done, with what it was shown for. */
type Asking = { kind: "stop"; conversation: string; turn: string } | { kind: "end"; conversation: string };

const STOP_WORDS =
  "Codex is asked to interrupt the turn that runs now. A command that the Driver's shell had started may run on. The conversation stays, and your next message goes into it.";
const END_WORDS =
  "Its Codex process is told to end, with what hangs under it. What was said stays saved; your next message begins a new conversation, which knows of this one only what bot-hq tells it of its records.";

const plural = (n: number, one: string, many: string) => (n === 1 ? `1 ${one}` : `${n} ${many}`);

/** How much of a request's head has to be in view for the request to count as before the user. */
const IN_VIEW = 0.5;
/** How long after a word that did not arrive it is said again, each time: four more tries, well inside
 *  the ten seconds a request may wait to be shown. After the last, it is said again only when the
 *  card comes into view anew. */
export const SHOWN_AGAIN_MS = [300, 700, 1500, 3000];

/**
 * Whether the request `row` is before the user, as far as bot-hq has taken
 * that word.
 *
 * The word is said once the request's head (`head`) is in view AND the window
 * is to be seen: a card that is drawn but scrolled out of its list, or drawn
 * in a window nobody can see, is not before anybody. It is the backend's own
 * answer that makes the request shown here (`acknowledged`): nothing waits
 * for an event that may not come. A word that did not arrive is said again a
 * few times while the card stays in view; a refusal (the request waits no
 * more, or its time was up) is passed on, and the panel reads again. A word
 * that was taken is never taken back: when the card goes away after it, the
 * request stays shown, as bot-hq has it.
 */
function useShown(row: number, shown: boolean, head: React.RefObject<HTMLElement | null>, onStale: () => void) {
  const [acknowledged, setAcknowledged] = useState(false);
  const [problem, setProblem] = useState<string | null>(null);
  const [inView, setInView] = useState(false);
  const [toBeSeen, setToBeSeen] = useState(() => document.visibilityState === "visible");
  const [tries, setTries] = useState(0);
  const canTell = typeof IntersectionObserver !== "undefined";

  useEffect(() => {
    const element = head.current;
    if (!element || !canTell) return;
    const observer = new IntersectionObserver(
      (entries) => {
        for (const entry of entries) setInView(entry.isIntersecting && entry.intersectionRatio >= IN_VIEW);
      },
      { threshold: [0, IN_VIEW, 1] },
    );
    observer.observe(element);
    return () => observer.disconnect();
  }, [head, canTell]);

  useEffect(() => {
    const look = () => setToBeSeen(document.visibilityState === "visible");
    document.addEventListener("visibilitychange", look);
    return () => document.removeEventListener("visibilitychange", look);
  }, []);

  const before = inView && toBeSeen;
  // Coming into view anew is a new reason to say it: the tries begin again.
  useEffect(() => {
    if (before) setTries(0);
  }, [before]);

  const known = shown || acknowledged;
  const stale = useRef(onStale);
  stale.current = onStale;
  useEffect(() => {
    if (known || !before || tries > SHOWN_AGAIN_MS.length) return;
    let gone = false;
    let timer: ReturnType<typeof setTimeout> | undefined;
    invoke<null>("native_driver_request_shown", { row }).then(
      () => {
        if (gone) return;
        setAcknowledged(true);
        setProblem(null);
      },
      (e) => {
        if (gone) return;
        const failure = failureOf(e);
        if (failure.sure) {
          // It waits no more, or its time was up: what is there now is read again.
          setProblem(failure.words);
          stale.current();
        } else if (tries < SHOWN_AGAIN_MS.length) {
          setProblem(`bot-hq could not be told that this request is before you (${failure.words}). It is being said again.`);
          timer = setTimeout(() => setTries((n) => n + 1), SHOWN_AGAIN_MS[tries]);
        } else {
          setTries((n) => n + 1);
          setProblem(`bot-hq could not be told that this request is before you (${failure.words}). A request nobody is known to have been shown is refused as unattended.`);
        }
      },
    );
    return () => {
      // A word that has not been said yet is not said for a card that is gone. One that is
      // on its way is left alone: what bot-hq takes of it stands.
      gone = true;
      if (timer !== undefined) clearTimeout(timer);
    };
  }, [known, before, tries, row]);

  return { known, problem, canTell };
}

export function DriverChat({ project, ready }: { project: string; ready: boolean }) {
  const enabled = ready && project !== "";
  const status = useTauriQuery<DriverStatusView>("native_driver_status", { project }, { enabled });
  const newest = useTauriQuery<DriverHistoryView>("native_driver_history", { project, before: null }, { enabled });
  const now = status.data ?? null;

  // Every turn read so far. A newer reading of a turn takes the older one's place; a turn that
  // has left the newest page stays as it was last read.
  const [turns, setTurns] = useState<DriverTurnView[]>([]);
  const [olderMore, setOlderMore] = useState<boolean | null>(null);
  const [readingOlder, setReadingOlder] = useState(false);
  useEffect(() => {
    if (newest.data) setTurns((kept) => mergeTurns(kept, newest.data.turns));
  }, [newest.data]);
  const more = olderMore ?? newest.data?.more ?? false;

  const [said, setSaid] = useState<Outcome | null>(null);
  const [asking, setAsking] = useState<Asking | null>(null);
  const [busy, setBusy] = useState(false);
  const [lastWords, setLastWords] = useState<{ conversation: string; words: string | null } | null>(null);

  const showOlder = async () => {
    const oldest = turns[0]?.id;
    if (oldest === undefined || readingOlder) return;
    setReadingOlder(true);
    try {
      const page = await invoke<DriverHistoryView>("native_driver_history", { project, before: oldest });
      setTurns((kept) => mergeTurns(kept, page.turns));
      setOlderMore(page.more);
    } catch (e) {
      setSaid({ tone: "error", headline: "The older turns could not be read", code: null, lines: [errorMessage(e)] });
    } finally {
      setReadingOlder(false);
    }
  };

  // ---- A message. ----------------------------------------------------------
  // The attempt (its id, text and target) and what became of it are kept outside this
  // panel: they outlive the page.
  const sending = useDriverSend((store) => store.byProject[project]);
  const sendMessage = useDriverSend((store) => store.send);
  const settleSend = useDriverSend((store) => store.settle);
  // A message that is on its way, unconfirmed or refused is still what the user wrote here.
  const [draft, setDraft] = useState(() => (sending && sending.phase !== "taken" ? sending.attempt.text : ""));
  const composer = composerFor(now);
  const inFlight = sending?.phase === "in_flight";
  // The text of a message whose outcome is not known: Send asks about that message again, as it was.
  const again = sending?.phase === "unconfirmed" && sending.attempt.text === draft ? sending.attempt : null;
  useEffect(() => {
    if (sending?.phase !== "taken") return;
    // It was taken: the box is cleared of it, and of nothing that was written since.
    setDraft((current) => (current === sending.attempt.text ? "" : current));
    if (!sending.already) settleSend(project);
  }, [sending, project, settleSend]);
  const canSend = !inFlight && draft.trim() !== "" && (again !== null || composer.can);
  const send = () => {
    if (canSend) void sendMessage(project, draft, composer.conversation);
  };
  const sendSaid: Outcome | null = !sending
    ? null
    : sending.phase === "unconfirmed"
      ? {
          tone: "warning",
          headline: "Whether the message was taken could not be confirmed",
          code: null,
          lines: [
            sending.why,
            "It is kept as it was sent, under its own id. Sending the same text again asks about that message, for the conversation it was written for: it cannot be sent twice, and it is not sent to another conversation.",
            ...(sending.attempt.conversation !== composer.conversation ? ["The conversation it was written for is not the one a new message would be for now."] : []),
          ],
        }
      : sending.phase === "refused"
        ? { tone: "error", headline: "The message was not taken", code: null, lines: [sending.why, "What you wrote is still in the box."] }
        : sending.phase === "taken" && sending.already
          ? { tone: "neutral", headline: "This message was on record already", code: null, lines: ["Nothing was saved or sent a second time."] }
          : null;

  // ---- Stop turn, End conversation. ----------------------------------------
  const conversation = now?.conversation ?? null;
  const kind = now?.standing.kind ?? null;
  const turnNow = now?.turn?.id ?? null;
  const canStop = kind === "running" && conversation !== null && turnNow !== null;
  const canEnd = (kind === "running" || kind === "starting") && conversation !== null;

  // An asking is about what its button showed. When that is no longer what is there, the
  // asking is taken back, and said.
  useEffect(() => {
    if (!asking || !now) return;
    const gone = asking.conversation !== conversation || (asking.kind === "stop" && asking.turn !== turnNow);
    if (gone) {
      setAsking(null);
      setSaid({
        tone: "neutral",
        headline: "Nothing was asked",
        code: null,
        lines: [asking.kind === "stop" ? "The turn you were asked about is no longer the one that runs. Look at the Driver as it is now." : "The conversation you were asked about is no longer the one that is there. Look at the Driver as it is now."],
      });
    }
  }, [asking, now, conversation, turnNow]);

  const confirmed = async () => {
    if (!asking || busy) return;
    const what = asking;
    setAsking(null);
    setBusy(true);
    try {
      if (what.kind === "stop") {
        await invoke<null>("native_driver_interrupt", { project, conversation: what.conversation, turn: what.turn });
        setSaid({
          tone: "neutral",
          headline: "Codex was asked to interrupt the turn",
          code: null,
          lines: ["That the turn has ended is said by the turn's own end, in what the Driver did."],
        });
      } else {
        await invoke<null>("native_driver_end", { project, conversation: what.conversation });
        setSaid({ tone: "neutral", headline: "The conversation is being ended", code: null, lines: ["Where the Driver stands says when its process was seen to end."] });
      }
    } catch (e) {
      const failure = failureOf(e);
      setSaid(
        failure.sure
          ? { tone: "error", headline: what.kind === "stop" ? "The turn was not stopped" : "The conversation was not ended", code: null, lines: [failure.words] }
          : {
              tone: "warning",
              headline: what.kind === "stop" ? "Whether Codex was asked to interrupt the turn could not be confirmed" : "Whether the conversation is being ended could not be confirmed",
              code: null,
              lines: [failure.words, "Where the Driver stands, and what it did, will say."],
            },
      );
    } finally {
      setBusy(false);
    }
  };

  // ---- What Codex last wrote to its error output: only when it is asked for.
  const readLastWords = async () => {
    if (conversation === null) return;
    const of = conversation;
    try {
      const words = await invoke<string | null>("native_driver_last_words", { project, conversation: of });
      setLastWords({ conversation: of, words });
    } catch (e) {
      setSaid({ tone: "error", headline: "What Codex last wrote could not be read", code: null, lines: [errorMessage(e)] });
    }
  };

  const requests = now?.requests ?? [];

  // ---- The conversation follows its newest entry while the user is at its end.
  const entries = timeline(turns, now?.activity ?? []);
  const scroller = useRef<HTMLDivElement | null>(null);
  const atEnd = useRef(true);
  const lastKey = entries.length > 0 ? entries[entries.length - 1].key : "";
  useLayoutEffect(() => {
    const box = scroller.current;
    if (box && atEnd.current) box.scrollTop = box.scrollHeight;
  }, [lastKey, entries.length]);
  const onScroll = useCallback(() => {
    const box = scroller.current;
    if (box) atEnd.current = box.scrollHeight - box.scrollTop - box.clientHeight < 80;
  }, []);

  const stands = now ? standingOf(now.standing) : null;
  const troubles: Note[] = [];
  if (now?.trouble) troubles.push({ tone: "error", text: `The Driver's keeper: ${now.trouble.last} (${plural(now.trouble.count, "time", "times")} since bot-hq started)` });
  if (now?.requests_trouble) troubles.push({ tone: "error", text: `Codex's requests: ${now.requests_trouble.last} (${plural(now.requests_trouble.count, "time", "times")} since bot-hq started)` });
  if (now && now.broken_work > 0) troubles.push({ tone: "error", text: `${plural(now.broken_work, "task", "tasks")} of the Driver's host broke off` });
  if (now?.records_problem) troubles.push({ tone: "warning", text: `The records of earlier requests could not be read: ${now.records_problem}` });
  if (now && now.other_threads > 0) {
    troubles.push({ tone: "neutral", text: `${plural(now.other_threads, "notification", "notifications")} named another thread than the conversation's: they are not part of it` });
  }
  if (now && now.activity_dropped > 0) troubles.push({ tone: "neutral", text: `${plural(now.activity_dropped, "older entry", "older entries")} of what the Driver did are no longer kept` });

  const wordsShown = lastWords && lastWords.conversation === conversation ? lastWords : null;

  return (
    <aside aria-label="The project's Driver" className="flex h-full min-h-0 flex-col" data-testid="driver-chat">
      <header className="shrink-0 border-b border-outline-variant px-3 py-2">
        <div className="flex flex-wrap items-center gap-2">
          <h3 className="font-headline-md text-headline-md">Driver</h3>
          {stands && (
            <Chip tone={stands.tone} className="cursor-default" data-testid="driver-standing">
              {stands.label}
            </Chip>
          )}
          <div className="ml-auto flex flex-wrap items-center gap-2">
            {canStop && (
              <Button size="sm" tone="warning" disabled={busy} onClick={() => setAsking({ kind: "stop", conversation: conversation!, turn: turnNow! })}>
                Stop turn
              </Button>
            )}
            {canEnd && (
              <Button size="sm" tone="warning" disabled={busy} onClick={() => setAsking({ kind: "end", conversation: conversation! })}>
                End conversation
              </Button>
            )}
          </div>
        </div>
        {enabled && now && typeof RTCPeerConnection !== "undefined" && <DriverVoice key={project} project={project} status={now} />}
        {now?.turn && (
          <p className="mt-1 font-code-sm text-code-sm text-on-surface-variant">
            A turn is running, since <RelativeTime iso={now.turn.since} fallback="a time that cannot be read" />
          </p>
        )}
        {now && now.waiting > 0 && (
          <p className="mt-1 font-code-sm text-code-sm text-on-surface-variant">
            {now.waiting === 1 ? "1 message of yours waits to be handed to Codex" : `${now.waiting} messages of yours wait to be handed to Codex`}
          </p>
        )}
        {stands && stands.lines.length > 0 && (
          <details className="mt-1" open={stands.tone === "error" || stands.tone === "warning"}>
            <summary className="cursor-pointer font-code-sm text-code-sm text-on-surface-variant">Where it stands</summary>
            {stands.lines.map((line, i) => (
              <p key={i} className="mt-1 whitespace-pre-wrap break-words font-code-sm text-code-sm text-on-surface">
                {line}
              </p>
            ))}
          </details>
        )}
        {now?.has_last_words && conversation !== null && !wordsShown && (
          <Button variant="link" className="mt-1 font-code-sm text-code-sm" onClick={() => void readLastWords()}>
            Show what Codex last wrote to its error output
          </Button>
        )}
        {wordsShown && (
          <div className="mt-1">
            <p className="font-code-sm text-code-sm text-on-surface-variant">
              What Codex last wrote to its error output (Codex's own text; it is kept in memory only, and can hold anything):
            </p>
            {wordsShown.words === null ? (
              <p className="font-code-sm text-code-sm text-muted">It is no longer there.</p>
            ) : (
              <pre className="mt-1 max-h-40 overflow-y-auto overflow-x-hidden whitespace-pre-wrap break-words rounded bg-surface-container-high px-2 py-1 font-code-sm text-code-sm" data-testid="driver-last-words">
                {wordsShown.words}
              </pre>
            )}
          </div>
        )}
        <NoteLines notes={troubles} className="mt-1" />
      </header>

      {enabled && status.isError && (
        <div className="shrink-0 px-3 py-2">
          <OutcomeStrip outcome={{ tone: "error", headline: "The project's Driver could not be read", code: null, lines: [status.error.message] }}>
            <Button size="sm" onClick={() => void status.refetch()}>
              Try again
            </Button>
          </OutcomeStrip>
        </div>
      )}
      {sendSaid && (
        <div className="shrink-0 px-3 py-2">
          {/* What became of a message whose outcome is not known stays until it is known. */}
          <OutcomeStrip outcome={sendSaid} onDismiss={sending?.phase === "unconfirmed" ? undefined : () => settleSend(project)} />
        </div>
      )}
      {said && (
        <div className="shrink-0 px-3 py-2">
          <OutcomeStrip outcome={said} onDismiss={() => setSaid(null)} />
        </div>
      )}

      {requests.length > 0 && (
        <section aria-label="Codex's requests to you" className="max-h-[55%] shrink-0 overflow-y-auto overflow-x-hidden border-b border-outline-variant px-3 py-2">
          <h4 className="font-body-md text-body-md font-semibold text-warning">
            {requests.length === 1 ? "Codex waits for your answer" : `Codex waits for your answer to ${requests.length} requests`}
          </h4>
          <ul className="mt-2 space-y-2">
            {requests.map((request) => (
              <RequestCard key={request.row} request={request} activity={now?.activity ?? []} onStale={() => void status.refetch()} />
            ))}
          </ul>
        </section>
      )}

      <div ref={scroller} onScroll={onScroll} className="min-h-0 flex-1 overflow-y-auto overflow-x-hidden px-3 py-2" data-testid="driver-conversation">
        {more && (
          <div className="mb-2 text-center">
            <Button size="sm" variant="ghost" disabled={readingOlder} onClick={() => void showOlder()}>
              Show older turns
            </Button>
          </div>
        )}
        {enabled && newest.isError && <p className="font-code-sm text-code-sm text-error">What was said could not be read: {newest.error.message}</p>}
        {entries.length === 0 && newest.data && <p className="font-body-md text-body-md text-muted">Nothing has been said to this project's Driver yet.</p>}
        <ul className="space-y-2">
          {entries.map((entry) => (entry.kind === "turn" ? <TurnRow key={entry.key} turn={entry.turn} /> : <ActivityRow key={entry.key} entry={entry.entry} />))}
        </ul>
        {now && now.records.length > 0 && <Records records={now.records} />}
      </div>

      <footer className="shrink-0 border-t border-outline-variant px-3 py-2">
        <Textarea
          aria-label="A message for the Driver"
          rows={3}
          value={draft}
          disabled={inFlight || (!composer.can && (!sending || sending.phase === "taken"))}
          placeholder={composer.can ? "Write to the project's Driver" : ""}
          onChange={(e) => setDraft(e.target.value)}
          onKeyDown={(e) => {
            if (e.key === "Enter" && !e.shiftKey && !e.nativeEvent.isComposing) {
              e.preventDefault();
              send();
            }
          }}
        />
        <div className="mt-2 flex flex-wrap items-center gap-2">
          <Button size="sm" variant="primary" disabled={!canSend} onClick={send}>
            {again ? "Send again" : "Send"}
          </Button>
          {again ? (
            <span className="min-w-0 break-words font-code-sm text-code-sm text-muted">This asks about the same message again. It is not a new one.</span>
          ) : (
            composer.hint && <span className="min-w-0 break-words font-code-sm text-code-sm text-muted">{composer.hint}</span>
          )}
        </div>
      </footer>

      <ConfirmDialog
        open={asking !== null}
        title={asking?.kind === "stop" ? "Stop the Driver's turn?" : "End the conversation with the Driver?"}
        message={asking?.kind === "stop" ? STOP_WORDS : END_WORDS}
        confirmLabel={asking?.kind === "stop" ? "Stop turn" : "End conversation"}
        confirmVariant="danger"
        onConfirm={() => void confirmed()}
        onCancel={() => setAsking(null)}
      />
    </aside>
  );
}

function TurnRow({ turn }: { turn: DriverTurnView }) {
  const speaker = speakerOf(turn);
  const note = deliveryNote(turn);
  const aside = turn.phase === "commentary";
  return (
    <li
      className={cn("rounded border px-3 py-2", turn.from === "user" ? "border-primary/40 bg-primary/5" : "border-outline-variant bg-surface", aside && "opacity-80")}
      data-testid={`driver-turn-${turn.id}`}
    >
      <div className="flex flex-wrap items-baseline gap-2 font-code-sm text-code-sm text-on-surface-variant">
        <span className="font-semibold text-on-surface">{speaker.label}</span>
        {aside && <span>on the way</span>}
        {turn.over !== "chat" && turn.over !== "automated" && <span>by {turn.over}</span>}
        <RelativeTime iso={turn.at} fallback="at a time that cannot be read" className="text-muted" />
      </div>
      {turn.from === "driver" ? (
        <Markdown className="mt-1 min-w-0 break-words">{turn.text}</Markdown>
      ) : (
        <p className="mt-1 whitespace-pre-wrap break-words font-body-md text-body-md text-on-surface">{turn.text}</p>
      )}
      {turn.cut && <p className="mt-1 font-code-sm text-code-sm text-muted">The rest of this message is not shown here: it is longer than a page shows.</p>}
      {note && <NoteLines notes={[note]} className="mt-1" />}
    </li>
  );
}

function ActivityRow({ entry }: { entry: DriverActivityView }) {
  return (
    <li className="rounded border border-dashed border-outline-variant px-3 py-1.5" data-testid={`driver-activity-${entry.seq}`}>
      <div className="flex flex-wrap items-baseline gap-2 font-code-sm text-code-sm">
        <span className="text-on-surface-variant">{activityLabel(entry.kind)}</span>
        <span className="min-w-0 break-words text-on-surface">{entry.title}</span>
        {!entry.over && (
          <Chip tone="primary" size="sm" className="cursor-default">
            under way
          </Chip>
        )}
      </div>
      {entry.detail !== "" && (
        <details className="mt-1">
          <summary className="cursor-pointer font-code-sm text-code-sm text-muted">as it was reported</summary>
          <pre className="mt-1 max-h-60 overflow-y-auto overflow-x-hidden whitespace-pre-wrap break-words font-code-sm text-code-sm text-on-surface-variant">{entry.detail}</pre>
        </details>
      )}
    </li>
  );
}

/** One request of Codex's that waits: its own words, and the answers it offers. */
function RequestCard({ request, activity, onStale }: { request: DriverRequestView; activity: DriverActivityView[]; onStale: () => void }) {
  const model = requestModel(request.method, request.body_json);
  const [busy, setBusy] = useState(false);
  const [problem, setProblem] = useState<string | null>(null);
  const answering = useRef(false);
  const head = useRef<HTMLDivElement | null>(null);
  const shown = useShown(request.row, request.shown, head, onStale);
  // A request to approve a change to files carries no patch. The item Codex reports for the
  // change does (its files, and the patch for each): it is found by the item's id.
  const about = model.kind === "files" && model.item !== null ? activity.find((entry) => entry.item === model.item) : undefined;

  const answer = async (value: unknown) => {
    if (answering.current) return;
    answering.current = true;
    setBusy(true);
    setProblem(null);
    try {
      await invoke<null>("native_driver_request_answer", { row: request.row, answerJson: JSON.stringify(value) });
    } catch (e) {
      // Only a refusal says that nothing was sent. Anything else may have been taken.
      const failure = failureOf(e);
      setProblem(failure.sure ? failure.words : `Whether your answer was taken could not be confirmed: ${failure.words}. This request, or its record below, will say.`);
      if (!failure.sure) onStale();
    } finally {
      answering.current = false;
      setBusy(false);
    }
  };
  // No answer before bot-hq has taken the word that the request is before the user.
  const locked = !shown.known || busy;

  return (
    <li className="rounded border border-warning/40 bg-warning/5 px-3 py-2" data-testid={`driver-request-${request.row}`}>
      <div ref={head} data-testid={`driver-request-head-${request.row}`}>
        <p className="font-body-md text-body-md font-semibold text-on-surface">{model.title}</p>
        {model.lines.map((line, i) => (
          <p key={i} className="mt-1 break-words font-code-sm text-code-sm">
            <span className="text-on-surface-variant">{line.label}: </span>
            {/* A long text scrolls inside its own box, so that the head of the request stays small enough to be in view. */}
            <span className={cn("whitespace-pre-wrap text-on-surface", (line.text.length > 240 || line.text.includes("\n")) && "block max-h-40 overflow-y-auto overflow-x-hidden")}>{line.text}</span>
          </p>
        ))}
      </div>
      {model.kind === "files" &&
        (about ? (
          <div className="mt-1">
            <p className="font-code-sm text-code-sm text-on-surface-variant">
              The change, as Codex reported it ({about.title}). A long one is cut, and says so. bot-hq reads nothing from the folder itself.
            </p>
            <pre
              className="mt-1 max-h-60 overflow-y-auto overflow-x-hidden whitespace-pre-wrap break-words rounded bg-surface-container-high px-2 py-1 font-code-sm text-code-sm text-on-surface"
              data-testid={`driver-request-patch-${request.row}`}
            >
              {about.detail}
            </pre>
          </div>
        ) : (
          <p className="mt-1 font-code-sm text-code-sm text-warning">
            Codex has not reported what this change is: nothing that names its files has come yet. bot-hq does not read the folder to guess it.
          </p>
        ))}

      {model.choices.length > 0 && (
        <ul className="mt-2 space-y-1">
          {model.choices.map((choice, i) => (
            <li key={i} className="flex flex-wrap items-baseline gap-2">
              <Button size="sm" variant={choice.tone === "primary" ? "primary" : "secondary"} tone={choice.tone === "warning" ? "warning" : undefined} disabled={locked} onClick={() => void answer(choice.answer)}>
                {choice.label}
              </Button>
              <span className="min-w-0 break-words font-code-sm text-code-sm text-on-surface-variant">{choice.gloss}</span>
            </li>
          ))}
        </ul>
      )}
      {model.kind === "questions" && <QuestionForm row={request.row} questions={model.questions} locked={locked} onAnswer={(value) => void answer(value)} />}
      {model.kind === "other" && <p className="mt-1 font-code-sm text-code-sm text-warning">This window has no answer to offer for it. Ending the conversation withdraws it.</p>}

      {!shown.known &&
        (shown.canTell ? (
          <p className="mt-1 font-code-sm text-code-sm text-muted">It can be answered once it is in view and bot-hq has noted that it is before you.</p>
        ) : (
          <p className="mt-1 font-code-sm text-code-sm text-warning">This window cannot tell whether this request is in view, so it is not said to be before you, and cannot be answered here.</p>
        ))}
      {shown.problem && !shown.known && (
        <p role="status" className="mt-1 break-words font-code-sm text-code-sm text-warning">
          {shown.problem}
        </p>
      )}
      {problem && (
        <p role="alert" className="mt-1 break-words font-code-sm text-code-sm text-error">
          {problem}
        </p>
      )}
      <details className="mt-1">
        <summary className="cursor-pointer font-code-sm text-code-sm text-muted">Everything Codex sent</summary>
        <pre className="mt-1 max-h-60 overflow-y-auto overflow-x-hidden whitespace-pre-wrap break-words font-code-sm text-code-sm text-on-surface-variant">{model.raw}</pre>
      </details>
    </li>
  );
}

/** Codex's questions, each with one answer: an option that is picked, or what is typed.
 *  `row` is the request's: two requests can ask under the same question ids, and the options of
 *  one must not be picked for the other. */
function QuestionForm({ row, questions, locked, onAnswer }: { row: number; questions: Question[]; locked: boolean; onAnswer: (answer: unknown) => void }) {
  const [picked, setPicked] = useState<Record<string, string>>({});
  const [typed, setTyped] = useState<Record<string, string>>({});
  const [missing, setMissing] = useState<string | null>(null);
  const submit = () => {
    // What is typed is the answer when something is typed; else the option that is picked.
    const said: Record<string, string> = {};
    for (const question of questions) said[question.id] = (typed[question.id] ?? "") !== "" ? typed[question.id] : (picked[question.id] ?? "");
    const built = answersFor(questions, said);
    if ("missing" in built) return setMissing(built.missing);
    setMissing(null);
    onAnswer(built.answer);
  };
  return (
    <div className="mt-2 space-y-2">
      {questions.map((question) => (
        <fieldset key={question.id} className="min-w-0">
          {question.header !== "" && <legend className="font-code-sm text-code-sm text-on-surface-variant">{question.header}</legend>}
          <p className="whitespace-pre-wrap break-words font-body-md text-body-md text-on-surface">{question.question}</p>
          {question.options.map((option) => (
            <label key={option.label} className="mt-1 flex items-baseline gap-2 font-code-sm text-code-sm text-on-surface">
              <input
                type="radio"
                name={`request-${row}-question-${question.id}`}
                disabled={locked}
                checked={picked[question.id] === option.label}
                onChange={() => setPicked((current) => ({ ...current, [question.id]: option.label }))}
              />
              <span>
                {option.label}
                {option.description !== "" && <span className="text-on-surface-variant"> {option.description}</span>}
              </span>
            </label>
          ))}
          {question.free && (
            <Input
              className="mt-1"
              aria-label={question.question || question.header || question.id}
              type={question.secret ? "password" : "text"}
              autoComplete="off"
              disabled={locked}
              value={typed[question.id] ?? ""}
              placeholder={question.options.length > 0 ? "or another answer" : ""}
              onChange={(e) => setTyped((current) => ({ ...current, [question.id]: e.target.value }))}
            />
          )}
          {question.secret && <p className="mt-1 font-code-sm text-code-sm text-muted">Codex marked this answer as secret: it is sent, and bot-hq keeps it nowhere.</p>}
        </fieldset>
      ))}
      <Button size="sm" variant="primary" disabled={locked} onClick={submit}>
        Answer
      </Button>
      {missing !== null && (
        <p role="alert" className="font-code-sm text-code-sm text-error">
          An answer is missing: {missing}
        </p>
      )}
    </div>
  );
}

/** The newest requests that wait no more: what is written of each. Nothing is answered here. */
function Records({ records }: { records: DriverRequestRecordView[] }) {
  return (
    <details className="mt-3 rounded border border-outline-variant px-3 py-2" data-testid="driver-records">
      <summary className="cursor-pointer font-code-sm text-code-sm text-on-surface-variant">Earlier requests ({records.length})</summary>
      <ul className="mt-2 space-y-2">
        {records.map((record) => {
          const model = requestModel(record.method, record.body_json);
          const answered = answerWords(record.method, record.answer_json);
          return (
            <li key={record.row} className="font-code-sm text-code-sm">
              <p className="text-on-surface">
                {model.title}
                {model.lines.length > 0 && <span className="break-words text-on-surface-variant">: {model.lines[0].text}</span>}
              </p>
              <p className="break-words text-on-surface">{record.standing}</p>
              {answered !== null && <p className="break-words text-on-surface-variant">Your answer: {answered}</p>}
              {record.why && <p className="whitespace-pre-wrap break-words text-on-surface-variant">{record.why}</p>}
              <p className="text-muted">
                asked <RelativeTime iso={record.at} fallback="at a time that cannot be read" />
              </p>
            </li>
          );
        })}
      </ul>
    </details>
  );
}

import { useCallback, useEffect, useLayoutEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { errorMessage, useTauriQuery } from "../hooks/useInvoke";
import type {
  DriverActivityView,
  DriverHistoryView,
  DriverRequestRecordView,
  DriverRequestView,
  DriverSaidView,
  DriverStatusView,
  DriverTurnView,
} from "../lib/bindings";
import {
  activityLabel,
  answerWords,
  answersFor,
  attemptFor,
  composerFor,
  deliveryNote,
  mergeTurns,
  requestModel,
  speakerOf,
  standingOf,
  timeline,
  type Attempt,
  type Question,
} from "../lib/nativeDriver";
import type { Note, Outcome } from "../lib/nativeTasks";
import { cn } from "../lib/cn";
import { ConfirmDialog } from "./ConfirmDialog";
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
// - **A message keeps its own id with its text** until the backend has
//   answered for it. The same text sent again is the same message, and what
//   was written is never cleared before it was taken.
// - **A word names what it was shown for.** Stop turn names the conversation
//   and the turn that were on screen at the click, End conversation the
//   conversation; a message names the conversation that is there, or none
//   when it is to begin one. An asking is taken back when what it was about
//   is no longer there.
// - **A request is said to be shown only when it is.** The window says so
//   for a request once it is drawn here and the window is to be seen, and no
//   answer can be clicked before the backend has taken that word.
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
  const [draft, setDraft] = useState("");
  const [sending, setSending] = useState(false);
  const attempt = useRef<Attempt | null>(null);
  // Two clicks in one frame both see `sending` as false: the ref is what refuses the second.
  const inFlight = useRef(false);
  const composer = composerFor(now);
  const send = async () => {
    const text = draft;
    if (!composer.can || inFlight.current || text.trim() === "") return;
    inFlight.current = true;
    // The id is kept with the text before anything is asked: whatever becomes of the answer,
    // the same text goes out under the same id.
    const mine = attemptFor(attempt.current, text, () => crypto.randomUUID());
    attempt.current = mine;
    setSending(true);
    setSaid(null);
    try {
      const taken = await invoke<DriverSaidView>("native_driver_send", { project, request: mine.request, conversation: composer.conversation, text });
      attempt.current = null;
      setDraft("");
      if (taken.already) {
        setSaid({ tone: "neutral", headline: "This message was on record already", code: null, lines: ["Nothing was saved or sent a second time."] });
      }
    } catch (e) {
      setSaid({ tone: "error", headline: "The message was not taken", code: null, lines: [errorMessage(e), "What you wrote is still in the box."] });
    } finally {
      inFlight.current = false;
      setSending(false);
    }
  };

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
      setSaid({ tone: "error", headline: what.kind === "stop" ? "The turn was not stopped" : "The conversation was not ended", code: null, lines: [errorMessage(e)] });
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

  // ---- Codex's requests: said to be shown once they are drawn in a window that is to be seen.
  const requests = now?.requests ?? [];
  const toShow = requests.filter((request) => !request.shown).map((request) => request.row);
  const toShowKey = toShow.join(",");
  const saidShown = useRef(new Set<number>());
  useEffect(() => {
    if (toShowKey === "") return;
    const rows = toShowKey.split(",").map(Number);
    const say = () => {
      if (document.visibilityState !== "visible") return;
      for (const row of rows) {
        if (saidShown.current.has(row)) continue;
        saidShown.current.add(row);
        // A refusal means that it waits no more, or that its time was up: the next reading
        // says which. A word that never arrived may be said again at the next reading.
        invoke<null>("native_driver_request_shown", { row }).catch(() => saidShown.current.delete(row));
      }
    };
    say();
    document.addEventListener("visibilitychange", say);
    return () => document.removeEventListener("visibilitychange", say);
  }, [toShowKey]);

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
              <RequestCard key={request.row} request={request} activity={now?.activity ?? []} />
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
          disabled={!composer.can || sending}
          placeholder={composer.can ? "Write to the project's Driver" : ""}
          onChange={(e) => setDraft(e.target.value)}
          onKeyDown={(e) => {
            if (e.key === "Enter" && !e.shiftKey && !e.nativeEvent.isComposing) {
              e.preventDefault();
              void send();
            }
          }}
        />
        <div className="mt-2 flex flex-wrap items-center gap-2">
          <Button size="sm" variant="primary" disabled={!composer.can || sending || draft.trim() === ""} onClick={() => void send()}>
            Send
          </Button>
          {composer.hint && <span className="min-w-0 break-words font-code-sm text-code-sm text-muted">{composer.hint}</span>}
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
        {turn.over !== "chat" && <span>by {turn.over}</span>}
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
function RequestCard({ request, activity }: { request: DriverRequestView; activity: DriverActivityView[] }) {
  const model = requestModel(request.method, request.body_json);
  const [busy, setBusy] = useState(false);
  const [problem, setProblem] = useState<string | null>(null);
  const answering = useRef(false);
  // What the request is about, when the Driver's own item says more than the request does:
  // for a change to files, which files.
  const about = model.kind === "files" && model.item !== null ? activity.find((entry) => entry.item === model.item) : undefined;

  const answer = async (value: unknown) => {
    if (answering.current) return;
    answering.current = true;
    setBusy(true);
    setProblem(null);
    try {
      await invoke<null>("native_driver_request_answer", { row: request.row, answerJson: JSON.stringify(value) });
    } catch (e) {
      setProblem(errorMessage(e));
    } finally {
      answering.current = false;
      setBusy(false);
    }
  };
  const locked = !request.shown || busy;

  return (
    <li className="rounded border border-warning/40 bg-warning/5 px-3 py-2" data-testid={`driver-request-${request.row}`}>
      <p className="font-body-md text-body-md font-semibold text-on-surface">{model.title}</p>
      {model.lines.map((line, i) => (
        <p key={i} className="mt-1 break-words font-code-sm text-code-sm">
          <span className="text-on-surface-variant">{line.label}: </span>
          <span className="whitespace-pre-wrap text-on-surface">{line.text}</span>
        </p>
      ))}
      {about && (
        <p className="mt-1 whitespace-pre-wrap break-words font-code-sm text-code-sm text-on-surface-variant">
          {about.title}
          {about.detail !== "" && `\n${about.detail}`}
        </p>
      )}
      {model.kind === "files" && <p className="mt-1 font-code-sm text-code-sm text-muted">The change itself is not shown here: only which files, as far as Codex has reported them.</p>}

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

      {!request.shown && <p className="mt-1 font-code-sm text-code-sm text-muted">It can be answered once bot-hq has noted that it is before you.</p>}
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

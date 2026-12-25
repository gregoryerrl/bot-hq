/** Find in record: what the dialog asks and what it says, without the window. */
import type { FindKind, FindOrder, FindPlace, FindQuestion, FindSource, FindState, FindText, FindWho, RecordSpot } from "../lib/bindings";
import { relaySessionPath } from "./shellSetting";

export interface Filters {
  kind: FindKind | "";
  who: FindWho | "";
  project: string;
  open: "" | "open" | "closed";
  session: { id: string; title: string } | null;
  /** Days as a date field gives them (`2026-12-25`), both included. */
  from: string;
  until: string;
}

export const NO_FILTERS: Filters = { kind: "", who: "", project: "", open: "", session: null, from: "", until: "" };

export const KINDS: Record<FindKind, string> = { message: "Messages", document: "Documents", card: "Cards and decisions", library: "Context Library" };
export const WHOSE: Record<FindWho, string> = { user: "You", driver: "A Driver", agent: "Other agents", host: "bot-hq" };
const SAID_BY: Record<FindWho, string> = { user: "you", driver: "a Driver", agent: "an agent", host: "bot-hq" };

/** The start of a day on this clock in ms, `after` days later; null for none. */
export function dayStart(day: string, after = 0): number | null {
  const parts = /^(\d{4,6})-(\d\d)-(\d\d)$/.exec(day);
  if (!parts) return null;
  const at = new Date(Number(parts[1]), Number(parts[2]) - 1, Number(parts[3]) + after).getTime();
  return Number.isFinite(at) ? at : null;
}

export function toQuestion(typed: string, filters: Filters, order: FindOrder): FindQuestion {
  return {
    typed,
    kinds: filters.kind ? [filters.kind] : [],
    who: filters.who ? [filters.who] : [],
    project: filters.project || null,
    open: filters.open ? filters.open === "open" : null,
    session_id: filters.session?.id ?? null,
    from: dayStart(filters.from),
    before: dayStart(filters.until, 1),
    order,
  };
}

/** A text in pieces; `mark` numbers those that matched. */
export function pieces({ text, marks }: FindText): { text: string; mark?: number }[] {
  const out: { text: string; mark?: number }[] = [];
  let at = 0;
  marks.forEach(({ from, to }, mark) => {
    if (from > at) out.push({ text: text.slice(at, from) });
    out.push({ text: text.slice(from, to), mark });
    at = to;
  });
  if (at < text.length) out.push({ text: text.slice(at) });
  return out;
}

const number = (n: number) => n.toLocaleString("en-US");
const gigabytes = (round: (n: number) => number, bytes: number) => `${(round(bytes / 1e8) / 10).toFixed(1)} GB`;
const hitsWord = (n: number) => (n === 1 ? "1 hit" : `${number(n)} hits`);

/** How many there are, as far as it is known: "best first" counts them all and
 *  lists a thousand at most, "newest first" goes on without a count. */
export function countWords(found: { total: number | null; rows: number; hits: number; more: boolean }): string {
  if (found.total === null) return found.more ? `The newest ${number(found.hits)}` : hitsWord(found.hits);
  return found.total > found.rows ? `The best ${number(found.rows)} of ${number(found.total)}` : hitsWord(found.total);
}

/** What the index still lacks, or null when it is complete. */
export function stateWords(state: FindState | undefined): string | null {
  switch (state?.kind) {
    case "starting":
      return "bot-hq has just started and has not opened the index of the record yet.";
    case "building":
      return `The index is being made: indexed up to message ${number(state.done)} of ${number(state.last)}. Newer ones may be missing.`;
    case "low_disk":
      // Rounded away from each other: what is short never reads as enough.
      return `The index waits for disk space: ${gigabytes(Math.floor, state.free)} are free, and it goes on at ${gigabytes(Math.ceil, state.needed)}. What is new may be missing.`;
    case "failed":
      return `The index stands still at "${state.step}"${state.code ? ` (SQLite error ${state.code})` : ""} and is tried again. What is new may be missing.`;
    default:
      return null;
  }
}

/** What a hit is, in a word. */
export function kindWord(place: FindPlace): string {
  if (place.kind === "message") return "Message";
  if (place.kind === "document") return "Document";
  if (place.kind === "library") return "Library";
  return place.status === "answered" ? "Decision" : "Card";
}

/** What `list_projects` and the index call the files that belong to every project. */
export const LIBRARY_ROOT = "_globals";

export const projectWord = (project: string | null) => (project === LIBRARY_ROOT ? "every project" : (project ?? "no project"));

export const sessionTitle = (source: FindSource) => source.session?.title || "Untitled session";

/** Who said it or decided it. A document or a file says nothing here: the record
 *  does not tell whose hand wrote it. */
export function whoWords(source: FindSource): string | null {
  if (source.place.kind === "message") return `said by ${SAID_BY[source.who]}`;
  return source.place.kind === "card" && source.place.status === "answered" ? `decided by ${SAID_BY[source.who]}` : null;
}

const UNANSWERED: Record<string, string> = {
  pending: "Not answered yet.",
  queued: "Not answered yet.",
  superseded: "Replaced by another card before it was answered.",
  withdrawn: "Withdrawn before it was answered.",
  auto_running: "Run without asking you.",
  auto_resolved: "Run without asking you.",
};

/** How a card stands: what was picked and by whom, or that nobody has. */
export function cardWords(place: Extract<FindPlace, { kind: "card" }>): string {
  if (place.status !== "answered") return UNANSWERED[place.status] ?? `Not answered (${place.status}).`;
  const picked = place.picked ? `Answered “${place.picked}”` : "Answered";
  return place.decided_by ? `${picked} by ${place.decided_by}.` : `${picked}: ${place.decided_by_unknown ?? "who answered is unknown"}.`;
}

/** Cards have their numbers in the index from here on (`record_index`). */
const CARDS_FROM = 2 ** 41;
/** A card's own number, as the tray lists it. */
export const cardId = (row: number) => row - CARDS_FROM;

/** The session's page at one message, as a view of the record. */
export const recordPath = (session: string, message: number) => `${relaySessionPath(session)}?at=${message}`;
/** The same around a moment, in ms: a card has no line of its own. */
export const momentPath = (session: string, ms: number) => `${relaySessionPath(session)}?when=${ms}`;
/** What such an address names; null for the session's live page. */
export function recordSpot(search: URLSearchParams): RecordSpot | null {
  const number = (name: string) => (/^\d{1,15}$/.test(search.get(name) ?? "") ? Number(search.get(name)) : null);
  const [id, at] = [number("at"), number("when")];
  if (id !== null) return { kind: "message", id };
  return at !== null ? { kind: "moment", at } : null;
}

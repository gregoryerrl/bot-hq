/**
 * The meeting transcript as the dialog shows it (slice 1b I): one
 * conversation — You and Assistant — with the researcher's work folded into
 * one card per research turn, and host notices as quiet lines.
 *
 * A research card groups a turn's checks with its answer by the Codex turn
 * id the backend saves on those rows (`turn`), never by which rows happen to
 * sit next to each other: lookups overlap with speech and with each other.
 * Rows saved before turn ids existed are not paired with anything — their
 * consecutive checks fold into one line, and each answer is a card of its
 * own (EYES-2, plan-eyes 09:49Z).
 */

/** One saved transcript row (mirror of the Rust `store::TranscriptRow`). */
export interface TranscriptRow {
  meeting_no: number;
  run_id: number;
  role: string;
  source: string;
  text: string;
  at: string;
  conn?: number | null;
  /** The researcher's Codex turn, on check, research and briefing rows. */
  turn?: string | null;
  /** How long that research turn ran before its answer, in milliseconds. */
  ms?: number | null;
}

/** One question a lookup is answering (build 1): a typed question, or the
 *  request the voice handed off — the provider's wording of it, not
 *  necessarily the user's exact words (EYES-2). */
export interface ResearchQuestion {
  key: string;
  text: string;
  typed: boolean;
  at: string;
}

export interface ResearchItem {
  kind: "research";
  key: string;
  /** The Codex research turn (null for rows saved before turn ids). */
  turn: string | null;
  /** The meeting it belongs to. */
  meeting: number;
  /** `Preparation` for the meeting's orientation, else `Research`. */
  label: "Research" | "Preparation";
  /** Every question of the same turn, in order: a follow-up steered into a
   *  running lookup is its own entry, not folded into the first. */
  questions: ResearchQuestion[];
  checks: string[];
  answers: string[];
  /** The backend saw the turn end with no answer saved (build 1). */
  unanswered: boolean;
  ms: number | null;
  at: string;
}

export type TranscriptItem =
  | { kind: "divider"; key: string; meeting: number; at: string }
  | { kind: "say"; key: string; who: "user" | "assistant"; typed: boolean; text: string; at: string }
  | ResearchItem
  | { kind: "checks"; key: string; checks: string[]; at: string }
  | { kind: "notice"; key: string; text: string; tone: "muted" | "warning"; at: string };

/** A check row's text without its `Checking: ` lead. */
export function checkText(text: string): string {
  return text.replace(/^Checking:\s*/, "");
}

/** `12 s`, `1 min 5 s`. */
export function duration(ms: number): string {
  const s = Math.max(0, Math.round(ms / 1000));
  return s < 60 ? `${s} s` : `${Math.floor(s / 60)} min ${s % 60} s`;
}

/** The rows as conversation items, in order. */
export function buildItems(rows: readonly TranscriptRow[]): TranscriptItem[] {
  const items: TranscriptItem[] = [];
  const cards = new Map<string, ResearchItem>();
  // Typed questions saved before their turn's card exists: the card takes them.
  const asked = new Map<string, ResearchQuestion[]>();
  let meeting: number | null = null;
  rows.forEach((r, i) => {
    const key = `${r.meeting_no}-${i}`;
    if (r.meeting_no !== meeting) {
      items.push({ kind: "divider", key: `d-${key}`, meeting: r.meeting_no, at: r.at });
      meeting = r.meeting_no;
    }
    if (r.role === "user" && r.source === "typed" && r.turn) {
      const id = `${r.meeting_no}:${r.turn}`;
      const q: ResearchQuestion = { key: `q-${key}`, text: r.text, typed: true, at: r.at };
      const card = cards.get(id);
      if (card) card.questions.push(q);
      else asked.set(id, [...(asked.get(id) ?? []), q]);
    }
    const research =
      r.role === "check" || r.role === "research" || r.role === "briefing" || r.role === "ask" || r.role === "unanswered";
    if (research && r.turn) {
      const id = `${r.meeting_no}:${r.turn}`;
      let card = cards.get(id);
      if (!card) {
        card = { kind: "research", key: `r-${id}`, turn: r.turn, meeting: r.meeting_no, label: "Research",
          questions: asked.get(id) ?? [], checks: [], answers: [], unanswered: false, ms: null, at: r.at };
        cards.set(id, card);
        items.push(card);
      }
      if (r.role === "ask") {
        card.questions.push({ key: `q-${key}`, text: r.text, typed: false, at: r.at });
        return;
      }
      if (r.role === "unanswered") {
        card.unanswered = true;
        if (r.ms != null) card.ms = r.ms;
        return;
      }
      // The orientation's checks are marked from its first one.
      if (r.source === "orientation") card.label = "Preparation";
      if (r.role === "check") {
        card.checks.push(checkText(r.text));
      } else {
        card.answers.push(r.text);
        if (r.role === "briefing") card.label = "Preparation";
        if (r.ms != null) card.ms = r.ms;
      }
      return;
    }
    switch (r.role) {
      case "user":
      case "assistant":
        items.push({ kind: "say", key, who: r.role, typed: r.source === "typed", text: r.text, at: r.at });
        break;
      case "check": {
        const prev = items[items.length - 1];
        if (prev?.kind === "checks") prev.checks.push(checkText(r.text));
        else items.push({ kind: "checks", key, checks: [checkText(r.text)], at: r.at });
        break;
      }
      case "research":
      case "briefing":
        items.push({
          kind: "research",
          key,
          turn: null,
          meeting: r.meeting_no,
          questions: [],
          label: r.role === "briefing" ? "Preparation" : "Research",
          checks: [],
          answers: [r.text],
          unanswered: false,
          ms: r.ms ?? null,
          at: r.at,
        });
        break;
      case "ask":
      case "unanswered":
        // Without its turn, it has no card to belong to.
        break;
      default:
        items.push({ kind: "notice", key, text: r.text, tone: r.source === "host" ? "warning" : "muted", at: r.at });
    }
  });
  return items;
}

/** A question shortened to one line. */
export function clipQuestion(text: string, max = 80): string {
  const q = text.trim();
  return q.length > max ? `${q.slice(0, max - 1)}…` : q;
}

/** A research card's one-line summary: `Research · 4 checks · 12 s`.
 *  `running` is true only while the backend reports THIS card's turn as
 *  running; otherwise an answerless card says whether the backend saw it end
 *  without one (`not answered`) or nothing says (`no recorded answer`). */
export function researchSummary(card: ResearchItem, running = false): string {
  const first = card.questions[0]?.text.trim();
  const more = card.questions.length > 1 ? ` (+${card.questions.length - 1} more)` : "";
  const parts: string[] = [first ? `${card.label}: ${clipQuestion(first)}${more}` : card.label];
  if (card.checks.length > 0) parts.push(`${card.checks.length} ${card.checks.length === 1 ? "check" : "checks"}`);
  if (card.ms !== null) parts.push(duration(card.ms));
  if (card.answers.length === 0) parts.push(running ? "running" : card.unanswered ? "not answered" : "no recorded answer");
  return parts.join(" · ");
}

/** The questions still open in meeting `meeting` (build 1): lookups running
 *  now, and lookups the backend saw end without an answer that the user has
 *  not dismissed. Questions the voice answers itself, without a lookup, are
 *  not tracked: nothing marks them answered or not. */
export function openQuestions(
  items: readonly TranscriptItem[],
  meeting: number | null,
  running: ReadonlyMap<string, number>,
  dismissed: ReadonlySet<string>,
): { running: ResearchItem[]; notAnswered: ResearchItem[] } {
  const cards = items.filter(
    (i): i is ResearchItem => i.kind === "research" && i.turn !== null && i.label === "Research" && i.meeting === meeting,
  );
  return {
    // A turn with its answer or its end saved is not running, even if its
    // end event was missed.
    running: cards.filter((c) => running.has(c.turn!) && c.answers.length === 0 && !c.unanswered),
    // The saved end wins over a running mark that came late — a Resume's
    // snapshot can re-add a turn that has ended (EYES-2 5fab5f49).
    notAnswered: cards.filter((c) => c.unanswered && c.answers.length === 0 && !dismissed.has(c.key)),
  };
}

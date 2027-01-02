/**
 * The Desk as a pure function of what stands at each project: one card for
 * each registration, in the group of its highest need. Nothing of a chat or of
 * a document's text is read for it.
 */
import type { ActionItemView } from "../lib/bindings";
import type { Card } from "./cards";
import type { CriticalRow } from "./critical";
import type { DriverState } from "./driverWords";
import type { Member } from "./model";
import { UNASSIGNED_LABEL, type Place } from "./places";
import { projectPath, relaySessionPath, relayTaskPath } from "./shellSetting";
import type { StationYours, Undriven } from "./stations";

/** What waits for the user, by what it takes of them. The four are never one
 *  number: a question holds work up, a document does not. */
export interface Waits {
  cards: number;
  replies: number;
  asks: number;
  documents: number;
}
export type Wait = keyof Waits;
const WAITS: Wait[] = ["cards", "replies", "asks", "documents"];

const plural = (n: number, one: string, more = `${one}s`) => `${n} ${n === 1 ? one : more}`;

/** `3 cards`, `1 reply`, `2 tasks ask`, `4 documents`: the one way each is said. */
export const WAIT_WORDS: Record<Wait, (n: number) => string> = {
  cards: (n) => plural(n, "card"),
  replies: (n) => plural(n, "reply", "replies"),
  asks: (n) => plural(n, "task asks", "tasks ask"),
  documents: (n) => plural(n, "document"),
};

export function waitsAt({ cards, docs, members, ownHalt }: StationYours): Waits {
  const sessions = members.filter((m) => m.kind === "session").length;
  return { cards: cards.length, replies: sessions + (ownHalt ? 1 : 0), asks: members.length - sessions, documents: docs.length };
}

/** What waits in every project, and in the sessions whose project is not read:
 *  those wait as well, wherever they belong. */
export function waitsOver(
  { list, rest, unread }: { list: Place[]; rest: Undriven | null; unread: Member[] },
  open: { cards: Card[]; docs: ActionItemView[] },
): Waits {
  const ids = new Set(unread.map((m) => m.id));
  const unplaced: StationYours = {
    cards: open.cards.filter((c) => ids.has(c.session_id)),
    docs: open.docs.filter((d) => ids.has(d.session_id)),
    members: unread.filter((m) => m.move === "yours" && (m.kind === "task" || m.cards === 0)),
    ownHalt: false,
  };
  const all = [...list.map((p) => p.at.yours), ...(rest ? [rest.yours] : []), unplaced].map(waitsAt);
  const sum = (k: Wait) => all.reduce((n, w) => n + w[k], 0);
  return { cards: sum("cards"), replies: sum("replies"), asks: sum("asks"), documents: sum("documents") };
}

/** The parts of it that are not none, in order. */
export const waitParts = (waits: Waits): [Wait, number][] => WAITS.flatMap((k): [Wait, number][] => (waits[k] > 0 ? [[k, waits[k]]] : []));

/** What the Desk can be kept to, by `?show=`. */
export type Show = "waiting" | "sessions" | Wait;
export const showOf = (word: string | null): Show | null =>
  word === "waiting" || word === "sessions" ? word : (WAITS.find((k) => k === word) ?? null);

/** `unknown`: nothing is known to wait there, and not everything that could say
 *  so was read. */
export type Need = "critical" | "waiting" | "working" | "unknown" | "quiet";
const NEEDS: Need[] = ["critical", "waiting", "working", "unknown", "quiet"];

/** A way from a card of the Desk to what it counts. */
export interface DeskLink {
  kind: Wait | "sessions" | "yours" | "busy";
  words: string;
  /** What of it is urgent, in words. */
  urgent?: string;
  /** What of it only the user may answer, in words. */
  only?: string;
  to: string;
}

export interface DeskCard {
  /** Its project's name; no project has the empty one. */
  id: string;
  project: string | null;
  label: string;
  /** `null` for what belongs to no project: no Driver stands there. */
  state: DriverState | null;
  need: Need;
  critical: CriticalRow[];
  waits: Waits;
  links: DeskLink[];
  /** Its sessions, its Driver left out. */
  sessions: DeskLink[];
  /** How many sessions and planner tasks work, its Driver left out. */
  atWork: number;
  /** When its Driver last wrote, where that is known. */
  saidAt: string | null;
}

const part = (n: number, of: number, word: string) => (n === 0 ? undefined : n === of ? word : `${n} ${word}`);

function linksOf(project: string | null, yours: StationYours): DeskLink[] {
  const waits = waitsAt(yours);
  const sessions = yours.members.filter((m) => m.kind === "session");
  const tasks = yours.members.filter((m) => m.kind === "task");
  const { cards, docs } = yours;
  // One of a kind is opened itself, several as their list.
  const to: Record<Wait, string> = {
    cards: projectPath(project, "queue", cards.length === 1 ? { card: cards[0].choice_id } : {}),
    replies: waits.replies > 1 ? projectPath(project, "standing") : yours.ownHalt ? projectPath(project) : relaySessionPath(sessions[0]?.id ?? ""),
    asks: tasks.length === 1 ? relayTaskPath(tasks[0].project, tasks[0].id) : projectPath(project, "standing"),
    documents: projectPath(project, "documents", docs.length === 1 ? { doc: String(docs[0].id) } : { show: "foryou" }),
  };
  return waitParts(waits).map(([kind, n]) => ({
    kind,
    words: WAIT_WORDS[kind](n),
    to: to[kind],
    ...(kind === "cards" && {
      urgent: part(cards.filter((c) => c.urgent_reason).length, n, "urgent"),
      only: part(cards.filter((c) => c.user_only_reason).length, n, "only you"),
    }),
  }));
}

export interface DeskInput {
  list: Place[];
  rest: Undriven | null;
  critical: CriticalRow[];
  owner: (sessionId: string) => string | null | undefined;
  working: (sessionId: string) => boolean;
  stateOf: (place: Place) => DriverState;
  unsure: (project: string | null) => boolean;
}

/** A card for each registration, then one for what belongs to none. */
export function deskCards({ list, rest, critical, owner, working, stateOf, unsure }: DeskInput): DeskCard[] {
  const card = (
    project: string | null,
    label: string,
    state: DriverState | null,
    at: Pick<Undriven, "items" | "yours">,
    saidAt: string | null,
  ): DeskCard => {
    const members = at.items.flatMap((i) => i.members);
    const sessions = members.filter((m) => m.kind === "session");
    const yours = sessions.filter((m) => m.move === "yours").length;
    const busy = sessions.filter((m) => working(m.id)).length;
    const atWork = busy + members.filter((m) => m.kind === "task" && m.move === "watching").length;
    const mine = critical.filter((r) => r.counted && r.of.some((id) => owner(id) === project));
    const waits = waitsAt(at.yours);
    const agents = projectPath(project, "agents");
    const ways: DeskLink[] = [{ kind: "sessions", words: sessions.length === 0 ? "No sessions" : plural(sessions.length, "session"), to: agents }];
    if (yours > 0) ways.push({ kind: "yours", words: `${yours} your move`, to: `${agents}#yours` });
    if (busy > 0) ways.push({ kind: "busy", words: `${busy} working`, to: `${agents}#busy` });
    const works = atWork > 0 || state?.tone === "works";
    return {
      id: project ?? "",
      project,
      label,
      state,
      need: mine.length > 0 ? "critical" : waitParts(waits).length > 0 ? "waiting" : works ? "working" : unsure(project) ? "unknown" : "quiet",
      critical: mine,
      waits,
      links: linksOf(project, at.yours),
      sessions: ways,
      atWork,
      saidAt,
    };
  };
  return [
    ...list.map((p) => card(p.project, p.label, stateOf(p), p.at, p.driver?.saidAt ?? null)),
    ...(rest ? [card(null, UNASSIGNED_LABEL, null, rest, null)] : []),
  ];
}

/** Whether a card stands under what the Desk is kept to. */
export function standsUnder(card: DeskCard, show: Show | null, name: string): boolean {
  if (!`${card.label} ${card.project ?? ""}`.toLowerCase().includes(name.trim().toLowerCase())) return false;
  if (show === null || show === "sessions") return true;
  return show === "waiting" ? waitParts(card.waits).length > 0 : card.waits[show] > 0;
}

/** The ids of the cards under each need, in the order they are drawn. */
export type DeskOrder = [Need, string[]][];

export function orderOf(cards: DeskCard[]): DeskOrder {
  const sorted = [...cards].sort((a, b) => a.label.localeCompare(b.label) || (a.id < b.id ? -1 : 1));
  return NEEDS.map((need) => [need, sorted.filter((c) => c.need === need).map((c) => c.id)]);
}

/** The order as it stood, for as long as the user has hold of it: nothing in it
 *  moves, a new card comes last in its group, one that `is` no more goes. */
export function heldOrder(before: DeskOrder, now: DeskOrder, is: (id: string) => boolean): DeskOrder {
  const stood = new Set(before.flatMap(([, ids]) => ids));
  return now.map(([need, ids]) => [
    need,
    [...(before.find(([n]) => n === need)?.[1] ?? []).filter(is), ...ids.filter((id) => !stood.has(id))],
  ]);
}

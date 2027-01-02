/**
 * Relay by project, as a pure function of the backend's reads: one place for
 * each registered project, and one for what belongs to none. A place owns its
 * sessions, planner tasks, cards and documents by their project, whoever
 * instructed them last; every one of them stands in one place and is counted
 * there once.
 */
import type { ActionItemView, ControllerSessionView, SessionInfo } from "../lib/bindings";
import type { Card } from "./cards";
import { newestHaltFirst, workItems, type Member, type WorkItem } from "./model";
import type { Registered } from "./projectContract";
import { countsOf, NO_DRIVER, stationOf, stationYours, type StandingReads, type Station, type Undriven } from "./stations";

export interface Place {
  /** The project's name; `null` for what belongs to no registered project. */
  project: string | null;
  label: string;
  /** Its current Driver session, as the registry names it. */
  driverId: string | null;
  /** Has that Driver taken a turn? */
  worked: boolean;
  /** That Driver as it stands; `null` while the open sessions do not hold it. */
  driver: Station | null;
  /** What stands here, its Driver's own cards and documents with it. */
  at: Station | Undriven;
}

export const UNASSIGNED_LABEL = "No project";

/** The project a member belongs to: `null` for none that is registered,
 *  `undefined` while it is not read, which is neither. */
export const placeOfMember = (m: Member, projects: readonly Registered[]): string | null | undefined =>
  m.project === undefined ? undefined : projects.some((p) => p.name === m.project) ? m.project : null;

export function places(
  input: StandingReads & {
    projects: readonly Registered[];
    sessions: Pick<SessionInfo, "id" | "title">[];
    controllers: ControllerSessionView[];
    /** Every item, of every project. */
    items: WorkItem[];
  },
): { list: Place[]; rest: Undriven | null; unread: Member[] } {
  const { projects, sessions, controllers } = input;
  const members = input.items.flatMap((i) => i.members);
  const of = (project: string | null | undefined) => members.filter((m) => placeOfMember(m, projects) === project);
  const folded = (own: Member[]) => workItems(own).sort(newestHaltFirst);
  const list = projects.map((p): Place => {
    const items = folded(of(p.name));
    const session = sessions.find((s) => s.id === p.driverId);
    // Until the list of controllers has caught up with it, nobody's words are
    // taken for the Driver's.
    const controller = controllers.find((c) => c.session_id === p.driverId) ?? { session_id: p.driverId ?? "", slugs: [], last: [] };
    const driver = session ? stationOf(controller, session.title, p.name, items, input) : null;
    return {
      project: p.name,
      label: p.label,
      driverId: p.driverId,
      worked: p.worked,
      driver,
      at: driver ?? undriven(p.name, p.label, items, input),
    };
  });
  const left = folded(of(null));
  return {
    list,
    rest: left.length > 0 ? undriven(null, UNASSIGNED_LABEL, left, input) : null,
    unread: of(undefined),
  };
}

/**
 * The places as they last stood, under what the registry says now: a project
 * that was registered since is there, one that is gone is not, and a new Driver
 * is the one that its project names. `bare` are the places of a first read. A
 * session that has moved since stands in neither project until everything is
 * read: nothing of it can be answered, steered or put back from the old one.
 */
export const keptPlaces = (kept: Place[], bare: Place[], owner: Owner): Place[] =>
  bare.map((now) => {
    const was = kept.find((p) => p.project === now.project);
    if (!was) return now;
    const at = stillOwned(was.at, owner);
    const driver = was.driver && was.driverId === now.driverId ? stillOwned(was.driver, owner) : null;
    return { ...was, label: now.label, driverId: now.driverId, worked: now.worked, driver, at: driver ?? at };
  });

type Owner = (sessionId: string) => string | null | undefined;

/** What stands at a place without the sessions that are not its project's now. */
export function stillOwned<P extends Undriven>(at: P, owner: Owner): P {
  const own = (sessionId: string) => owner(sessionId) === at.project;
  const ownMember = (m: Member) => m.kind === "task" || own(m.id);
  const ownRow = (r: { session_id: string }) => own(r.session_id);
  const members = at.items.flatMap((i) => i.members);
  const { cards, docs } = at.yours;
  if (members.every(ownMember) && cards.every(ownRow) && docs.every(ownRow)) return at;
  const items = workItems(members.filter(ownMember)).sort(newestHaltFirst);
  const yours = { ...at.yours, cards: cards.filter(ownRow), docs: docs.filter(ownRow), members: at.yours.members.filter(ownMember) };
  return { ...at, items, yours, counts: countsOf(yours, items) };
}

function undriven(
  project: string | null,
  title: string,
  items: WorkItem[],
  { cards, docs }: { cards: Card[]; docs: ActionItemView[] },
): Undriven {
  const yours = stationYours({ sessionId: NO_DRIVER, needs: undefined, cards, docs, items });
  return { sessionId: NO_DRIVER, title, project, line: "", items, yours, counts: countsOf(yours, items) };
}

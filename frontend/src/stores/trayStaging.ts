import { create } from "zustand";

/**
 * **Staged tray picks — answers that travel with Send (rc3 D34).**
 *
 * The user's design, verbatim: *"remove the send button on tray items. On
 * Halt, sending a message will also send all of the answers on all tray
 * items."* Clicking a tray option STAGES the pick here instead of resolving
 * it — always, whether or not anyone is working (`DocumentPane`'s tray list
 * passes `onPick={onStage}` unconditionally); Send (or the Stage toggle's
 * delivery at the next boundary) delivers the typed message plus every staged
 * answer as one user response (`send_user_response`), and exactly one ring
 * release fires.
 *
 * What this replaces: each pick resolved on click, and the first one released
 * the ring — so answering the first of three questions while halted started
 * the session and locked the box (D33) before the other two could be answered
 * or a message added.
 *
 *
 * In-memory only, like a half-typed draft: a staged pick the user never sends
 * simply leaves the row pending in the tray, which is exactly where it was.
 */
interface TrayStagingStore {
  /** Delivery/merge events awaiting a backend read outside the query cache. */
  checking: Map<string, number>;
  /** A failed check retains its own event guards. Only its owner retries it. */
  retries: Map<() => void, string>;
  beginCheck: (sessionId: string) => () => void;
  /** session_id -> choice_id -> picked option. */
  staged: Record<string, Record<string, string>>;
  /** session_id -> the picks on cards for the user alone (`user_only_reason`)
   *  which no press of theirs has sent or staged yet. Nothing else takes them
   *  along, and the delivery of another response leaves them staged. */
  held: Record<string, readonly string[]>;
  stage: (sessionId: string, choiceId: string, picked: string, held?: boolean) => void;
  unstage: (sessionId: string, choiceId: string) => void;
  /** The user's own press sent or staged these, or (`false`) took them back. */
  handOver: (sessionId: string, choiceIds: readonly string[], over?: boolean) => void;
  /** Send clears unheld picks. A stage delivery consumes only the named
   *  answers, even when a later press changed the pick for that card. */
  clear: (sessionId: string, delivery?: { choiceIds: readonly string[]; clearBox: boolean }) => void;
  delivered: Record<string, number>;
  /** An outstanding Stage press outlives the page that made it. */
  staging: Record<string, boolean>;
  setStaging: (sessionId: string, pending: boolean) => void;
  /** The session composer staged its box, even if delivery beat the refetch. */
  stagedBox: Record<string, boolean>;
  markBox: (sessionId: string, staged: boolean) => void;
  returned: Record<string, number>;
  tookBack: (sessionId: string) => void;
  /** The staged response, by its id, whose message is on its way from the slot
   *  into the message box that takes it back. Until it is there (`moved`), the
   *  session composer's box holds the same words and is not edited. */
  moving: Record<string, string | null>;
  /** The last one whose message such a box has: the composer's no longer. */
  gone: Record<string, { id: string | null }>;
  move: (sessionId: string, stagedId: string | null) => void;
  moved: (sessionId: string, there: boolean) => void;
}

const NO_PICKS: Record<string, string> = {};

const without = (held: readonly string[] | undefined, ids: readonly string[]) =>
  (held ?? []).filter((id) => !ids.includes(id));

export const useTrayStaging = create<TrayStagingStore>((set) => ({
  checking: new Map(),
  retries: new Map(),
  beginCheck: (id) => {
    const change = (delta: number) => set((s) => {
      const checking = new Map(s.checking);
      const count = (checking.get(id) ?? 0) + delta;
      if (count) checking.set(id, count);
      else checking.delete(id);
      return { checking };
    });
    change(1);
    return () => change(-1);
  },
  delivered: {},
  staging: {},
  setStaging: (id, pending) => set((s) => {
    const staging = { ...s.staging };
    if (pending) staging[id] = true;
    else delete staging[id];
    return { staging };
  }),
  stagedBox: {},
  markBox: (id, staged) => set((s) => ({ stagedBox: { ...s.stagedBox, [id]: staged } })),
  returned: {},
  tookBack: (id) => set((s) => ({
    stagedBox: { ...s.stagedBox, [id]: false },
    returned: { ...s.returned, [id]: (s.returned[id] ?? 0) + 1 },
  })),
  moving: {},
  gone: {},
  move: (id, stagedId) => set((s) => ({ moving: { ...s.moving, [id]: stagedId } })),
  moved: (id, there) => set((s) => {
    if (!(id in s.moving)) return s;
    const { [id]: stagedId, ...moving } = s.moving;
    return { moving, gone: there ? { ...s.gone, [id]: { id: stagedId } } : s.gone };
  }),
  staged: {},
  held: {},
  stage: (sessionId, choiceId, picked, held = false) =>
    set((s) => ({
      staged: {
        ...s.staged,
        [sessionId]: { ...(s.staged[sessionId] ?? {}), [choiceId]: picked },
      },
      held: { ...s.held, [sessionId]: [...without(s.held[sessionId], [choiceId]), ...(held ? [choiceId] : [])] },
    })),
  unstage: (sessionId, choiceId) =>
    set((s) => {
      const forSession = s.staged[sessionId];
      if (!forSession || !(choiceId in forSession)) return s;
      const next = { ...forSession };
      delete next[choiceId];
      return {
        staged: { ...s.staged, [sessionId]: next },
        held: { ...s.held, [sessionId]: without(s.held[sessionId], [choiceId]) },
      };
    }),
  handOver: (sessionId, choiceIds, over = true) =>
    set((s) => ({
      held: { ...s.held, [sessionId]: [...without(s.held[sessionId], choiceIds), ...(over ? [] : choiceIds)] },
    })),
  clear: (sessionId, delivery) =>
    set((s) => {
      if (!s.staged[sessionId] && !delivery?.clearBox) return s;
      const delivered = delivery?.choiceIds;
      const staged = { ...s.staged };
      const kept = Object.entries(s.staged[sessionId] ?? {}).filter(([id]) =>
        delivered ? !delivered.includes(id) : s.held[sessionId]?.includes(id),
      );
      if (kept.length > 0) staged[sessionId] = Object.fromEntries(kept);
      else delete staged[sessionId];
      // The tick also empties a mounted composer, which may hold newer words.
      const held = delivered ? { ...s.held, [sessionId]: without(s.held[sessionId], delivered) } : s.held;
      return { staged, held, delivered: delivery?.clearBox
        ? { ...s.delivered, [sessionId]: (s.delivered[sessionId] ?? 0) + 1 }
        : s.delivered };
    }),
}));

/** The staged picks for one session; a stable empty object when none. */
export function stagedFor(
  staged: Record<string, Record<string, string>>,
  sessionId: string,
): Record<string, string> {
  return staged[sessionId] ?? NO_PICKS;
}


/** Keep independent checks even when several deliveries need a retry. */
export function offerStageRetry(run: () => void, sessionId?: string) {
  const retries = new Map(useTrayStaging.getState().retries);
  if (sessionId) retries.set(run, sessionId);
  else if (!retries.delete(run)) return;
  useTrayStaging.setState({ retries });
}

export function useStageRetry(sessionId?: string) {
  const waiting = useTrayStaging((s) => !!sessionId && [...s.retries.values()].includes(sessionId));
  return waiting ? () => {
    for (const [run, id] of useTrayStaging.getState().retries) {
      if (id === sessionId) run();
    }
  } : undefined;
}

import { useCallback, useRef, useState } from "react";
import { useQuery } from "@tanstack/react-query";
import { invoke } from "@tauri-apps/api/core";
import { errorMessage, mapError, useTauriQuery } from "./useInvoke";
import type { AppError, NativeHealthView } from "../lib/bindings";
import { healthNotice, tick, type Outcome } from "../lib/nativeTasks";

/**
 * Where the planner stands, for every screen of it: nothing of the planner is
 * read while it is not ready (its commands would only say so), and what is to
 * be said about that is `notice`.
 */
export function usePlannerHealth() {
  const query = useTauriQuery<NativeHealthView>("native_health", {});
  const health = query.data ?? null;
  const notice: Outcome | null = health
    ? healthNotice(health)
    : query.isError
      ? { tone: "error", headline: "Where the planner stands could not be read", code: null, lines: [query.error.message] }
      : null;
  return { health, ready: health?.standing === "ready", notice };
}

/**
 * One thing asked of the planner at a time, and what it answered.
 *
 * `run(what, call, describe)` asks; while the answer is on its way `busy`
 * names what was asked, so the page can hold its other buttons back. The
 * answer is kept as an `Outcome` (`lib/nativeTasks.ts`) for the strip that
 * shows it, until the next one or `dismiss`.
 *
 * A command that could not be asked at all (the planner is starting or
 * closing, a bad request) is told as that, with the error's own words: it is
 * not a report, and nothing is known to have been done.
 *
 * Nothing is refetched here. What the planner shows is read again when the
 * backend says that something changed (`native:changed`), which it says after
 * the last thing each command writes.
 */
export function usePlannerAction() {
  const [busy, setBusy] = useState<string | null>(null);
  const [outcome, setOutcome] = useState<Outcome | null>(null);
  // Two clicks in one frame both see `busy` as null: the ref is what refuses the second.
  const asking = useRef(false);

  const run = useCallback(
    async <T,>(what: string, call: () => Promise<T>, describe: (answer: T) => Outcome): Promise<T | undefined> => {
      if (asking.current) return undefined;
      asking.current = true;
      setBusy(what);
      try {
        const answer = await call();
        setOutcome(describe(answer));
        return answer;
      } catch (e) {
        setOutcome({ tone: "error", headline: `${what}: it could not be asked`, code: null, lines: [errorMessage(e)] });
        return undefined;
      } finally {
        asking.current = false;
        setBusy(null);
      }
    },
    [],
  );
  const dismiss = useCallback(() => setOutcome(null), []);
  return { busy, outcome, run, dismiss, show: setOutcome };
}

/** A reading, with the tick at which it was ASKED FOR (`lib/nativeTasks.ts`'s
 *  `tick`): what orders it against an answer this window took meanwhile. */
export interface Stamped<T> {
  value: T;
  issued: number;
}

/**
 * `useTauriQuery`, with every reading stamped when it is asked for. Used where
 * a reading has to be told from one that was asked for before something else
 * happened (a task's page, against the opening of its terminal): how long a
 * reading took, or when it came back, says nothing about that.
 *
 * The key is `[command, args]` like `useTauriQuery`'s, so the same
 * invalidation reaches it; a command read through this hook is not also read
 * through the other (the two keep different shapes under one key).
 */
export function useStampedQuery<T>(command: string, args: Record<string, unknown>, options?: { enabled?: boolean }) {
  return useQuery<Stamped<T>, AppError>({
    queryKey: [command, args],
    queryFn: async () => {
      const issued = tick();
      try {
        return { value: await invoke<T>(command, args), issued };
      } catch (err) {
        throw mapError(err);
      }
    },
    ...options,
  });
}

import { act, renderHook } from "@testing-library/react";
import { describe, expect, it } from "vitest";
import { usePlannerAction } from "./usePlanner";
import type { Outcome } from "../lib/nativeTasks";

const told = (headline: string): Outcome => ({ tone: "success", headline, code: null, lines: [] });

/** An answer the test gives when it chooses to. */
function held<T>() {
  let give!: (value: T) => void;
  let refuse!: (error: unknown) => void;
  const promise = new Promise<T>((res, rej) => {
    give = res;
    refuse = rej;
  });
  return { promise, give, refuse };
}

describe("usePlannerAction", () => {
  it("names what is being asked while its answer is on its way, and keeps the answer", async () => {
    const { result } = renderHook(() => usePlannerAction());
    const stop = held<string>();
    let answer: Promise<string | undefined>;
    act(() => {
      answer = result.current.run("Stop", () => stop.promise, (said) => told(`Stop: ${said}`));
    });
    expect(result.current.busy).toBe("Stop");
    expect(result.current.outcome).toBeNull();
    await act(async () => {
      stop.give("done");
      expect(await answer).toBe("done");
    });
    expect(result.current.busy).toBeNull();
    expect(result.current.outcome).toEqual(told("Stop: done"));
    act(() => result.current.dismiss());
    expect(result.current.outcome).toBeNull();
  });

  // One thing at a time: what is asked while an answer is on its way is not
  // asked, and says so by answering with nothing.
  it("asks nothing while an answer is on its way", async () => {
    const { result } = renderHook(() => usePlannerAction());
    const first = held<string>();
    let calls = 0;
    let one!: Promise<string | undefined>;
    let two!: Promise<string | undefined>;
    act(() => {
      one = result.current.run("Stop", () => first.promise, (said) => told(said));
      two = result.current.run(
        "Remove",
        async () => {
          calls += 1;
          return "removed";
        },
        (said) => told(said),
      );
    });
    expect(await two).toBeUndefined();
    expect(calls).toBe(0);
    expect(result.current.busy).toBe("Stop");
    await act(async () => {
      first.give("stopped");
      await one;
    });
    expect(result.current.outcome).toEqual(told("stopped"));
    // It is over: the next thing is asked.
    await act(async () => {
      expect(await result.current.run("Remove", async () => "removed", (said) => told(said))).toBe("removed");
    });
    expect(result.current.outcome).toEqual(told("removed"));
  });

  // A command that could not be asked is no report: nothing is known to have been done.
  it("tells a command that could not be asked as that, with the error's own words", async () => {
    const { result } = renderHook(() => usePlannerAction());
    await act(async () => {
      const answer = await result.current.run(
        "Start",
        () => Promise.reject({ kind: "Internal", message: "the planner is closing" }),
        () => told("never"),
      );
      expect(answer).toBeUndefined();
    });
    expect(result.current.outcome).toEqual({
      tone: "error",
      headline: "Start: it could not be asked",
      code: null,
      lines: ["the planner is closing"],
    });
    expect(result.current.busy).toBeNull();
  });
});

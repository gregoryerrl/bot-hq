import { describe, it, expect, beforeEach } from "vitest";
import { registerHideGuard, resetHideGuards, runHideGuards } from "./hideGuards";

/** A guard the test lets through when it chooses to. */
function held() {
  let done!: () => void;
  let fail!: (why: unknown) => void;
  const promise = new Promise<void>((res, rej) => {
    done = res;
    fail = rej;
  });
  return { promise, done, fail };
}

/** Whether `run` has settled, a moment from now, and how. */
async function settled(run: Promise<void>): Promise<"done" | "failed" | "pending"> {
  let state: "done" | "failed" | "pending" = "pending";
  run.then(
    () => (state = "done"),
    () => (state = "failed"),
  );
  await new Promise((later) => setTimeout(later, 0));
  return state;
}

beforeEach(() => {
  resetHideGuards();
});

describe("hideGuards", () => {
  it("is done at once when nothing is registered", async () => {
    await expect(runHideGuards()).resolves.toBeUndefined();
  });

  it("runs every guard that is registered, and none that was taken away", async () => {
    const ran: string[] = [];
    registerHideGuard(() => void ran.push("a"));
    const away = registerHideGuard(() => void ran.push("b"));
    registerHideGuard(async () => void ran.push("c"));
    away();
    await runHideGuards();
    expect(ran).toEqual(["a", "c"]);
    // Each run asks every guard anew.
    await runHideGuards();
    expect(ran).toEqual(["a", "c", "a", "c"]);
  });

  it("is not done before every guard is", async () => {
    const slow = held();
    registerHideGuard(() => {});
    registerHideGuard(() => slow.promise);
    const run = runHideGuards();
    expect(await settled(run)).toBe("pending");
    slow.done();
    await run;
    expect(await settled(run)).toBe("done");
  });

  it("fails when a guard fails, whether it throws or rejects, and has still asked the others", async () => {
    const ran: string[] = [];
    registerHideGuard(() => {
      throw new Error("the microphone would not let go");
    });
    registerHideGuard(() => void ran.push("other"));
    await expect(runHideGuards()).rejects.toThrow("the microphone would not let go");
    expect(ran).toEqual(["other"]);

    resetHideGuards();
    registerHideGuard(() => Promise.reject(new Error("still listening")));
    await expect(runHideGuards()).rejects.toThrow("still listening");
  });
});

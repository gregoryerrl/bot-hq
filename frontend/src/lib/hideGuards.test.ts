import { describe, it, expect, beforeEach } from "vitest";
import { answerHiding, holdWindowFor, registerHideGuard, resetHideGuards, runHideGuards, windowStays } from "./hideGuards";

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

  // Finding a8ec526f. What was being asked for when its owner went is the page's to wait
  // for: no guard is left to speak for it.
  it("waits for work that keeps the window, though nothing is registered for it, and for more that turns up", async () => {
    const [first, second] = [held(), held()];
    void holdWindowFor(() => first.promise);
    const run = runHideGuards();
    expect(await settled(run)).toBe("pending");
    // More of it turns up while the first is waited for.
    void holdWindowFor(() => second.promise)?.catch(() => {});
    first.done();
    expect(await settled(run)).toBe("pending");
    // How it ends is its own business; that it is over is what is waited for.
    second.fail(new Error("no microphone"));
    await run;
    await expect(runHideGuards()).resolves.toBeUndefined();
  });

  // Finding 441f1592. From the app's asking to its word on the answer, nothing that needs the
  // window is let in: what the guards put away stays put away until the window has gone or stays.
  it("lets nothing new in while an asking is being answered, to the end of the app's answer", async () => {
    const [guard, answer] = [held(), held()];
    registerHideGuard(() => guard.promise);
    let answered = 0;
    expect(windowStays()).toBe(true);
    const answering = answerHiding(() => {
      answered += 1;
      return answer.promise;
    });
    expect(windowStays()).toBe(false);
    guard.done();
    await settled(answering);
    // The guards are done and the app is being told: still nothing new.
    expect([answered, windowStays()]).toEqual([1, false]);
    answer.done();
    await answering;
    expect(windowStays()).toBe(true);
  });

  // The same finding, for a start that was let in before the asking and comes to what needs
  // the window only now: it is not started, whatever its owner knows of the asking. This is
  // where the rule is kept, so it holds for every continuation of every start.
  it("starts no work that needs the window while an asking is being answered, and starts it again afterwards", async () => {
    const answer = held();
    let started = 0;
    const microphone = () => {
      started += 1;
      return Promise.resolve("a microphone");
    };
    const answering = answerHiding(() => answer.promise);
    expect(holdWindowFor(microphone)).toBeNull();
    await settled(answering);
    // The guards are done and the app is being told: still not.
    expect(holdWindowFor(microphone)).toBeNull();
    expect(started).toBe(0);
    answer.done();
    await answering;
    await expect(holdWindowFor(microphone)).resolves.toBe("a microphone");
    expect(started).toBe(1);
  });

  it("does not answer when a guard fails, and lets things in again", async () => {
    registerHideGuard(() => Promise.reject(new Error("still listening")));
    let answered = 0;
    await expect(answerHiding(async () => void (answered += 1))).rejects.toThrow("still listening");
    expect([answered, windowStays()]).toEqual([0, true]);
  });
});

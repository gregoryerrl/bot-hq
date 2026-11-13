import { beforeEach, describe, expect, it, vi } from "vitest";
import { invoke } from "@tauri-apps/api/core";
import { useDriverSend } from "./driverSend";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn() }));
const mockInvoke = vi.mocked(invoke);

const taken = { turn: 1, conversation: "c-A", delivery: "waiting", already: false };
const sent = () => mockInvoke.mock.calls.map(([, args]) => args as { project: string; request: string; conversation: string | null; text: string });
const of = (project: string) => useDriverSend.getState().byProject[project];
const send = (project: string, text: string, conversation: string | null) => useDriverSend.getState().send(project, text, conversation);

beforeEach(() => {
  mockInvoke.mockReset();
  useDriverSend.setState({ byProject: {} });
});

describe("driverSend — a message for a project's Driver, from the click until what became of it is known", () => {
  it("fixes the message's id, text and target before it asks, and says when it was taken", async () => {
    let release: (value: unknown) => void = () => {};
    mockInvoke.mockImplementation(() => new Promise((resolve) => (release = resolve)));
    const sending = send("pilot", "Hello.", "c-A");
    // On its way: the whole attempt is on record before any answer.
    const flying = of("pilot");
    expect(flying).toMatchObject({ phase: "in_flight", attempt: { project: "pilot", text: "Hello.", conversation: "c-A" } });
    expect(sent()).toEqual([{ project: "pilot", request: flying.attempt.request, conversation: "c-A", text: "Hello." }]);
    expect(flying.attempt.request).toMatch(/^[A-Za-z0-9_-]{8,64}$/);
    // A second click while it is on its way asks nothing.
    await send("pilot", "Hello.", "c-A");
    expect(sent()).toHaveLength(1);
    release(taken);
    await sending;
    expect(of("pilot")).toMatchObject({ phase: "taken", already: false, attempt: flying.attempt });
  });

  it("forgets a refused message's id: the same text again is a new message, for what is there then", async () => {
    mockInvoke.mockRejectedValueOnce({ kind: "Conflict", message: "that conversation has ended: the message was not saved or sent." });
    await send("pilot", "Hello.", "c-A");
    expect(of("pilot")).toMatchObject({ phase: "refused", why: "that conversation has ended: the message was not saved or sent.", attempt: { text: "Hello.", conversation: "c-A" } });
    mockInvoke.mockResolvedValueOnce(taken);
    await send("pilot", "Hello.", null);
    const [first, second] = sent();
    expect(second.request).not.toBe(first.request);
    expect(second).toMatchObject({ conversation: null, text: "Hello." });
  });

  it("keeps an unconfirmed message whole: the same text again asks about the same message, for the conversation it was written for", async () => {
    mockInvoke.mockRejectedValueOnce({ kind: "Internal", message: "the answer was lost" });
    await send("pilot", "Hello.", "c-A");
    expect(of("pilot")).toMatchObject({ phase: "unconfirmed", why: "the answer was lost", attempt: { conversation: "c-A" } });
    // Another conversation is there by now. The message is still the one it was.
    mockInvoke.mockRejectedValueOnce(new Error("IPC closed"));
    await send("pilot", "Hello.", "c-B");
    mockInvoke.mockResolvedValueOnce({ ...taken, already: true });
    await send("pilot", "Hello.", null);
    const calls = sent();
    expect(calls.map((call) => call.request)).toEqual([calls[0].request, calls[0].request, calls[0].request]);
    expect(calls.map((call) => call.conversation)).toEqual(["c-A", "c-A", "c-A"]);
    expect(of("pilot")).toMatchObject({ phase: "taken", already: true });
  });

  it("makes another text another message, also after an unconfirmed one", async () => {
    mockInvoke.mockRejectedValueOnce({ kind: "Internal", message: "the answer was lost" });
    await send("pilot", "Hello.", "c-A");
    mockInvoke.mockResolvedValueOnce(taken);
    await send("pilot", "Hello, again.", "c-B");
    const [first, second] = sent();
    expect(second.request).not.toBe(first.request);
    expect(second).toMatchObject({ conversation: "c-B", text: "Hello, again." });
  });

  it("keeps each project's message to itself", async () => {
    mockInvoke.mockRejectedValueOnce({ kind: "Internal", message: "the answer was lost" });
    await send("pilot", "Hello.", "c-A");
    mockInvoke.mockResolvedValueOnce(taken);
    await send("other", "Hello.", "c-X");
    const [first, second] = sent();
    expect(second.request).not.toBe(first.request);
    expect(second).toMatchObject({ project: "other", conversation: "c-X" });
    expect(of("pilot").phase).toBe("unconfirmed");
    expect(of("other").phase).toBe("taken");
  });

  it("forgets what was shown, and never an attempt that is not settled", async () => {
    const { settle } = useDriverSend.getState();
    mockInvoke.mockResolvedValueOnce(taken);
    await send("pilot", "Hello.", "c-A");
    settle("pilot");
    expect(of("pilot")).toBeUndefined();

    mockInvoke.mockRejectedValueOnce({ kind: "Conflict", message: "refused" });
    await send("pilot", "Hello.", "c-A");
    settle("pilot");
    expect(of("pilot")).toBeUndefined();

    mockInvoke.mockRejectedValueOnce({ kind: "Internal", message: "lost" });
    await send("pilot", "Hello.", "c-A");
    settle("pilot");
    expect(of("pilot")).toMatchObject({ phase: "unconfirmed" });

    mockInvoke.mockImplementation(() => new Promise(() => {}));
    void send("pilot", "Hello.", "c-A");
    settle("pilot");
    expect(of("pilot")).toMatchObject({ phase: "in_flight" });
  });
});

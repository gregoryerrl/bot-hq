import { render, waitFor } from "@testing-library/react";
import { describe, it, expect, vi, beforeEach } from "vitest";
import { EARLY_OUTPUT_MAX, TerminalPane, type TerminalOpening } from "./TerminalPane";

// xterm needs a real canvas: mock the module and observe the calls (the same
// stand-ins as `SessionTerminalTab.test.tsx`, which covers the pane through
// its session wrapper: replay muting, keys typed during the replay).
const termInstance = {
  loadAddon: vi.fn(),
  open: vi.fn(),
  write: vi.fn((_d: unknown, cb?: () => void) => cb?.()),
  writeln: vi.fn(),
  onData: vi.fn((_cb: (data: string) => void) => ({ dispose: vi.fn() })),
  onKey: vi.fn((_cb: (e: { key: string }) => void) => ({ dispose: vi.fn() })),
  dispose: vi.fn(),
  cols: 80,
  rows: 24,
};
vi.mock("@xterm/xterm", () => ({
  Terminal: vi.fn().mockImplementation(function () {
    return termInstance;
  }),
}));
vi.mock("@xterm/addon-fit", () => ({
  FitAddon: vi.fn().mockImplementation(function () {
    return { fit: vi.fn() };
  }),
}));
vi.mock("@xterm/addon-webgl", () => ({
  WebglAddon: vi.fn().mockImplementation(function () {
    return { onContextLoss: vi.fn(), dispose: vi.fn() };
  }),
}));

const invokeMock = vi.fn((_cmd: string, _args?: unknown) => Promise.resolve(null));
vi.mock("@tauri-apps/api/core", () => ({
  invoke: (cmd: string, args?: unknown) => invokeMock(cmd, args),
}));

const listeners: Record<string, (e: { payload: unknown }) => void> = {};
vi.mock("@tauri-apps/api/event", () => ({
  listen: vi.fn((name: string, cb: (e: { payload: unknown }) => void) => {
    listeners[name] = cb;
    return Promise.resolve(() => {});
  }),
}));

class ResizeObserverStub {
  observe() {}
  unobserve() {}
  disconnect() {}
}

beforeEach(() => {
  vi.stubGlobal("ResizeObserver", ResizeObserverStub);
  invokeMock.mockClear();
  termInstance.write.mockClear();
  termInstance.writeln.mockClear();
  termInstance.onData.mockClear();
  termInstance.onKey.mockClear();
});

const decode = (bytes: Uint8Array) => new TextDecoder().decode(bytes);
const written = () => termInstance.write.mock.calls.map(([d]) => decode(d as Uint8Array));
const output = (key: string, text: string) =>
  listeners["terminal:output"]({ payload: { session_id: key, data: btoa(text), seq: 1 } });
const commands = (name: string) => invokeMock.mock.calls.filter(([cmd]) => cmd === name).map(([, args]) => args);

/** An opening the test answers when it chooses to. */
function heldOpening() {
  let answer!: (o: TerminalOpening) => void;
  let refuse!: (e: unknown) => void;
  const promise = new Promise<TerminalOpening>((res, rej) => {
    answer = res;
    refuse = rej;
  });
  return { open: vi.fn(() => promise), answer, refuse };
}

describe("TerminalPane", () => {
  it("replays the opening's snapshot, then writes the output of its key and of no other", async () => {
    const open = vi.fn(async () => ({ key: "native:run:7", snapshot_b64: btoa("history") }));
    render(<TerminalPane open={open} active label="Task terminal" />);
    await waitFor(() => expect(written()).toEqual(["history"]));
    expect(open).toHaveBeenCalledTimes(1);

    output("native:run:8", "another task's");
    output("s-0a1b2c3d", "a session's shell");
    output("native:run:7", "live");
    await waitFor(() => expect(written()).toEqual(["history", "live"]));
  });

  // The key is the opening's to say, so output can arrive before it is known.
  // It is kept, and only this terminal's is written, after the snapshot.
  it("keeps output that arrives before the opening has answered", async () => {
    const held = heldOpening();
    render(<TerminalPane open={held.open} active label="Task terminal" />);
    await waitFor(() => expect(listeners["terminal:output"]).toBeDefined());
    output("native:run:7", "early");
    output("native:run:8", "another task's");
    expect(written()).toEqual([]);

    held.answer({ key: "native:run:7", snapshot_b64: btoa("history") });
    await waitFor(() => expect(written()).toEqual(["history", "early"]));
  });

  // Until the key is known the output of every terminal is kept, so what is
  // kept is bounded: the oldest is let go.
  it("lets go of the oldest output when too much arrives before the opening has answered", async () => {
    const held = heldOpening();
    render(<TerminalPane open={held.open} active label="Task terminal" />);
    await waitFor(() => expect(listeners["terminal:output"]).toBeDefined());
    output("native:run:7", "first");
    for (let i = 0; i < EARLY_OUTPUT_MAX; i++) output("native:run:8", "x");
    output("native:run:7", "last");

    held.answer({ key: "native:run:7", snapshot_b64: btoa("history") });
    await waitFor(() => expect(written()).toEqual(["history", "last"]));
  });

  it("types and reports its size under the opening's key, and nothing before it is known", async () => {
    const held = heldOpening();
    render(<TerminalPane open={held.open} active label="Task terminal" />);
    await waitFor(() => expect(termInstance.onData).toHaveBeenCalled());
    const onData = termInstance.onData.mock.calls[0][0] as (d: string) => void;
    onData("too early");
    expect(commands("terminal_input")).toEqual([]);
    expect(commands("terminal_resize")).toEqual([]);

    held.answer({ key: "native:run:7", snapshot_b64: btoa("") });
    await waitFor(() =>
      expect(commands("terminal_resize")).toEqual([{ sessionId: "native:run:7", cols: 80, rows: 24 }]),
    );
    onData("y\r");
    expect(commands("terminal_input")).toEqual([{ sessionId: "native:run:7", data: "y\r" }]);
  });

  it("is under a key that is known beforehand from the start", async () => {
    const held = heldOpening();
    render(<TerminalPane open={held.open} knownKey="s1" active label="Session terminal" />);
    await waitFor(() => expect(termInstance.onData).toHaveBeenCalled());
    const onData = termInstance.onData.mock.calls[0][0] as (d: string) => void;
    onData("ls\r");
    expect(commands("terminal_input")).toEqual([{ sessionId: "s1", data: "ls\r" }]);
  });

  it("says so in the terminal when the opening fails", async () => {
    const held = heldOpening();
    render(<TerminalPane open={held.open} active label="Task terminal" />);
    held.refuse({ kind: "Internal", message: "the task has no run" });
    await waitFor(() =>
      expect(termInstance.writeln).toHaveBeenCalledWith("[failed to open terminal: the task has no run]"),
    );
    // Output of any key is still not this terminal's.
    output("native:run:7", "stray");
    expect(written()).toEqual([]);
  });
});

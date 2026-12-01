import { render, waitFor } from "@testing-library/react";
import { describe, it, expect, vi, beforeEach } from "vitest";
import { EARLY_OUTPUT_MAX, RESYNCS_IN_A_ROW_MAX, TerminalPane, type TerminalOpening } from "./TerminalPane";

// xterm needs a real canvas: mock the module and observe the calls. (Replay
// muting and keys typed during the replay were covered through the session's
// own terminal wrapper until that subtab was removed, 2026-12; they are
// covered here, on the pane itself.)
const termInstance = {
  loadAddon: vi.fn(),
  open: vi.fn(),
  write: vi.fn((_d: unknown, cb?: () => void) => cb?.()),
  writeln: vi.fn(),
  reset: vi.fn(),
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

/** What `terminal_snapshot` answers with: set by a test that expects the pane to read anew. */
let snapshots: Array<{ snapshot_b64: string; end: number; terminal: number; cols: number; rows: number } | Error> = [];
const invokeMock = vi.fn((cmd: string, _args?: unknown): Promise<unknown> => {
  if (cmd === "terminal_snapshot") {
    const next = snapshots.shift();
    if (next === undefined) return Promise.reject({ kind: "NotFound", message: "no terminal for native:run:7" });
    return next instanceof Error ? Promise.reject({ kind: "Internal", message: next.message }) : Promise.resolve(next);
  }
  return Promise.resolve(null);
});
vi.mock("@tauri-apps/api/core", () => ({
  invoke: (cmd: string, args?: unknown) => invokeMock(cmd, args),
}));

const listeners: Record<string, (e: { payload: unknown }) => void> = {};
/** What the pane calls to stop listening for output. */
const unlistened = vi.fn();
/** How the subscription to the terminal's output answers: at once, unless a test holds it. */
let listening: () => Promise<() => void> = () => Promise.resolve(unlistened);
vi.mock("@tauri-apps/api/event", () => ({
  listen: vi.fn((name: string, cb: (e: { payload: unknown }) => void) => {
    listeners[name] = cb;
    return listening();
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
  snapshots = [];
  listening = () => Promise.resolve(unlistened);
  unlistened.mockClear();
  delete listeners["terminal:output"];
  termInstance.write.mockReset();
  termInstance.write.mockImplementation((_d: unknown, cb?: () => void) => cb?.());
  termInstance.writeln.mockClear();
  termInstance.reset.mockClear();
  termInstance.onData.mockClear();
  termInstance.onKey.mockClear();
});

const KEY = "native:run:7";
const decode = (bytes: Uint8Array) => new TextDecoder().decode(bytes);
const written = () => termInstance.write.mock.calls.map(([d]) => decode(d as Uint8Array));
/** A piece of output of terminal `terminal` under `key`, beginning at `start` of its output. */
const output = (start: number, text: string, { key = KEY, terminal = 4 } = {}) =>
  listeners["terminal:output"]({ payload: { session_id: key, data: btoa(text), seq: 0, start, terminal } });
const commands = (name: string) => invokeMock.mock.calls.filter(([cmd]) => cmd === name).map(([, args]) => args);
/** An opening of terminal 4 that shows `shown`, the first bytes of its output. */
const opening = (shown: string): TerminalOpening => ({ key: KEY, snapshot_b64: btoa(shown), end: shown.length, terminal: 4 });
const snapshot = (shown: string, terminal = 4) => ({ snapshot_b64: btoa(shown), end: shown.length, terminal, cols: 80, rows: 24 });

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
    const open = vi.fn(async () => opening("history"));
    render(<TerminalPane open={open} active label="Task terminal" />);
    await waitFor(() => expect(written()).toEqual(["history"]));
    expect(open).toHaveBeenCalledTimes(1);

    output(7, "another task's", { key: "native:run:8" });
    output(7, "a session's shell", { key: "s-0a1b2c3d" });
    output(7, "live");
    expect(written()).toEqual(["history", "live"]);
  });

  // Finding 79133474. The terminal is opened only once its output is listened
  // to: what it prints after its snapshot was taken would otherwise have
  // nowhere to arrive.
  it("does not open the terminal before its output is listened to", async () => {
    let listens!: (un: () => void) => void;
    listening = () => new Promise((res) => (listens = res));
    const open = vi.fn(async () => opening("history"));
    render(<TerminalPane open={open} active label="Task terminal" />);
    await waitFor(() => expect(listeners["terminal:output"]).toBeDefined());
    await Promise.resolve();
    expect(open).not.toHaveBeenCalled();

    listens(unlistened);
    await waitFor(() => expect(written()).toEqual(["history"]));
    expect(open).toHaveBeenCalledTimes(1);
  });

  it("stops listening when the pane is gone", async () => {
    const view = render(<TerminalPane open={async () => opening("history")} active label="Task terminal" />);
    await waitFor(() => expect(written()).toEqual(["history"]));
    expect(unlistened).not.toHaveBeenCalled();
    view.unmount();
    expect(unlistened).toHaveBeenCalledTimes(1);
  });

  it("says so, and opens nothing, when its output cannot be listened to", async () => {
    listening = () => Promise.reject(new Error("the event system is gone"));
    const open = vi.fn(async () => opening("history"));
    render(<TerminalPane open={open} active label="Task terminal" />);
    await waitFor(() =>
      expect(termInstance.writeln).toHaveBeenCalledWith("[failed to open terminal: the event system is gone]"),
    );
    expect(open).not.toHaveBeenCalled();
  });

  // Output is kept for a later showing before it is sent on, so what arrives
  // while the opening is on its way can be in the snapshot already.
  it("does not write again what the snapshot already holds", async () => {
    const held = heldOpening();
    render(<TerminalPane open={held.open} active label="Task terminal" />);
    await waitFor(() => expect(held.open).toHaveBeenCalled());
    output(0, "hist");
    output(4, "ory");
    held.answer(opening("history"));
    await waitFor(() => expect(written()).toEqual(["history"]));
    // Nor when it comes late, after the replay.
    output(4, "ory");
    expect(written()).toEqual(["history"]);
  });

  // Until the opening has said the terminal's key, output of every terminal is
  // kept. Another terminal's piece can stand exactly where this one's next
  // piece would: it is told apart by its key, never by its place.
  it("writes nothing that was kept of another terminal before the opening answered", async () => {
    const held = heldOpening();
    render(<TerminalPane open={held.open} active label="Task terminal" />);
    await waitFor(() => expect(held.open).toHaveBeenCalled());
    output(7, "another task's", { key: "native:run:8" });
    output(7, "its own");
    held.answer(opening("history"));
    await waitFor(() => expect(written()).toEqual(["history", "its own"]));
  });

  // A piece that was waiting to be sent when the snapshot was taken can begin
  // before the snapshot's end and reach past it.
  it("writes a piece that spans the snapshot's end from that end on", async () => {
    const held = heldOpening();
    render(<TerminalPane open={held.open} active label="Task terminal" />);
    await waitFor(() => expect(held.open).toHaveBeenCalled());
    output(4, "oryNEW");
    held.answer(opening("history"));
    await waitFor(() => expect(written()).toEqual(["history", "NEW"]));
    output(10, "er");
    expect(written()).toEqual(["history", "NEW", "er"]);
  });

  // xterm answers the terminal queries it is given, and an answer is typed
  // into the program. A query that the snapshot holds was replayed with the
  // answers muted; given to xterm a second time it would be answered.
  it("gives xterm no query a second time, so nothing is typed for it", async () => {
    // xterm, standing in: whatever it is written outside a replay, it answers a query in it.
    const answer = () => {
      const onData = termInstance.onData.mock.calls[0][0] as (d: string) => void;
      onData("\x1b[?1;2c");
    };
    let replay = true;
    termInstance.write.mockImplementation((d: unknown, cb?: () => void) => {
      if (decode(d as Uint8Array).includes("\x1b[c")) answer();
      if (replay) {
        replay = false;
        cb?.();
      }
    });
    const held = heldOpening();
    render(<TerminalPane open={held.open} active label="Task terminal" />);
    await waitFor(() => expect(held.open).toHaveBeenCalled());
    const history = "$ gh pr view\x1b[c\r\n";
    output(0, history); // all of it is in the snapshot
    output(history.length - 5, "\x1b[c\r\n$ "); // the query is in the snapshot, the prompt after it is new
    held.answer(opening(history));
    await waitFor(() => expect(written()).toEqual([history, "$ "]));
    expect(commands("terminal_input")).toEqual([]);

    // A query in output that is new is the program's to have answered.
    output(history.length + 2, "\x1b[c");
    expect(commands("terminal_input")).toEqual([{ sessionId: KEY, data: "\x1b[?1;2c" }]);
  });

  // What lies between was never received. The terminal is read anew and shown
  // from that: nothing is written past a hole.
  it("reads the terminal anew when a piece of its output is missing", async () => {
    render(<TerminalPane open={async () => opening("history")} active label="Task terminal" />);
    await waitFor(() => expect(written()).toEqual(["history"]));
    snapshots = [snapshot("history and what was missed, late")];
    output(29, "late"); // 7..29 never came
    await waitFor(() => expect(commands("terminal_snapshot")).toEqual([{ sessionId: KEY }]));
    await waitFor(() => expect(written()).toEqual(["history", "history and what was missed, late"]));
    expect(termInstance.reset).toHaveBeenCalledTimes(1);
    // It goes on from there, and the piece that showed the hole is not written twice.
    output(33, "r");
    expect(written()).toEqual(["history", "history and what was missed, late", "r"]);
  });

  it("keeps what arrives while it reads the terminal anew, and writes only what is new of it", async () => {
    render(<TerminalPane open={async () => opening("history")} active label="Task terminal" />);
    await waitFor(() => expect(written()).toEqual(["history"]));
    let answer!: (s: ReturnType<typeof snapshot>) => void;
    invokeMock.mockImplementationOnce(() => new Promise((res) => (answer = res)));
    output(9, "cd"); // 7..9 never came
    await waitFor(() => expect(commands("terminal_snapshot")).toHaveLength(1));
    output(11, "ef");
    output(13, "gh");
    expect(written()).toEqual(["history"]);
    answer(snapshot("historyabcdef"));
    await waitFor(() => expect(written()).toEqual(["history", "historyabcdef", "gh"]));
    // One reading closed the hole: what arrived meanwhile asked for no reading of its own,
    // and the pane follows the terminal on.
    expect(commands("terminal_snapshot")).toHaveLength(1);
    expect(termInstance.writeln).not.toHaveBeenCalled();
    output(15, "ij");
    expect(written().at(-1)).toBe("ij");
    expect(unlistened).not.toHaveBeenCalled();
  });

  // Until the key is known the output of every terminal is kept, so what is
  // kept is bounded: the oldest is let go, and the hole that leaves is seen.
  it("lets go of the oldest output when too much arrives before the opening has answered", async () => {
    const held = heldOpening();
    render(<TerminalPane open={held.open} active label="Task terminal" />);
    await waitFor(() => expect(held.open).toHaveBeenCalled());
    output(7, "first");
    for (let i = 0; i < EARLY_OUTPUT_MAX; i++) output(0, "x", { key: "native:run:8" });
    output(12, "last");

    snapshots = [snapshot("historyfirstlast")];
    held.answer(opening("history"));
    // "first" was let go, so "last" shows a hole: the terminal is read anew, never written past it.
    await waitFor(() => expect(written()).toEqual(["history", "historyfirstlast"]));
    expect(commands("terminal_snapshot")).toEqual([{ sessionId: KEY }]);
  });

  it("passes over the last words of a terminal that was replaced, and goes on with the one that took its place", async () => {
    render(<TerminalPane open={async () => opening("history")} active label="Session terminal" />);
    await waitFor(() => expect(written()).toEqual(["history"]));
    output(7, "\r\n[process exited]\r\n");
    // The shell is started again under the same key: its output is counted from 0 again.
    output(0, "$ ", { terminal: 5 });
    // A piece of the old one that was still on its way.
    output(28, "stale", { terminal: 4 });
    output(2, "ls", { terminal: 5 });
    expect(written()).toEqual(["history", "\r\n[process exited]\r\n", "$ ", "ls"]);
    expect(commands("terminal_snapshot")).toEqual([]);
    expect(termInstance.reset).not.toHaveBeenCalled();
  });

  it("reads the terminal anew when a later terminal's beginning was missed", async () => {
    render(<TerminalPane open={async () => opening("history")} active label="Task terminal" />);
    await waitFor(() => expect(written()).toEqual(["history"]));
    snapshots = [snapshot("claude> hello", 5)];
    output(8, "hello", { terminal: 5 });
    await waitFor(() => expect(written()).toEqual(["history", "claude> hello"]));
    output(13, "!", { terminal: 5 });
    expect(written()).toEqual(["history", "claude> hello", "!"]);
  });

  it("says so, and follows the terminal no further, when it cannot be read anew", async () => {
    render(<TerminalPane open={async () => opening("history")} active label="Task terminal" />);
    await waitFor(() => expect(written()).toEqual(["history"]));
    output(9, "late"); // no snapshot is there to answer with: the terminal is gone
    await waitFor(() =>
      expect(termInstance.writeln).toHaveBeenCalledWith(
        "[bot-hq: this terminal can no longer be read (no terminal for native:run:7). What is shown above may be missing a piece.]",
      ),
    );
    // It no longer listens for the terminal's output, and what still arrives is not written.
    expect(unlistened).toHaveBeenCalledTimes(1);
    // Nor does it take input any more: a pane that cannot be read is not typed into blind.
    (termInstance.onData.mock.calls[0][0] as (d: string) => void)("typed blind");
    expect(commands("terminal_input")).toEqual([]);
    output(13, "more");
    expect(written()).toEqual(["history"]);
    expect(commands("terminal_snapshot")).toHaveLength(1);
  });

  // A reading that does not close the hole is not asked for without end.
  it("gives up, and says so, when reading anew does not close the hole", async () => {
    render(<TerminalPane open={async () => opening("history")} active label="Task terminal" />);
    await waitFor(() => expect(written()).toEqual(["history"]));
    snapshots = Array.from({ length: RESYNCS_IN_A_ROW_MAX + 2 }, () => snapshot("history"));
    output(9, "late");
    await waitFor(() =>
      expect(termInstance.writeln).toHaveBeenCalledWith(
        "[bot-hq: this terminal's output could not be followed. Open it again to see it as it is.]",
      ),
    );
    expect(commands("terminal_snapshot")).toHaveLength(RESYNCS_IN_A_ROW_MAX);
    expect(unlistened).toHaveBeenCalledTimes(1);
  });

  // Only readings in a row that close nothing count: a hole that was closed is over.
  it("does not count a hole that reading anew has closed against a later one", async () => {
    render(<TerminalPane open={async () => opening("")} active label="Task terminal" />);
    await waitFor(() => expect(commands("terminal_resize")).toHaveLength(1));
    let shown = "";
    for (let hole = 1; hole <= RESYNCS_IN_A_ROW_MAX + 2; hole++) {
      // Two bytes go missing, then one arrives.
      const missed = shown + "..";
      shown = missed + "x";
      snapshots = [snapshot(shown)];
      output(missed.length, "x");
      await waitFor(() => expect(commands("terminal_snapshot")).toHaveLength(hole));
      await waitFor(() => expect(written().at(-1)).toBe(shown));
    }
    expect(termInstance.writeln).not.toHaveBeenCalled();
  });

  it("types and reports its size under the opening's key, and nothing before it is known", async () => {
    const held = heldOpening();
    render(<TerminalPane open={held.open} active label="Task terminal" />);
    await waitFor(() => expect(held.open).toHaveBeenCalled());
    const onData = termInstance.onData.mock.calls[0][0] as (d: string) => void;
    onData("too early");
    expect(commands("terminal_input")).toEqual([]);
    expect(commands("terminal_resize")).toEqual([]);

    held.answer(opening(""));
    await waitFor(() => expect(commands("terminal_resize")).toEqual([{ sessionId: KEY, cols: 80, rows: 24 }]));
    onData("y\r");
    expect(commands("terminal_input")).toEqual([{ sessionId: KEY, data: "y\r" }]);
  });

  // xterm answers the terminal queries it parses through onData. The
  // snapshot's queries were answered when they ran; answering them again on
  // replay typed `ESC[?1;2c` onto the shell's line on every remount.
  it("does not send what xterm answers while replaying the snapshot", async () => {
    termInstance.write.mockImplementationOnce((_d: unknown, cb?: () => void) => {
      const onData = termInstance.onData.mock.calls[0][0] as (d: string) => void;
      onData("\x1b[?1;2c"); // xterm's answer to an `ESC[c` in the history
      cb?.();
    });
    render(<TerminalPane open={async () => opening("history")} active label="Task terminal" />);
    await waitFor(() => expect(termInstance.write).toHaveBeenCalled());
    await waitFor(() => expect(commands("terminal_resize")).toHaveLength(1));
    const onData = termInstance.onData.mock.calls[0][0] as (d: string) => void;
    onData("\x1b[?1;2c"); // a live query, after the replay, is answered
    expect(commands("terminal_input")).toEqual([{ sessionId: KEY, data: "\x1b[?1;2c" }]);
  });

  // A key typed during the replay still reaches the program (through onKey,
  // which xterm fires only for the keyboard), while the answers stay muted.
  it("sends keys typed during the replay, not xterm's answers", async () => {
    termInstance.write.mockImplementationOnce((_d: unknown, cb?: () => void) => {
      const onData = termInstance.onData.mock.calls[0][0] as (d: string) => void;
      const onKey = termInstance.onKey.mock.calls[0][0] as (e: { key: string }) => void;
      onKey({ key: "l" });
      onData("l"); // xterm's onData for the same key — muted, not doubled
      onData("\x1b[?1;2c");
      cb?.();
    });
    render(<TerminalPane open={async () => opening("history")} active label="Task terminal" />);
    await waitFor(() => expect(commands("terminal_input")).toEqual([{ sessionId: KEY, data: "l" }]));
    const onKey = termInstance.onKey.mock.calls[0][0] as (e: { key: string }) => void;
    onKey({ key: "x" }); // after the replay onData carries keys; onKey sends nothing
    expect(commands("terminal_input")).toEqual([{ sessionId: KEY, data: "l" }]);
  });

  it("is under a key that is known beforehand from the start", async () => {
    const held = heldOpening();
    render(<TerminalPane open={held.open} knownKey="s1" active label="Setup terminal" />);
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
    // Nothing is there to follow: it stops listening, and what still arrives is not written.
    expect(unlistened).toHaveBeenCalledTimes(1);
    output(0, "stray");
    expect(written()).toEqual([]);
  });

  // The replay ends in a callback xterm makes later. One that comes after the
  // pane is gone must change nothing: the next pane has its own.
  it("does nothing when a replay ends after the pane is gone", async () => {
    let ended!: () => void;
    termInstance.write.mockImplementationOnce((_d: unknown, cb?: () => void) => {
      ended = cb as () => void;
    });
    const view = render(<TerminalPane open={async () => opening("history")} active label="Task terminal" />);
    await waitFor(() => expect(written()).toEqual(["history"]));
    output(7, "kept until the replay has ended");
    view.unmount();
    ended();
    expect(written()).toEqual(["history"]);
    expect(commands("terminal_input")).toEqual([]);
  });
});

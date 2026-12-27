import { Profiler, useState } from "react";
import { useTrayStaging } from "../stores/trayStaging";
import { act, render, screen, fireEvent, waitFor } from "@testing-library/react";
import { describe, it, expect, beforeEach, vi } from "vitest";

// The composer registers a drag-drop listener through the Tauri webview API on
// mount; outside a webview the dynamic import must resolve to a harmless stub
// or every render in this file would reject in the background.
vi.mock("@tauri-apps/api/webview", () => ({
  getCurrentWebview: () => ({
    onDragDropEvent: async () => () => {},
  }),
}));
import { CHAT_PAGE, useChatStore } from "../stores/chat";
import { ChatInput } from "./ChatInput";
import * as activityModule from "../stores/activity";

/** The backend's word that these participants' turns began minutes ago. */
function turnBegan(sessionId: string, minutesAgo: Record<string, number>) {
  const started = Object.fromEntries(
    Object.entries(minutesAgo).map(([key, minutes]) => [key, Date.now() - minutes * 60_000]),
  );
  activityModule.useActivityStore.getState().setActivity(sessionId, "busy", {}, null, started);
}
beforeEach(() => activityModule.useActivityStore.setState({ startedBySession: {} }));

const DRAFT_KEY = "bothq:draft:s-test1234";

describe("ChatInput draft persistence", () => {
  beforeEach(() => {
    localStorage.clear();
  });

  it("seeds the textarea from localStorage when draftKey is set", () => {
    localStorage.setItem(DRAFT_KEY, "half-typed thought");
    render(<ChatInput draftKey={DRAFT_KEY} onSend={() => {}} />);
    expect(screen.getByRole("textbox")).toHaveValue("half-typed thought");
  });

  it("writes the draft through to localStorage on change", () => {
    render(<ChatInput draftKey={DRAFT_KEY} onSend={() => {}} />);
    fireEvent.change(screen.getByRole("textbox"), {
      target: { value: "work in progress" },
    });
    expect(localStorage.getItem(DRAFT_KEY)).toBe("work in progress");
  });

  it("removes the key when the box is emptied", () => {
    localStorage.setItem(DRAFT_KEY, "soon gone");
    render(<ChatInput draftKey={DRAFT_KEY} onSend={() => {}} />);
    fireEvent.change(screen.getByRole("textbox"), { target: { value: "" } });
    expect(localStorage.getItem(DRAFT_KEY)).toBeNull();
  });

  it("clears the draft on successful send", async () => {
    const onSend = vi.fn().mockResolvedValue(undefined);
    render(<ChatInput draftKey={DRAFT_KEY} onSend={onSend} />);
    fireEvent.change(screen.getByRole("textbox"), {
      target: { value: "ship it" },
    });
    fireEvent.submit(screen.getByRole("textbox").closest("form")!);
    await waitFor(() => expect(onSend).toHaveBeenCalledWith("ship it"));
    await waitFor(() => {
      expect(screen.getByRole("textbox")).toHaveValue("");
      expect(localStorage.getItem(DRAFT_KEY)).toBeNull();
    });
  });

  it("keeps the draft when send fails", async () => {
    const onSend = vi.fn().mockRejectedValue(new Error("bridge down"));
    render(<ChatInput draftKey={DRAFT_KEY} onSend={onSend} />);
    fireEvent.change(screen.getByRole("textbox"), {
      target: { value: "do not lose me" },
    });
    fireEvent.submit(screen.getByRole("textbox").closest("form")!);
    await waitFor(() => expect(screen.getByRole("alert")).toBeInTheDocument());
    expect(screen.getByRole("textbox")).toHaveValue("do not lose me");
    expect(localStorage.getItem(DRAFT_KEY)).toBe("do not lose me");
  });

  it("stays draft-free without a draftKey", () => {
    render(<ChatInput onSend={() => {}} />);
    fireEvent.change(screen.getByRole("textbox"), {
      target: { value: "ephemeral" },
    });
    expect(localStorage.length).toBe(0);
  });
});

/**
 * The slug -> display resolver SessionView hands down (rc3 D10). Slugs are
 * internal; what the line prints is `ROLE · Model`.
 */
const LABEL = (slug: string) =>
  ({ hands: "HANDS · Opus", eyes: "EYES · Sonnet" })[slug] ?? slug;

describe("ChatInput turn-status + Stop", () => {
  it("keeps the box WRITABLE while busy — Stage replaces Send, Pause stays", () => {
    // The Stage toggle (2026-08-15): rc3 D33's rule was about messages
    // LANDING mid-turn, never about composing. While a turn is in flight the
    // textarea stays open, nothing can SEND (no Send button exists), and the
    // submit slot is Stage — a queued delivery at the next turn boundary.
    render(
      <ChatInput
        activity="busy"
        busy={{ hands: true, eyes: false }}
        busyLabel={LABEL}
        onSend={() => {}}
        onStage={() => {}}
        onCancel={() => {}}
      />,
    );
    expect(screen.getByRole("textbox")).toBeEnabled();
    expect(screen.getByRole("button", { name: "Stage" })).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Send" })).toBeNull();
    expect(screen.getByRole("button", { name: "Pause" })).toBeInTheDocument();
    // rc3 D10: the busy participant is named ROLE · Model, never by a slug or
    // an agent name.
    expect(screen.getByText("HANDS · Opus")).toBeInTheDocument();
    expect(screen.queryByText("hands")).toBeNull();
    expect(screen.getByText("is working")).toBeInTheDocument();
  });

  it.each([
    ["busy", "Stage", "Enter to stage · Shift+Enter for a newline"],
    ["idle", "Send", "Enter to send · Shift+Enter for a newline"],
  ] as const)("says of Enter what the button beside it says: %s", (activity, button, title) => {
    render(<ChatInput activity={activity} onSend={() => {}} onStage={() => {}} />);
    expect(screen.getByRole("button", { name: button })).toBeInTheDocument();
    expect(screen.getByRole("textbox")).toHaveAttribute("title", title);
  });

  it("puts the status and the buttons on ONE footer row under the box, never beside it", () => {
    // Round 11 (the user: "an empty space above Stage and Pause"). The buttons
    // sat beside the auto-growing textarea, bottom-aligned, so every extra
    // line the user typed opened a taller blank column above them, and the
    // locked state spent a third row on the status line. Now: the box, then a
    // footer row that carries the status on the left and the buttons on the
    // right — the same row count as before when locked, no gap at any height.
    render(
      <ChatInput
        activity="busy"
        busy={{ hands: true, eyes: false }}
        busyLabel={LABEL}
        onSend={() => {}}
        onStage={() => {}}
        onCancel={() => {}}
      />,
    );
    const pause = screen.getByRole("button", { name: "Pause" });
    const stage = screen.getByRole("button", { name: "Stage" });
    const status = screen.getByText("is working");
    const row = pause.parentElement!;
    expect(row).toBe(stage.parentElement);
    expect(row.contains(status)).toBe(true);
    // The box is a full-width row of its own ABOVE that footer, so nothing
    // sits beside it to leave a column empty…
    const box = screen.getByRole("textbox").parentElement!;
    expect(row.contains(box)).toBe(false);
    expect(box.nextElementSibling).toBe(row);
    // …and it can shrink with the pane (a textarea's min-content is ~20
    // characters; `min-width:auto` would overflow the split's narrow end).
    expect(box.className).toContain("min-w-0");
    expect(row.className).not.toContain("items-end");
  });

  it("keeps the submitted box read-only until Stage replies, even if the turn ends", async () => {
    let finish!: () => void;
    const pending = new Promise<void>((resolve) => { finish = resolve; });
    const onStage = vi.fn(() => pending);
    const onSend = vi.fn();
    const props = { draftKey: DRAFT_KEY, onStage, onSend };
    const { rerender } = render(<ChatInput {...props} activity="busy" busy={{ hands: true }} />);
    const box = screen.getByRole("textbox");
    fireEvent.change(box, { target: { value: "submitted" } });
    fireEvent.click(screen.getByRole("button", { name: "Stage" }));
    expect(onStage).toHaveBeenCalledWith("submitted");
    expect(box).toHaveAttribute("readonly");
    rerender(<ChatInput {...props} activity="idle" />);
    expect(box).toHaveAttribute("readonly");
    fireEvent.paste(box, { clipboardData: { getData: () => "file:///tmp/later.txt" } });
    fireEvent.keyDown(box, { key: "Enter" });
    expect(onSend).not.toHaveBeenCalled();
    expect(box).toHaveValue("submitted");
    expect(localStorage.getItem(DRAFT_KEY + ":files")).toBeNull();
    await act(async () => { finish(); await pending; });
    expect(box).not.toHaveAttribute("readonly");
    fireEvent.change(box, { target: { value: "mine" } });
    expect(localStorage.getItem(DRAFT_KEY)).toBe("mine");
  });

  it.each([true, false])("keeps a pending Stage across a remount of just that session (accepted: %s)", async (accepted) => {
    let finish!: () => void;
    const pending = new Promise<void>((resolve) => { finish = resolve; });
    const onStage = vi.fn(async () => {
      await pending;
      if (!accepted) throw new Error("refused");
    });
    const box = (id: string) => <ChatInput sessionId={id} draftKey={`bothq:draft:${id}`}
      activity="busy" busy={{ hands: true }} onStage={onStage} onSend={() => {}} />;
    const first = render(box("remount"));
    fireEvent.change(screen.getByRole("textbox"), { target: { value: "submitted" } });
    fireEvent.click(screen.getByRole("button", { name: "Stage" }));
    first.unmount();
    const other = render(box("other"));
    expect(screen.getByRole("textbox")).not.toHaveAttribute("readonly");
    other.unmount();
    render(box("remount"));
    try {
      expect(screen.getByRole("textbox")).toHaveAttribute("readonly");
      expect(screen.getByRole("button", { name: "Staging…" })).toBeDisabled();
    } finally {
      await act(async () => { finish(); await pending; });
    }
    expect(screen.getByRole("textbox")).not.toHaveAttribute("readonly");
    expect(onStage).toHaveBeenCalledTimes(1);
    localStorage.removeItem("bothq:draft:remount");
  });

  it("stages the typed message, locks it, and un-stages back to editable", async () => {
    const onStage = vi.fn().mockResolvedValue(undefined);
    const onUnstage = vi.fn().mockResolvedValue(undefined);
    const { rerender } = render(
      <ChatInput
        activity="busy"
        busy={{ hands: true }}
        busyLabel={LABEL}
        onSend={() => {}}
        onStage={onStage}
        onUnstage={onUnstage}
        onCancel={() => {}}
      />,
    );
    fireEvent.change(screen.getByRole("textbox"), {
      target: { value: "queued while they work" },
    });
    fireEvent.click(screen.getByRole("button", { name: "Stage" }));
    await waitFor(() =>
      expect(onStage).toHaveBeenCalledWith("queued while they work"),
    );

    // The parent flips `staged`: the box locks read-only, the toggle shows
    // Staged (with a check icon), and the text stays visible — it IS the queued message.
    rerender(
      <ChatInput
        activity="busy"
        busy={{ hands: true }}
        busyLabel={LABEL}
        onSend={() => {}}
        onStage={onStage}
        onUnstage={onUnstage}
        onCancel={() => {}}
        staged
        stagedText="queued while they work"
      />,
    );
    const box = screen.getByRole("textbox");
    expect(box).toHaveValue("queued while they work");
    expect(box).toHaveAttribute("readonly");
    fireEvent.click(screen.getByRole("button", { name: "Staged" }));
    await waitFor(() => expect(onUnstage).toHaveBeenCalledTimes(1));
  });

  // issues.md #3, the "sometimes": a delivery that lands while THIS session's
  // view is unmounted (the dashboard, another session) reaches no
  // `session:stage_delivered` handler, so a persisted draft outlives the
  // message it was and refills the box on return. Staging moves the text's home
  // to the backend, so the draft key goes with it — nothing left to resurrect.
  it("drops the persisted draft at stage time and writes it back on unstage", async () => {
    const onStage = vi.fn().mockResolvedValue(undefined);
    const onUnstage = vi.fn((saveDraft: () => void) => saveDraft());
    const { rerender } = render(
      <ChatInput
        draftKey="bothq:draft:s-stage"
        activity="busy"
        busy={{ hands: true }}
        busyLabel={LABEL}
        onSend={() => {}}
        onStage={onStage}
        onUnstage={onUnstage}
        onCancel={() => {}}
      />,
    );
    fireEvent.change(screen.getByRole("textbox"), {
      target: { value: "queued while they work" },
    });
    expect(localStorage.getItem("bothq:draft:s-stage")).toBe("queued while they work");
    fireEvent.click(screen.getByRole("button", { name: "Stage" }));
    await waitFor(() => expect(onStage).toHaveBeenCalledTimes(1));
    // Staged: the backend owns the text now; the key is gone.
    expect(localStorage.getItem("bothq:draft:s-stage")).toBeNull();
    expect(screen.getByRole("textbox")).toHaveValue("queued while they work");

    rerender(
      <ChatInput
        draftKey="bothq:draft:s-stage"
        activity="busy"
        busy={{ hands: true }}
        busyLabel={LABEL}
        onSend={() => {}}
        onStage={onStage}
        onUnstage={onUnstage}
        onCancel={() => {}}
        staged
        stagedText="queued while they work"
      />,
    );
    fireEvent.click(screen.getByRole("button", { name: "Staged" }));
    await waitFor(() => expect(onUnstage).toHaveBeenCalledTimes(1));
    // Editing again: the text is a draft again, persisted again.
    expect(localStorage.getItem("bothq:draft:s-stage")).toBe("queued while they work");
    localStorage.removeItem("bothq:draft:s-stage");
  });

  it("shows a busy turn's age and tool count, and a staged message's place in line", () => {
    // Feedback #44/#45: a long turn read as a stopped session, and a staged
    // message said where it stood only in a tooltip.
    render(
      <ChatInput
        activity="busy"
        busy={{ hands: true }}
        busyLabel={LABEL}
        sessionId="s1"
        onSend={() => {}}
        onStage={() => {}}
        onUnstage={() => {}}
        onCancel={() => {}}
        staged
        stagedText="queued while they work"
      />,
    );
    // No start known yet: no age, rather than one counted from this mount.
    expect(screen.queryByTestId("turn-age")).toBeNull();
    act(() => turnBegan("s1", { hands: 3 / 60 }));
    expect(screen.getByTestId("turn-age")).toHaveTextContent(/· 3s · 0 tools/);
    expect(screen.getByTestId("staged-caption")).toHaveTextContent(
      "lands when the current turn or orientation ends",
    );
  });

  it("shows what the busy participant is running, and nothing once the call is answered", () => {
    // Feedback #79/#91: the liveness the CLI's check-in nudge bought with a
    // chat line now comes from the tool rows themselves.
    const at = (secsAgo: number) => new Date(Date.now() - secsAgo * 1000).toISOString();
    const use = (id: number, tid: string, description: string, secsAgo: number) => ({
      id, session_id: "s1", author: "hands", kind: "tool_use", created_at: at(secsAgo),
      content: JSON.stringify({ name: "Bash", input: { command: "cargo test", description }, tool_use_id: tid }),
    });
    const answered = (id: number, tid: string, secsAgo: number) => ({
      id, session_id: "s1", author: "hands", kind: "tool_result", created_at: at(secsAgo),
      content: JSON.stringify({ tool_use_id: tid, content: "ok", is_error: false }),
    });
    const ui = (
      <ChatInput activity="busy" busy={{ hands: true }} busyLabel={LABEL} sessionId="s1"
        onSend={() => {}} onStage={() => {}} onCancel={() => {}} />
    );
    useChatStore.setState({
      messages: { s1: [use(1, "t1", "List the open items", 200), answered(2, "t1", 190), use(3, "t2", "Run the full Rust test suite", 125)] },
    });
    const { unmount } = render(ui);
    expect(screen.getByTestId("running-tool")).toHaveTextContent("· Run the full Rust test suite (2m)");
    unmount();

    useChatStore.setState({
      messages: { s1: [use(1, "t1", "List the open items", 200), answered(2, "t1", 190)] },
    });
    turnBegan("s1", { hands: 4 });
    render(ui);
    expect(screen.queryByTestId("running-tool")).toBeNull();
    expect(screen.getByTestId("turn-age")).toHaveTextContent("· 4m · 1 tool");
  });

  // The live busy map is SLOT-keyed (`#slot0`) while rows are authored by
  // slug: without `busySlug` the line found no rows ("0 tools", no running
  // tool) in the app, though the slug-keyed tests above passed (smoke after
  // relaunch, s-3158eb35).
  it("reads a slot-keyed busy participant's rows through busySlug", () => {
    const at = (secsAgo: number) => new Date(Date.now() - secsAgo * 1000).toISOString();
    useChatStore.setState({
      messages: {
        s1: [{
          id: 1, session_id: "s1", author: "hands", kind: "tool_use", created_at: at(125),
          content: JSON.stringify({ name: "Bash", input: { command: "cargo test", description: "Run the suite" }, tool_use_id: "t1" }),
        }],
      },
    });
    turnBegan("s1", { "#slot0": 2.5 });
    render(
      <ChatInput activity="busy" busy={{ "#slot0": true, "#slot1": false }} busyLabel={LABEL}
        busySlug={(k) => (k === "#slot0" ? "hands" : k)} sessionId="s1"
        onSend={() => {}} onStage={() => {}} onCancel={() => {}} />,
    );
    expect(screen.getByTestId("running-tool")).toHaveTextContent("· Run the suite (2m)");
    expect(screen.getByTestId("turn-age")).toHaveTextContent("· 2m · 1 tool");
  });

  it("excludes the previous turn's tools from a close-out turn", () => {
    const at = (minutesAgo: number) => new Date(Date.now() - minutesAgo * 60_000).toISOString();
    const row = (id: number, author: string, kind: string, minutesAgo: number, content = "x") => ({
      id, session_id: "s-close", author, kind, content, created_at: at(minutesAgo),
    });
    const before = [
      row(1, "hands", "text", 45),
      row(2, "hands", "tool_use", 40, JSON.stringify({ name: "Bash", input: { command: "old work" }, tool_use_id: "old" })),
      row(3, "system", "system_prompt", 2, "Record any remaining learnings."),
      row(4, "system", "system_notice", 1, "Passive status notice"),
    ];
    useChatStore.setState({ messages: { "s-close": before } });
    turnBegan("s-close", { hands: 2 });
    const props = { activity: "busy" as const, busy: { hands: true }, busyLabel: LABEL, sessionId: "s-close", onSend: () => {} };
    const { unmount } = render(<ChatInput {...props} />);
    expect(screen.getByTestId("turn-age")).toHaveTextContent("· 2m · 0 tools");
    expect(screen.queryByTestId("running-tool")).toBeNull();
    unmount();

    useChatStore.setState({ messages: { "s-close": [...before,
      row(5, "hands", "text", 1),
      row(6, "hands", "tool_use", 0.5, JSON.stringify({ name: "Read", input: { path: "notes.md" }, tool_use_id: "new" })),
    ] } });
    render(<ChatInput {...props} />);
    expect(screen.getByTestId("turn-age")).toHaveTextContent("· 2m · 1 tool");
    expect(screen.getByTestId("running-tool")).toHaveTextContent("Read notes.md");
    expect(screen.getByTestId("running-tool")).not.toHaveTextContent("more");
    useChatStore.setState({ messages: {} });
  });

  it("counts a turn from the time it was handed out, not from the chat or the mount", () => {
    // A user coming back to a 45-minute turn saw "· 0s · 0 tools" (EYES
    // 172d8082); counted from the chat, several turns of one participant with
    // nobody's row between them read as one long turn.
    const at = (minsAgo: number) => new Date(Date.now() - minsAgo * 60_000).toISOString();
    const row = (id: number, author: string, kind: string, minsAgo: number) => ({
      id, session_id: "s1", author, kind, content: "x", created_at: at(minsAgo),
    });
    useChatStore.setState({
      messages: {
        s1: [
          row(1, "user", "text", 50),
          row(2, "hands", "text", 45),
          row(3, "hands", "tool_use", 44),
          row(4, "", "system_notice", 30),
          row(5, "hands", "tool_use", 20),
          row(6, "hands", "tool_use", 1),
        ],
      },
    });
    render(
      <ChatInput activity="busy" busy={{ hands: true }} busyLabel={LABEL} sessionId="s1"
        onSend={() => {}} onStage={() => {}} onCancel={() => {}} />,
    );
    expect(screen.queryByTestId("turn-age")).toBeNull();
    act(() => turnBegan("s1", { hands: 46 }));
    expect(screen.getByTestId("turn-age")).toHaveTextContent("· 46m · 3 tools");
    act(() => turnBegan("s1", { hands: 25 }));
    expect(screen.getByTestId("turn-age")).toHaveTextContent("· 25m · 2 tools");

    // The window holds one page of rows, all of them from this turn: a floor.
    const page = Array.from({ length: CHAT_PAGE }, (_, i) => row(i + 10, "hands", "tool_use", 1));
    act(() => useChatStore.setState({ messages: { s1: page } }));
    expect(screen.getByTestId("turn-age")).toHaveTextContent(`${CHAT_PAGE}+ tools`);
    useChatStore.setState({ messages: {} }); // module-global store: leave it clean
  });

  it("never commits a delivered value with an editable box or enabled Send", () => {
    const onSend = vi.fn();
    const frames: { value: string; editable: boolean; canSend: boolean }[] = [];
    const snapshot = () => {
      const box = document.querySelector("textarea")!;
      const submit = box.form!.querySelector<HTMLButtonElement>('button[type="submit"]');
      frames.push({ value: box.value, editable: !box.readOnly, canSend: !!submit && !submit.disabled });
    };
    const view = (delivered: boolean) => (
      <Profiler id="delivery" onRender={snapshot}>
        <ChatInput activity={delivered ? "idle" : "busy"} onSend={onSend}
          staged={!delivered} stagedText={delivered ? null : "already sent"} deliveredTick={delivered ? 1 : 0} />
      </Profiler>
    );
    const { rerender } = render(view(false));
    expect(screen.getByRole("textbox")).toHaveValue("already sent");
    frames.length = 0;
    rerender(view(true));
    expect(frames.filter((frame) => frame.value && (frame.editable || frame.canSend))).toEqual([]);
    expect(frames.find((frame) => frame.editable)).toEqual({ value: "", editable: true, canSend: false });
    expect(onSend).not.toHaveBeenCalled();
  });

  it.each(["paused", "idle"] as const)("offers take-back and retry with a message still staged while %s", async (activity) => {
    const onSend = vi.fn();
    const onUnstage = vi.fn();
    function Box() {
      const [staged, setStaged] = useState(true);
      return <ChatInput activity={activity} staged={staged} stagedText={staged ? "retry this" : null}
        onSend={onSend} onUnstage={async () => { onUnstage(); setStaged(false); }} />;
    }
    render(<Box />);
    const box = screen.getByRole("textbox");
    expect(box).toHaveValue("retry this");
    expect(box).toHaveAttribute("readonly");
    expect(box).toHaveAttribute("title", "Use Staged to take this message back to edit.");
    if (activity === "paused") expect(screen.queryByText(/Type below to steer/)).toBeNull();
    expect(screen.getByTestId("staged-caption")).toHaveTextContent(activity === "paused"
      ? "your message is staged: Resume delivers it, Staged gives it back to edit"
      : "your message is staged and not delivered yet");
    expect(screen.queryByRole("button", { name: "Send" })).toBeNull();
    fireEvent.keyDown(box, { key: "Enter" });
    fireEvent.submit(box.closest("form")!);
    expect(onSend).not.toHaveBeenCalled();
    fireEvent.click(screen.getByRole("button", { name: "Staged" }));
    expect(onUnstage).toHaveBeenCalledTimes(1);
    expect(box).not.toHaveAttribute("readonly");
    expect(box).toHaveValue("retry this");
    await waitFor(() => expect(screen.getByRole("button", { name: "Send" })).toBeEnabled());
    fireEvent.click(screen.getByRole("button", { name: "Send" }));
    await waitFor(() => expect(onSend).toHaveBeenCalledExactlyOnceWith("retry this"));
  });

  it("takes back once when two presses arrive before the first read finishes", async () => {
    let finish = () => {};
    const pending = new Promise<void>((done) => (finish = done));
    const onUnstage = vi.fn(() => pending);
    const view = (staged: boolean) => <ChatInput activity="busy" staged={staged} stagedText={staged ? "keep this" : null}
      onSend={vi.fn()} onStage={vi.fn()} onUnstage={onUnstage} />;
    const { rerender } = render(view(true));
    const button = screen.getByRole("button", { name: "Staged" });
    act(() => {
      button.click();
      button.click();
    });
    expect(onUnstage).toHaveBeenCalledTimes(1);
    expect(button).toBeDisabled();
    await act(async () => finish());
    rerender(view(false));
    expect(screen.getByRole("textbox")).toHaveValue("keep this");
  });

  it.each(["paused", "busy"] as const)("blocks the replacement button for 400 ms after take-back while %s", async (activity) => {
    vi.useFakeTimers();
    try {
      const submit = vi.fn();
      let finish = () => {};
      const pending = new Promise<void>((done) => (finish = done));
      function Box() {
        const [staged, setStaged] = useState(true);
        return <ChatInput activity={activity} staged={staged} stagedText={staged ? "keep this" : null}
          onStage={submit} onSend={submit} onUnstage={async () => { await pending; setStaged(false); }} />;
      }
      render(<Box />);
      fireEvent.click(screen.getByRole("button", { name: "Staged" }), { detail: 1 });
      act(() => vi.advanceTimersByTime(900));
      await act(async () => finish());
      const next = screen.getByRole("button", { name: activity === "paused" ? "Send" : "Stage" });
      const box = screen.getByRole("textbox");
      fireEvent.click(next, { detail: 2 });
      expect(submit).not.toHaveBeenCalled();
      expect(box).not.toHaveAttribute("readonly");
      fireEvent.change(box, { target: { value: "edited" } });
      act(() => vi.advanceTimersByTime(399));
      expect(next).toBeDisabled();
      fireEvent.keyDown(box, { key: "Enter" });
      fireEvent.submit(box.closest("form")!);
      expect(submit).not.toHaveBeenCalled();
      act(() => vi.advanceTimersByTime(1));
      await act(async () => { fireEvent.click(next); });
      expect(submit).toHaveBeenCalledExactlyOnceWith("edited");
    } finally {
      vi.useRealTimers();
    }
  });

  it("holds a failed take-back for 400 ms and cancels its timer on unmount", async () => {
    vi.useFakeTimers();
    try {
      const onUnstage = vi.fn(async () => { throw new Error("refused"); });
      const { unmount } = render(<ChatInput activity="idle" staged stagedText="keep this" onSend={vi.fn()} onUnstage={onUnstage} />);
      const button = screen.getByRole("button", { name: "Staged" });
      await act(async () => { fireEvent.click(button); });
      expect(button).toBeDisabled();
      act(() => vi.advanceTimersByTime(400));
      expect(button).toBeEnabled();
      await act(async () => { fireEvent.click(button); });
      expect(onUnstage).toHaveBeenCalledTimes(2);
      unmount();
      expect(vi.getTimerCount()).toBe(0);
    } finally {
      vi.useRealTimers();
    }
  });

  it.each(["Send", "Enter", "submit", "Stage"])("blocks %s after a fast delivery until an edit", async (action) => {
    const sessionId = "fast-delivery";
    const onSend = vi.fn();
    const onStage = vi.fn();
    const busy = action === "Stage";
    const { unmount } = render(<ChatInput activity={busy ? "busy" : "idle"} sessionId={sessionId}
      staged={false} onSend={onSend} onStage={onStage} />);
    const box = screen.getByRole("textbox");
    const button = screen.getByRole("button", { name: busy ? "Stage" : "Send" });
    fireEvent.change(box, { target: { value: "already sent" } });
    try {
      act(() => {
        useTrayStaging.getState().markBox(sessionId, true);
        // Before React has painted the disabled button.
        if (action === "Enter") fireEvent.keyDown(box, { key: "Enter" });
        else if (action === "submit") fireEvent.submit(box.closest("form")!);
        else fireEvent.click(button);
      });
      expect(onSend).not.toHaveBeenCalled();
      expect(onStage).not.toHaveBeenCalled();
      expect(button).toBeDisabled();
      expect(box).not.toHaveAttribute("readonly");
      fireEvent.change(box, { target: { value: "a newer message" } });
      expect(useTrayStaging.getState().stagedBox[sessionId]).toBe(false);
      expect(button).toBeEnabled();
      fireEvent.click(button);
      await waitFor(() => expect(busy ? onStage : onSend).toHaveBeenCalledExactlyOnceWith("a newer message"));
    } finally {
      unmount();
      useTrayStaging.getState().markBox(sessionId, false);
    }
  });

  it("keeps Staged through the turn end until delivery releases an empty box", () => {
    const onSend = vi.fn();
    const view = (busy: boolean) => <ChatInput activity={busy ? "busy" : "idle"} staged stagedText="already sent" onSend={onSend} />;
    const { rerender } = render(view(true));
    const box = screen.getByRole("textbox");
    const button = screen.getByRole("button", { name: "Staged" });
    rerender(view(false));
    expect(screen.getByRole("button", { name: "Staged" })).toBe(button);
    expect(screen.queryByRole("button", { name: "Send" })).toBeNull();
    fireEvent.keyDown(box, { key: "Enter" });
    fireEvent.submit(box.closest("form")!);
    expect(onSend).not.toHaveBeenCalled();
    rerender(<ChatInput activity="idle" deliveredTick={1} onSend={onSend} />);
    expect(box).toHaveValue("");
    expect(screen.getByRole("button", { name: "Send" })).toBeDisabled();
    fireEvent.change(box, { target: { value: "a newer message" } });
    fireEvent.keyDown(box, { key: "Enter" });
    expect(onSend).toHaveBeenCalledExactlyOnceWith("a newer message");
  });

  it("clears the draft when the staged delivery lands", () => {
    const { rerender } = render(
      <ChatInput
        activity="busy"
        busy={{ hands: true }}
        busyLabel={LABEL}
        onSend={() => {}}
        onStage={() => {}}
        onCancel={() => {}}
        deliveredTick={0}
      />,
    );
    fireEvent.change(screen.getByRole("textbox"), {
      target: { value: "about to deliver" },
    });
    rerender(
      <ChatInput
        activity="idle"
        busy={{}}
        busyLabel={LABEL}
        onSend={() => {}}
        onStage={() => {}}
        onCancel={() => {}}
        deliveredTick={1}
      />,
    );
    expect(screen.getByRole("textbox")).toHaveValue("");
  });

  // These two pin ChatInput's HALF of the remount case: the box seeds from the
  // persisted draft, so what it comes back holding is decided entirely by
  // whether that key survived. Neither executes the line that removes it —
  // that is `SessionView`'s handler, pinned by
  // `SessionView.test.tsx`'s "clears the persisted draft even with the composer
  // unmounted". An earlier version of this comment claimed the removal was
  // done "by the SessionView handler" while the test did it inline, which is a
  // doc claim about a line the test never runs.
  it("seeds empty when the draft was cleared while it was unmounted", () => {
    // SETUP, not the behaviour under test: stand the world up as it is AFTER
    // SessionView's handler ran and the composer was unmounted for it.
    localStorage.setItem("bothq:draft:s1", "queued while they work");
    localStorage.removeItem("bothq:draft:s1");
    render(
      <ChatInput
        draftKey="bothq:draft:s1"
        activity="idle"
        busy={{}}
        busyLabel={LABEL}
        onSend={() => {}}
        onStage={() => {}}
        onCancel={() => {}}
        deliveredTick={1}
      />,
    );
    expect(screen.getByRole("textbox")).toHaveValue("");
  });

  // The inverse, so the pair states the whole rule: a surviving draft comes
  // back in the box. This is the symptom the user reported, reproduced at the
  // component level.
  it("seeds the delivered text back if the draft survived", () => {
    localStorage.setItem("bothq:draft:s2", "queued while they work");
    render(
      <ChatInput
        draftKey="bothq:draft:s2"
        activity="idle"
        busy={{}}
        busyLabel={LABEL}
        onSend={() => {}}
        onStage={() => {}}
        onCancel={() => {}}
        deliveredTick={1}
      />,
    );
    expect(screen.getByRole("textbox")).toHaveValue("queued while they work");
    localStorage.removeItem("bothq:draft:s2");
  });

  // The composer's half of the "I have to manually clear it" report. The box
  // itself was never the culprit — the delivered message was re-staged behind
  // it (see `SessionView`'s re-stage effect), so `staged`/`stagedText` came
  // back legitimately and this component did the right thing with them.
  //
  // Pinned anyway, because it is the invariant the fix relies on: a delivery
  // clears the box, a LATER genuine stage still rehydrates it, and the two are
  // told apart by the props rather than by timing.
  it("clears on delivery and still rehydrates a genuinely new staged message", () => {
    const { rerender } = render(
      <ChatInput
        activity="busy"
        busy={{ hands: true }}
        busyLabel={LABEL}
        onSend={() => {}}
        onStage={() => {}}
        onCancel={() => {}}
        staged
        stagedText="queued while they work"
        deliveredTick={0}
      />,
    );
    expect(screen.getByRole("textbox")).toHaveValue("queued while they work");

    // Delivery fires. The tick bumps, but the staged query has NOT come back
    // yet — this is the window the bug lived in.
    rerender(
      <ChatInput
        activity="idle"
        busy={{}}
        busyLabel={LABEL}
        onSend={() => {}}
        onStage={() => {}}
        onCancel={() => {}}
        staged
        stagedText="queued while they work"
        deliveredTick={1}
      />,
    );
    expect(screen.getByRole("textbox")).toHaveValue("");

    // The refetch lands: still clear.
    rerender(
      <ChatInput
        activity="idle"
        busy={{}}
        busyLabel={LABEL}
        onSend={() => {}}
        onStage={() => {}}
        onCancel={() => {}}
        staged={false}
        stagedText={null}
        deliveredTick={1}
      />,
    );
    expect(screen.getByRole("textbox")).toHaveValue("");

    // And the guard must not be permanent: a NEW staged message still
    // rehydrates, which is what the effect is actually for (a reload while
    // staged). Suppressing that forever would be a quieter second bug.
    rerender(
      <ChatInput
        activity="busy"
        busy={{ hands: true }}
        busyLabel={LABEL}
        onSend={() => {}}
        onStage={() => {}}
        onCancel={() => {}}
        staged
        stagedText="a different queued message"
        deliveredTick={1}
      />,
    );
    expect(screen.getByRole("textbox")).toHaveValue("a different queued message");
  });

  it("names the busy participant by role and model whichever slot it is in", () => {
    // The old line hardcoded slot 1 = "Rain" + the verb "is reviewing", which
    // is bot-hq claiming to know what a role MEANS. It knows only that a turn
    // is in flight, and who the roster says that participant is.
    render(
      <ChatInput
        activity="busy"
        busy={{ hands: false, eyes: true }}
        busyLabel={LABEL}
        onSend={() => {}}
        onCancel={() => {}}
      />,
    );
    expect(screen.getByText("EYES · Sonnet")).toBeInTheDocument();
    expect(screen.getByText("is working")).toBeInTheDocument();
    expect(screen.queryByText("HANDS · Opus")).toBeNull();
  });

  it("shows every participant a broadcast left busy", () => {
    render(
      <ChatInput
        activity="busy"
        busy={{ hands: true, eyes: true }}
        busyLabel={LABEL}
        onSend={() => {}}
        onCancel={() => {}}
      />,
    );
    expect(screen.getByText("HANDS · Opus")).toBeInTheDocument();
    expect(screen.getByText("EYES · Sonnet")).toBeInTheDocument();
  });

  it("falls back to the slug when the roster has no row for a busy author", () => {
    // A participant that left the session still has to be attributable — an
    // unattributed "is working" is worse than an internal key.
    render(
      <ChatInput
        activity="busy"
        busy={{ ghost: true }}
        busyLabel={LABEL}
        onSend={() => {}}
        onCancel={() => {}}
      />,
    );
    expect(screen.getByText("ghost")).toBeInTheDocument();
  });

  it("keeps the textarea + Send on idle and awaiting-user (the user's turn)", () => {
    const { rerender } = render(
      <ChatInput activity="idle" onSend={() => {}} onCancel={() => {}} />,
    );
    expect(screen.getByRole("textbox")).toBeEnabled();
    expect(screen.getByRole("button", { name: "Send" })).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Pause" })).toBeNull();

    rerender(
      <ChatInput activity="awaiting_user" onSend={() => {}} onCancel={() => {}} />,
    );
    expect(screen.getByRole("textbox")).toBeEnabled();
    expect(screen.getByRole("button", { name: "Send" })).toBeInTheDocument();
  });

  it("cannot SEND while a participant works, even with a question parked", () => {
    // **This test has changed subject twice, and each time the subject was
    // the contract.** At rc3 D33 it locked the whole box ("users are never
    // allowed to type while agents are working"). The Stage toggle
    // (2026-08-15) moved the lock from the BOX to the SEND: composing is
    // free, but no message can LAND while a turn is in flight — the submit
    // slot is Stage (a boundary-queued delivery), and Pause remains the one
    // interrupt.
    render(
      <ChatInput
        activity="awaiting_user"
        busy={{ hands: true, eyes: false }}
        busyLabel={LABEL}
        onSend={() => {}}
        onStage={() => {}}
        onCancel={() => {}}
      />,
    );
    expect(screen.queryByRole("button", { name: "Send" })).toBeNull();
    expect(screen.getByRole("button", { name: "Stage" })).toBeInTheDocument();
    expect(screen.getByRole("textbox")).toBeEnabled();
    expect(screen.getByText("HANDS · Opus")).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Pause" })).toBeInTheDocument();
  });

  it("gates SEND on the busy MAP even when the session enum has lost it", () => {
    // The mechanism behind the test above, isolated: `SessionActivity::derive`
    // ranks `awaiting` above `busy`, so the collapsed enum cannot answer "is
    // anyone working". The per-participant map can, and the backend emits it on
    // every activity event whatever the derived state.
    //
    // Mutation check for whoever edits `isLocked`: drop the `anyBusy(busy)` arm
    // and this is the test that goes red — a Send button under a working ring.
    render(
      <ChatInput
        activity="awaiting_user"
        busy={{ eyes: true }}
        busyLabel={LABEL}
        onSend={() => {}}
        onStage={() => {}}
        onCancel={() => {}}
      />,
    );
    expect(screen.queryByRole("button", { name: "Send" })).toBeNull();
    expect(screen.getByRole("button", { name: "Stage" })).toBeInTheDocument();
  });

  it("unlocks the moment the last participant stops, with no halt required", () => {
    // "No halt = no type" is a floor, not a ceiling: the box opens when nobody
    // is working, whether the session halted, went idle, or simply finished a
    // lap. Nothing has to grant permission.
    render(
      <ChatInput
        activity="awaiting_user"
        busy={{ hands: false, eyes: false }}
        busyLabel={LABEL}
        onSend={() => {}}
        onCancel={() => {}}
      />,
    );
    expect(screen.getByRole("textbox")).toBeEnabled();
  });

  it("shows no still-working notice when nobody is busy", () => {
    const { rerender } = render(
      <ChatInput
        activity="awaiting_user"
        busy={{ hands: false, eyes: false }}
        busyLabel={LABEL}
        onSend={() => {}}
      />,
    );
    expect(screen.queryByText(/still|turn hasn't ended/)).toBeNull();
    expect(screen.queryByText("HANDS · Opus")).toBeNull();

    // …and none on a plain idle session either.
    rerender(<ChatInput activity="idle" onSend={() => {}} />);
    expect(screen.queryByText("HANDS · Opus")).toBeNull();
  });

  it("labels a paused session that is still finishing a tool", () => {
    render(
      <ChatInput
        activity="paused"
        busy={{ hands: true, eyes: false }}
        busyLabel={LABEL}
        onSend={() => {}}
        onResume={() => {}}
      />,
    );
    expect(screen.getByText("Stopping ·")).toBeInTheDocument();
    expect(
      screen.getByText("— finishing the current tool."),
    ).toBeInTheDocument();
    // Paused keeps its own bar + an open textarea for a steer.
    expect(screen.getByRole("textbox")).toBeEnabled();
    expect(screen.getByRole("button", { name: "Resume" })).toBeInTheDocument();
  });

  it("calls onCancel and shows Pausing… when Pause is pressed", async () => {
    const onCancel = vi.fn().mockResolvedValue(undefined);
    render(
      <ChatInput
        activity="busy"
        busy={{ hands: true, eyes: false }}
        busyLabel={LABEL}
        onSend={() => {}}
        onCancel={onCancel}
      />,
    );
    fireEvent.click(screen.getByRole("button", { name: "Pause" }));
    await waitFor(() => expect(onCancel).toHaveBeenCalledTimes(1));
    expect(
      screen.getByRole("button", { name: "Pausing…" }),
    ).toBeInTheDocument();
  });

  it("shows the status with no Pause when busy without onCancel", () => {
    render(
      <ChatInput
        activity="busy"
        busy={{ hands: true, eyes: false }}
        busyLabel={LABEL}
        onSend={() => {}}
      />,
    );
    // No Pause (no onCancel), no Send; the box is open for composing and
    // Stage is present but disabled — this surface has no onStage either.
    expect(screen.getByRole("textbox")).toBeEnabled();
    expect(screen.queryByRole("button", { name: "Pause" })).toBeNull();
    expect(screen.queryByRole("button", { name: "Send" })).toBeNull();
    expect(screen.getByRole("button", { name: "Stage" })).toBeDisabled();
    expect(screen.getByText("HANDS · Opus")).toBeInTheDocument();
  });

  it("reads Stopping… with a disabled Pause and a disabled box while cancelling", () => {
    // Mid-kill is the one state where even composing is off: the box is about
    // to change hands and a keystroke race helps nobody.
    render(
      <ChatInput activity="cancelling" onSend={() => {}} onCancel={() => {}} />,
    );
    expect(screen.getByRole("textbox")).toBeDisabled();
    expect(screen.getByText(/Stopping/)).toBeInTheDocument();
    const stop = screen.getByRole("button", { name: "Pausing…" });
    expect(stop).toBeInTheDocument();
    expect(stop).toBeDisabled();
  });
});

describe("ChatInput paused bar", () => {
  it("shows the paused bar with an OPEN textarea while paused", () => {
    render(
      <ChatInput
        activity="paused"
        onSend={() => {}}
        onCancel={() => {}}
        onResume={() => {}}
        onClose={() => {}}
      />,
    );
    // The steer path: textarea + Send stay available under the paused bar.
    expect(screen.getByRole("textbox")).toBeEnabled();
    expect(screen.getByText(/Paused/)).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Resume" })).toBeInTheDocument();
    expect(
      screen.getByRole("button", { name: "Close session" }),
    ).toBeInTheDocument();
    // The Stop button belongs to the locked states, not paused.
    expect(screen.queryByRole("button", { name: "Pause" })).toBeNull();
  });

  it("says who took the Pause and when (#199)", () => {
    const { rerender } = render(
      <ChatInput activity="paused" onSend={() => {}} onResume={() => {}} pausedBy="by you at 01:02, kept across a relaunch" />,
    );
    expect(screen.getByText(/by you at 01:02, kept across a relaunch/)).toBeInTheDocument();
    rerender(<ChatInput activity="paused" onSend={() => {}} onResume={() => {}} />);
    expect(screen.queryByText(/by you at/)).toBeNull();
  });

  it("says a turn is still stopping, or an exit unconfirmed, while paused (#216 A4)", () => {
    const { useActivityStore } = activityModule;
    const set = (detail: "at_rest" | "turn_in_flight" | "exit_unconfirmed") =>
      act(() => useActivityStore.getState().setActivity("s-pause", "paused", {}, detail));
    set("turn_in_flight");
    const { rerender } = render(
      <ChatInput sessionId="s-pause" activity="paused" onSend={() => {}} onResume={() => {}} />,
    );
    expect(screen.getByText(/a turn is still stopping/)).toBeInTheDocument();
    set("exit_unconfirmed");
    rerender(<ChatInput sessionId="s-pause" activity="paused" onSend={() => {}} onResume={() => {}} />);
    expect(screen.getByText(/was not seen to stop or to exit/)).toBeInTheDocument();
    set("at_rest");
    rerender(<ChatInput sessionId="s-pause" activity="paused" onSend={() => {}} onResume={() => {}} />);
    expect(screen.getByText(/agents halted/)).toBeInTheDocument();
    expect(screen.queryByText(/still stopping/)).toBeNull();
    // Leaving paused drops the detail.
    act(() => useActivityStore.getState().setActivity("s-pause", "idle", {}, "turn_in_flight"));
    expect(useActivityStore.getState().pauseDetailBySession["s-pause"]).toBeUndefined();
  });

  it("calls onResume and latches Resuming… until activity leaves paused", async () => {
    const onResume = vi.fn().mockResolvedValue(undefined);
    const { rerender } = render(
      <ChatInput
        activity="paused"
        onSend={() => {}}
        onResume={onResume}
        onClose={() => {}}
      />,
    );
    fireEvent.click(screen.getByRole("button", { name: "Resume" }));
    await waitFor(() => expect(onResume).toHaveBeenCalledTimes(1));
    expect(screen.getByRole("button", { name: "Resuming…" })).toBeDisabled();
    // Backend resumes → busy event → the bar goes away.
    rerender(
      <ChatInput
        activity="busy"
        busy={{ hands: true, eyes: true }}
        busyLabel={LABEL}
        onSend={() => {}}
        onResume={onResume}
        onClose={() => {}}
      />,
    );
    expect(screen.queryByText(/Paused/)).toBeNull();
  });

  it("routes Close session to onClose (the parent's confirm flow)", () => {
    const onClose = vi.fn();
    render(
      <ChatInput
        activity="paused"
        onSend={() => {}}
        onResume={() => {}}
        onClose={onClose}
      />,
    );
    fireEvent.click(screen.getByRole("button", { name: "Close session" }));
    expect(onClose).toHaveBeenCalledTimes(1);
  });

  it("hides the paused bar (and its buttons) outside paused", () => {
    render(
      <ChatInput
        activity="idle"
        onSend={() => {}}
        onResume={() => {}}
        onClose={() => {}}
      />,
    );
    expect(screen.queryByText(/Paused/)).toBeNull();
    expect(screen.queryByRole("button", { name: "Resume" })).toBeNull();
    expect(screen.queryByRole("button", { name: "Close session" })).toBeNull();
  });
});

// ===========================================================================
// rc3 D17 — the `@` picker
// ===========================================================================

describe("ChatInput mention picker", () => {
  const ROSTER = [
    { slug: "hands", label: "HANDS · Claude Opus 5" },
    { slug: "eyes", label: "EYES · DeepSeek V4 Pro" },
    { slug: "advisor", label: "ADVISOR · Claude Opus 5" },
  ];

  beforeEach(() => localStorage.clear());

  /** Type `text` with the caret left at the end, which is where a picker looks. */
  function type(text: string) {
    const box = screen.getByRole("textbox") as HTMLTextAreaElement;
    fireEvent.change(box, {
      target: { value: text, selectionStart: text.length },
    });
    return box;
  }

  it("offers this session's participants, and only those", () => {
    render(<ChatInput onSend={() => {}} mentionables={ROSTER} />);
    type("@");
    const options = screen.getAllByRole("option").map((o) => o.textContent);
    expect(options).toHaveLength(3);
    expect(options.join(" ")).toContain("ADVISOR");
    // Mentioning a non-participant is not an error to report — it is a thing
    // the UI cannot express, which is the point of a picker over free text.
    type("@nobody");
    expect(screen.queryByRole("listbox")).toBeNull();
  });

  it("filters as you type, by slug or by what is displayed", () => {
    render(<ChatInput onSend={() => {}} mentionables={ROSTER} />);
    type("@adv");
    expect(screen.getAllByRole("option")).toHaveLength(1);
    // The user reads "ADVISOR", not "advisor" — matching the label is what
    // makes the picker findable by the name that is on screen.
    type("@DeepSeek");
    expect(screen.getAllByRole("option")[0]).toHaveTextContent("EYES");
  });

  it("inserts the slug the backend parses, not the label", () => {
    render(<ChatInput onSend={() => {}} mentionables={ROSTER} />);
    type("look @adv");
    fireEvent.mouseDown(screen.getAllByRole("option")[0]);
    // `@advisor ` — the trailing space is deliberate, so the next word is not
    // swallowed into the slug.
    expect(screen.getByRole("textbox")).toHaveValue("look @advisor ");
  });

  it("does not open on an email address", () => {
    render(<ChatInput onSend={() => {}} mentionables={ROSTER} />);
    type("mail me at someone@ha");
    expect(screen.queryByRole("listbox")).toBeNull();
  });

  it("Enter picks the highlighted participant instead of sending", () => {
    const onSend = vi.fn().mockResolvedValue(undefined);
    render(<ChatInput onSend={onSend} mentionables={ROSTER} />);
    const box = type("@e");
    fireEvent.keyDown(box, { key: "Enter" });
    expect(onSend).not.toHaveBeenCalled();
    expect(box).toHaveValue("@eyes ");
    // …and with the picker closed, Enter sends as usual.
    fireEvent.keyDown(box, { key: "Enter" });
    expect(onSend).toHaveBeenCalledWith("@eyes");
  });

  it("arrow keys move the highlight", () => {
    render(<ChatInput onSend={() => {}} mentionables={ROSTER} />);
    const box = type("@");
    fireEvent.keyDown(box, { key: "ArrowDown" });
    fireEvent.keyDown(box, { key: "Enter" });
    expect(box).toHaveValue("@eyes ");
  });

  it("Escape dismisses the picker without dismissing what was typed", () => {
    render(<ChatInput onSend={() => {}} mentionables={ROSTER} />);
    const box = type("@adv");
    fireEvent.keyDown(box, { key: "Escape" });
    expect(screen.queryByRole("listbox")).toBeNull();
    expect(box).toHaveValue("@adv");
  });

  it("stays out of the way when there is no roster to offer", () => {
    render(<ChatInput onSend={() => {}} />);
    type("@anything");
    expect(screen.queryByRole("listbox")).toBeNull();
  });
});

// ===========================================================================
// ideas.md 2026-08-24 — the `#` document picker (same walker as `@`)
// ===========================================================================

describe("ChatInput document picker", () => {
  const DOCS = [
    { key: "doc/investigate", label: "doc/investigate (investigate)", insert: "(session doc: investigate)" },
    { key: "bot-hq/conventions.md", label: "bot-hq/conventions.md", insert: "/Users/x/library/projects/bot-hq/conventions.md" },
  ];

  function type(text: string) {
    const box = screen.getByRole("textbox") as HTMLTextAreaElement;
    fireEvent.change(box, {
      target: { value: text, selectionStart: text.length },
    });
    return box;
  }

  it("offers the documents on # and keeps the TOKEN in the box (round 13)", () => {
    render(<ChatInput onSend={() => {}} docMentionables={DOCS} />);
    type("read #doc");
    expect(screen.getAllByRole("option")).toHaveLength(1);
    fireEvent.mouseDown(screen.getAllByRole("option")[0]);
    expect(screen.getByRole("textbox")).toHaveValue("read #doc/investigate ");
  });

  it("a CL file's token is project-namespaced; the abs path leaves only at Send", async () => {
    const onSend = vi.fn().mockResolvedValue(undefined);
    render(<ChatInput onSend={onSend} docMentionables={DOCS} />);
    const box = type("#bot");
    fireEvent.keyDown(box, { key: "Enter" });
    expect(box).toHaveValue("#bot-hq/conventions.md ");
    fireEvent.keyDown(box, { key: "Enter" });
    await waitFor(() =>
      expect(onSend).toHaveBeenCalledWith(
        "`/Users/x/library/projects/bot-hq/conventions.md`",
      ),
    );
  });

  it("does not open inside a word (issue#5 is prose, not a mention)", () => {
    render(<ChatInput onSend={() => {}} docMentionables={DOCS} />);
    type("see issue#5");
    expect(screen.queryByRole("listbox")).toBeNull();
  });

  it("stays out of the way with no documents to offer", () => {
    render(<ChatInput onSend={() => {}} />);
    type("#anything");
    expect(screen.queryByRole("listbox")).toBeNull();
  });

  it("keeps the @ and # sources separate", () => {
    // (attached files also ride the # picker — covered by the paste tests.)
    render(
      <ChatInput
        onSend={() => {}}
        mentionables={[{ slug: "hands", label: "HANDS · Opus" }]}
        docMentionables={DOCS}
      />,
    );
    type("@");
    expect(screen.getAllByRole("option")).toHaveLength(1);
    expect(screen.getAllByRole("option")[0]).toHaveTextContent("HANDS");
    type("#");
    expect(screen.getAllByRole("option")).toHaveLength(2);
    expect(screen.getAllByRole("option")[0]).toHaveTextContent("doc/investigate");
  });
});

// ===========================================================================
// ideas.md 2026-08-24 — `/` promptcodes: token → the configured prompt text
// ===========================================================================

describe("ChatInput promptcode picker", () => {
  const CODES = [
    {
      code: "n-verify",
      prompt:
        "Do n rounds of verification (you decide n), different angles.\nIf a round fails, start over from 1/n",
    },
    { code: "ship", prompt: "Run the gates and commit." },
  ];

  function type(text: string) {
    const box = screen.getByRole("textbox") as HTMLTextAreaElement;
    fireEvent.change(box, {
      target: { value: text, selectionStart: text.length },
    });
    return box;
  }

  it("keeps /code in the box and sends the FULL prompt (round 13)", async () => {
    const onSend = vi.fn().mockResolvedValue(undefined);
    render(<ChatInput onSend={onSend} promptcodes={CODES} />);
    const box = type("/n-v");
    fireEvent.keyDown(box, { key: "Enter" });
    expect(box).toHaveValue("/n-verify ");
    fireEvent.keyDown(box, { key: "Enter" });
    await waitFor(() =>
      expect(onSend).toHaveBeenCalledWith(
        "\n> Do n rounds of verification (you decide n), different angles.\n> If a round fails, start over from 1/n\n\n",
      ),
    );
  });

  it("backticks escape: no picker over `/code`, and it sends literally", async () => {
    const onSend = vi.fn().mockResolvedValue(undefined);
    render(<ChatInput onSend={onSend} promptcodes={CODES} />);
    const box = type("type `/n-verify");
    expect(screen.queryByRole("listbox")).toBeNull();
    fireEvent.change(box, {
      target: { value: "type `/n-verify` yourself", selectionStart: 25 },
    });
    fireEvent.keyDown(box, { key: "Enter" });
    await waitFor(() =>
      expect(onSend).toHaveBeenCalledWith("type `/n-verify` yourself"),
    );
  });

  it("does not open inside a path (foo/bar is prose)", () => {
    render(<ChatInput onSend={() => {}} promptcodes={CODES} />);
    type("look at foo/bar");
    expect(screen.queryByRole("listbox")).toBeNull();
  });

  it("does not open after ./ or ~/ either (e052ae77 — a path stays a path)", () => {
    render(
      <ChatInput
        onSend={() => {}}
        promptcodes={[{ code: "test", prompt: "EXPANDED" }]}
      />,
    );
    type("run ./te");
    expect(screen.queryByRole("listbox")).toBeNull();
    type("cd ~/te");
    expect(screen.queryByRole("listbox")).toBeNull();
    // After whitespace it is a token and the picker serves it.
    type("say /te");
    expect(screen.getAllByRole("option")).toHaveLength(1);
  });

  it("chips a live token in the backdrop and leaves a dead one plain", () => {
    const { container } = render(
      <ChatInput onSend={() => {}} promptcodes={CODES} />,
    );
    const box = screen.getByRole("textbox") as HTMLTextAreaElement;
    fireEvent.change(box, {
      target: { value: "do /n-verify not /nope", selectionStart: 0 },
    });
    const chip = container.querySelector('[data-token="code"]');
    expect(chip?.textContent).toBe("/n-verify");
    // The dead token gets no chip — the visible difference.
    expect(container.querySelectorAll("[data-token]")).toHaveLength(1);
  });

  it("stays out of the way with no codes configured", () => {
    render(<ChatInput onSend={() => {}} />);
    type("/anything");
    expect(screen.queryByRole("listbox")).toBeNull();
  });
});

describe("ChatInput file paste", () => {
  function pasteInto(box: HTMLElement, uriList: string) {
    fireEvent.paste(box, {
      clipboardData: {
        getData: (t: string) => (t === "text/uri-list" ? uriList : ""),
        items: [],
      },
    });
  }

  it("inserts a Finder-copied file as a short #token, expanding at send", async () => {
    const onSend = vi.fn().mockResolvedValue(undefined);
    render(<ChatInput onSend={onSend} />);
    const box = screen.getByRole("textbox") as HTMLTextAreaElement;
    fireEvent.change(box, { target: { value: "", selectionStart: 0 } });
    pasteInto(box, "file:///tmp/a%20b.md\n");
    // The token, not the path (round 13) — basename, whitespace sanitized.
    expect(box).toHaveValue("#a-b.md ");
    fireEvent.keyDown(box, { key: "Enter" });
    await waitFor(() =>
      expect(onSend).toHaveBeenCalledWith("`/tmp/a b.md`"),
    );
  });

  it("an attachment token survives a composer remount (cce52574)", async () => {
    // The user's normal workflow: drop a file, switch sessions (ChatInput
    // unmounts), come back. The draft restores the token; the persisted map
    // must restore the PATH behind it — a dead token is pixel-identical to a
    // live one and silently sent literal prose.
    const onSend = vi.fn().mockResolvedValue(undefined);
    localStorage.clear();
    const { unmount } = render(
      <ChatInput onSend={() => {}} draftKey="bothq:draft:s-test" />,
    );
    const box = screen.getByRole("textbox") as HTMLTextAreaElement;
    pasteInto(box, "file:///tmp/shot.png\n");
    expect(box).toHaveValue("#shot.png ");
    unmount();

    render(<ChatInput onSend={onSend} draftKey="bothq:draft:s-test" />);
    const restored = screen.getByRole("textbox") as HTMLTextAreaElement;
    expect(restored).toHaveValue("#shot.png ");
    fireEvent.keyDown(restored, { key: "Enter" });
    await waitFor(() => expect(onSend).toHaveBeenCalledWith("`/tmp/shot.png`"));
    localStorage.clear();
  });

  it("dedupes same-named attachments with a numbered token", () => {
    render(<ChatInput onSend={() => {}} />);
    const box = screen.getByRole("textbox") as HTMLTextAreaElement;
    pasteInto(box, "file:///one/report.md\n");
    pasteInto(box, "file:///two/report.md\n");
    expect(box).toHaveValue("#report.md #report-2.md ");
  });

  it("leaves plain-text pastes to the browser default", () => {
    render(<ChatInput onSend={() => {}} />);
    const box = screen.getByRole("textbox") as HTMLTextAreaElement;
    pasteInto(box, "");
    expect(box).toHaveValue("");
  });
});

describe("ChatInput staged answers (rc3 D34)", () => {
  it("enables Send on an empty box when picks are staged", async () => {
    // Answering without commentary is a complete response — the user's tinker
    // flow in reverse: sometimes the picks ARE the whole reply.
    const onSend = vi.fn().mockResolvedValue(undefined);
    render(<ChatInput onSend={onSend} stagedAnswers={2} />);
    expect(screen.getByText("+2 answers")).toBeInTheDocument();
    const send = screen.getByRole("button", { name: "Send" });
    expect(send).toBeEnabled();
    fireEvent.click(send);
    await waitFor(() => expect(onSend).toHaveBeenCalledWith(""));
  });

  it("keeps Send disabled on an empty box with nothing staged", () => {
    render(<ChatInput onSend={() => {}} stagedAnswers={0} />);
    expect(screen.getByRole("button", { name: "Send" })).toBeDisabled();
    expect(screen.queryByText(/answers?$/)).toBeNull();
  });
});

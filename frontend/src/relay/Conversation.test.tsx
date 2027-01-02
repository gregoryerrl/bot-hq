import { act, cleanup, fireEvent, screen, waitFor, within } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";
import { be, calls, fire, haltCall, handlers, mockInvoke, go, msg, project, renderRelay, resize, turnOf, view } from "./relayHarness";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn() }));
vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn() }));
vi.mock("@tauri-apps/plugin-notification", () => ({
  isPermissionGranted: vi.fn(async () => true),
  requestPermission: vi.fn(async () => "granted"),
  sendNotification: vi.fn(),
}));

describe("the conversation with a project's Driver", () => {
  const field = () => view().getByLabelText("Message this Driver");

    it("keeps exactly one message composer with a halted worker beside the Driver", async () => {
      be.cardless = true;
      be.drivers = [{ session_id: "s-1", driver: "s-drv" }];
      be.halts = [{ session_id: "s-1", declared_by: "hands", reason: "Pick a format.",
        declared_at: "2026-12-21T10:00:00Z", wake_at: null, at_rest: false, driver: null }];
      renderRelay();
      fireEvent.click(await view().findByRole("button", { name: /^fix the parser #7/ }));
      await view().findByRole("region", { name: "Its halt" });
      expect(document.querySelectorAll(".rl-outbox")).toHaveLength(1);
      expect(screen.queryByLabelText("Message fix the parser #7")).toBeNull();
      expect(field()).toHaveAttribute("placeholder", "Message alpha's Driver…");
      expect(view().getByRole("link", { name: "Open the session" })).toHaveAttribute("href", "/relay/sessions/s-1");
      expect(calls("broadcast_message")).toHaveLength(0);
    });

    it("keeps the same part of a message when the lines reflow", async () => {
      const resized = new Set<() => void>();
      vi.stubGlobal("ResizeObserver", class {
        constructor(private run: () => void) {}
        observe(el: Element) { if (el.matches(".rl-airchat")) resized.add(this.run); }
        unobserve() {}
        disconnect() { resized.delete(this.run); }
      });
      be.messages = [msg(8, "driver", "text", "A long reading.")];
      renderRelay();
      await view().findByText("A long reading.");
      const pane = view().getByLabelText("Chat with this Driver");
      const row = pane.querySelector<HTMLElement>(".rl-msg")!;
      Object.defineProperties(pane, { clientHeight: { value: 200 }, scrollHeight: { value: 2400 } });
      vi.spyOn(row, "getBoundingClientRect").mockImplementation(() => {
        const height = window.innerWidth < 1100 ? 1200 : 2400;
        return { top: -pane.scrollTop, bottom: height - pane.scrollTop, height } as DOMRect;
      });
      pane.scrollTop = 800;
      fireEvent.scroll(pane);
      resize(1000);
      act(() => resized.forEach((run) => run()));
      expect(pane.scrollTop).toBe(400);
      resize(1440);
      act(() => resized.forEach((run) => run()));
      expect(pane.scrollTop).toBe(800);
    });

    // Every visible message occupies 100 px. Start 40 px into the third.
    function chatLayout(pane: HTMLElement) {
      Object.defineProperties(pane, { clientHeight: { value: 100 }, scrollHeight: { value: 600 } });
      return vi.spyOn(HTMLElement.prototype, "getBoundingClientRect").mockImplementation(function (this: HTMLElement) {
        const top = this.matches(".rl-msg") ? [...pane.querySelectorAll(".rl-msg")].indexOf(this) * 100 - pane.scrollTop : 0;
        return { top, height: 100, bottom: top + 100 } as DOMRect;
      });
    }

    it("keeps the reading position when only the interior Driver rows change", async () => {
      const line = (id: number) => msg(id, "driver", "text", "Entry " + id);
      be.words = [1, 7].map((message_id) => ({ message_id, created_at: line(message_id).created_at, text: "User " + message_id }));
      be.messages = [2, 3, 4, 5].map(line);
      renderRelay();
      await view().findByText("Entry 3");
      const pane = view().getByLabelText("Chat with this Driver");
      const box = chatLayout(pane);
      try {
        pane.scrollTop = 240;
        fireEvent.scroll(pane);
        be.messages = [3, 4, 5, 6].map(line);
        act(() => fire("session:resync", {}));
        await within(pane).findByText("Entry 6");
        expect(within(pane).getByText("Entry 3").closest(".rl-msg")?.getBoundingClientRect().top).toBe(-40);
      } finally {
        box.mockRestore();
      }
    });

    it("follows a released halt when the next standing halt reuses its synthetic id", async () => {
      const halt = (reason: string, minute: number) => ({
        session_id: "s-drv", declared_by: "eyes", reason, declared_at: `2026-12-21T10:0${minute}:00Z`, wake_at: null,
      });
      be.messages = [1, 2, 4, 6].map((id) => ({ ...msg(id, "driver", "text", "Entry " + id), created_at: `2026-12-21T10:0${id}:00Z` }));
      be.halts = [halt("First stop", 3)];
      renderRelay();
      const pane = await view().findByLabelText("Chat with this Driver");
      await within(pane).findByText("First stop");
      const box = chatLayout(pane);
      try {
        pane.scrollTop = 240;
        fireEvent.scroll(pane);
        be.halts = [halt("Next stop", 5)];
        act(() => fire("session:awaiting_user", { session_id: "s-drv" }));
        await within(pane).findByText("Next stop");
        expect(within(pane).getByText("First stop").closest(".rl-msg")?.getBoundingClientRect().top).toBe(-40);
      } finally {
        box.mockRestore();
      }
    });

    it("holds the middle message when the first leaves the chat", async () => {
      const line = (id: number) => msg(id, "driver", "text", "Entry " + id);
      be.messages = [1, 2, 3, 4, 5, 6].map(line);
      renderRelay();
      await view().findByText("Entry 3");
      const pane = view().getByLabelText("Chat with this Driver");
      const box = chatLayout(pane);
      try {
        pane.scrollTop = 240;
        fireEvent.scroll(pane);
        be.messages = [2, 3, 4, 5, 6, 7].map(line);
        act(() => fire("session:resync", {}));
        await view().findByText("Entry 7");
        expect(pane.scrollTop).toBe(140);
        // A change of the first row alone also moves what is being read.
        be.messages = [3, 4, 5, 6, 7].map(line);
        act(() => fire("session:resync", {}));
        await waitFor(() => expect(view().queryByText("Entry 2")).toBeNull());
        expect(pane.scrollTop).toBe(40);
        expect(view().getByText("Entry 3").closest(".rl-msg")?.getBoundingClientRect().top).toBe(-40);
      } finally {
        box.mockRestore();
      }
    });

    it("does not repeat a pending send through a resize, another section and another transcript", async () => {
      renderRelay();
      const original = await view().findByLabelText("Message this Driver");
      let finish = () => {};
      const sent = new Promise<void>((resolve) => (finish = resolve));
      const invokeBefore = mockInvoke.getMockImplementation()!;
      mockInvoke.mockImplementation((cmd, args) => cmd === "broadcast_message" ? sent : invokeBefore(cmd, args));
      fireEvent.change(original, { target: { value: "send once" } });
      fireEvent.submit(original.closest("form")!);
      resize(1000);
      fireEvent.submit(field().closest("form")!);
      go("Queue");
      go("Driver");
      fireEvent.submit(field().closest("form")!);
      resize(1440);
      fireEvent.click(view().getByRole("button", { name: "Everything" }));
      expect(field()).toBe(original);
      fireEvent.submit(field().closest("form")!);
      expect(calls("broadcast_message")).toHaveLength(1);
      await act(async () => finish());
      await waitFor(() => expect(field()).toHaveValue(""));
    });

  it("shows the user's recorded words and the Driver's prose, and nothing else of the channel", async () => {
    be.words = [{ message_id: 5, created_at: "2026-12-21T10:00:00Z", text: "Approve" }];
    be.messages = [
      // A gate answer's channel row can carry the command's output under the words.
      msg(5, "user", "text", "Approve\n\nexit 0 — the command's output"),
      msg(6, "user", "system_notice", "a host notice"),
      msg(7, "user", "text", "a plugin's message"),
      msg(8, "driver", "text", "On it."),
      msg(9, "hands", "text", "a peer's line"),
      msg(10, "driver", "tool_use", '{"name":"Bash"}'),
    ];
    renderRelay();
    const chat = await view().findByLabelText("Chat with this Driver");
    expect(await within(chat).findByText("On it.")).toBeInTheDocument();
    expect(within(chat).getByText("Approve")).toBeInTheDocument();
    expect(within(chat).queryByText(/the command's output/)).toBeNull();
    expect(within(chat).queryByText("a host notice")).toBeNull();
    expect(within(chat).queryByText("a plugin's message")).toBeNull();
    expect(within(chat).queryByText("a peer's line")).toBeNull();
    expect(within(chat).queryByText(/Bash/)).toBeNull();
    // rc3 D10: the slug is never shown as a byline.
    expect(within(chat).queryByText("driver")).toBeNull();
    // Nor is a model: what this chat reads does not tell of a change of it.
    expect(await within(chat).findByText("DRIVER")).toBeInTheDocument();
    expect(chat).not.toHaveTextContent("Model A");
  });

  it("never says that nothing was said when older lines were left out", async () => {
    be.older = true;
    renderRelay();
    const chat = within(await view().findByLabelText("Chat with this Driver"));
    expect(await chat.findByRole("button", { name: "Show earlier lines" })).toBeInTheDocument();
    expect(chat.queryByText(/^Nothing said/)).toBeNull();
    // The user's words from before the Driver's window stand above it, and
    // where that starts is said there.
    be.words = [{ message_id: 5, created_at: "2026-12-21T07:47:00Z", text: "Yes, delete it." }];
    be.messages = [msg(900, "driver", "text", "Installed.")];
    act(() => fire("session:resync", {}));
    const gap = await chat.findByRole("button", { name: "Show the Driver's lines before this" });
    expect(chat.queryByRole("button", { name: "Show earlier lines" })).toBeNull();
    const text = gap.closest(".rl-airchat")!.textContent!;
    const at = ["Yes, delete it.", "lines before this", "Installed."].map((t) => text.indexOf(t));
    expect(at).toEqual([...at].sort((a, b) => a - b));
    expect(at[0]).toBeGreaterThan(-1);
    // With everything read and nothing in it, it says so.
    [be.words, be.messages, be.older] = [[], [], false];
    act(() => fire("session:resync", {}));
    expect(await chat.findByText("Nothing said between you and this Driver yet.")).toBeInTheDocument();
  });

  it("reads earlier lines in place, and leaves the line the user reads where it stands", async () => {
    be.older = true;
    be.messages = [msg(900, "driver", "text", "Installed."), msg(901, "driver", "text", "Checked.")];
    be.earlier = [msg(8, "driver", "text", "The plan."), msg(9, "driver", "text", "The build.")];
    be.earlierFail = true;
    renderRelay();
    const pane = await view().findByLabelText("Chat with this Driver");
    const chat = within(pane);
    // Each line 100 high, one under the other.
    const box = vi.spyOn(HTMLElement.prototype, "getBoundingClientRect").mockImplementation(function (this: HTMLElement) {
      const top = this === pane ? 0 : [...pane.querySelectorAll(".rl-msg")].indexOf(this) * 100 - pane.scrollTop;
      return { top, bottom: top + 100, height: 100 } as DOMRect;
    });
    try {
      const show = await chat.findByRole("button", { name: "Show earlier lines" });
      pane.scrollTop = 40;
      fireEvent.click(show);
      // One that fails takes nothing of the chat, and can be asked again.
      expect(await chat.findByRole("alert")).toHaveTextContent("They could not be read. Show earlier lines");
      expect(chat.getByText("Installed.")).toBeInTheDocument();
      be.earlierFail = false;
      fireEvent.click(chat.getByRole("button", { name: "Show earlier lines" }));
      expect(await chat.findByText("The plan.")).toBeInTheDocument();
      const said = [...pane.querySelectorAll(".rl-bubble")].map((b) => b.textContent);
      expect(said).toEqual(["The plan.", "The build.", "Installed.", "Checked."]);
      expect(pane.scrollTop).toBe(240);
      expect(chat.queryByText(/arlier lines/)).toBeNull();
    } finally {
      box.mockRestore();
    }
    // What even the longest read leaves out is the whole session's.
    be.words = Array.from({ length: 1000 }, (_, i) => ({ message_id: i + 10, created_at: "2026-12-21T07:47:00Z", text: "yes" }));
    act(() => fire("session:resync", {}));
    expect(await chat.findByText(/^Earlier lines are in/)).toHaveTextContent("Earlier lines are in Everything.");
  });

  it("lets go of a halt when its refusal comes", async () => {
    const halt = haltCall(9, "Waiting for a peer.", { at: "2026-12-21T10:00:00Z" });
    be.messages = [halt];
    renderRelay();
    expect(await view().findByText("Waiting for a peer.")).toBeInTheDocument();
    const refusal = msg(10, "driver", "tool_result", '{"content":"refused","is_error":true,"tool_use_id":"t9"}');
    be.messages = [halt, refusal];
    act(() => fire("agent:messages:batch", [refusal]));
    await waitFor(() => expect(view().queryByText("Waiting for a peer.")).toBeNull());
  });

  it("has in Everything a burst of tools in one row, each call with its file, which opens over the page", async () => {
    // The transcript draws what fits, and jsdom has no sizes.
    const sizes = ["offsetWidth", "offsetHeight"].map((of) => vi.spyOn(HTMLElement.prototype, of as "offsetWidth", "get").mockReturnValue(600));
    try {
      const call = (id: number, name: string, input: unknown) => msg(id, "driver", "tool_use", JSON.stringify({ name, input, tool_use_id: `t-${id}` }));
      be.transcript = [msg(1, "driver", "text", "I read the two."), call(2, "Read", { file_path: "/repo/src/one.rs" }), call(3, "Read", { file_path: "/repo/src/two.rs" }), call(4, "Bash", { command: "ls" })];
      renderRelay();
      await view().findByLabelText("Message this Driver");
      fireEvent.click(view().getByRole("button", { name: "Everything" }));
      const all = within(await view().findByRole("region", { name: "The whole transcript" }));
      expect(all.queryByRole("button", { name: "View two.rs" })).toBeNull();
      fireEvent.click(await all.findByRole("button", { name: /3 tools/ }));
      fireEvent.click(await all.findByRole("button", { name: "View two.rs" }));
      expect(await screen.findByRole("dialog")).toHaveTextContent("two.rs");
      expect(view().getAllByRole("textbox", { name: "Message this Driver" })).toHaveLength(1);
    } finally {
      sizes.forEach((of) => of.mockRestore());
    }
  });

  it("gives the whole transcript the height it has, so that it scrolls itself", async () => {
    // jsdom has no layout: that each box up to the conversation hands its height on is what can be held here.
    const sheets = import.meta.glob("./{relay,project}.css", { query: "?raw", import: "default", eager: true }) as Record<string, string>;
    const style = document.head.appendChild(Object.assign(document.createElement("style"), { textContent: Object.values(sheets).join("\n") }));
    try {
      be.transcript = [msg(1, "driver", "text", "I read the two.")];
      renderRelay();
      await view().findByLabelText("Message this Driver");
      fireEvent.click(view().getByRole("button", { name: "Everything" }));
      const all = await view().findByRole("region", { name: "The whole transcript" });
      const scroller = all.querySelector(".overflow-y-auto")!;
      expect(scroller).toHaveClass("flex-1", "min-h-0");
      const above: Element[] = [];
      for (let el = scroller.parentElement!; !el.matches(".rl-project"); el = el.parentElement!) above.push(el);
      expect(above).toContain(all);
      expect(above).toContain(document.querySelector(".rl-conversation"));
      for (const el of above) {
        const { display, flexDirection, minHeight } = getComputedStyle(el);
        if (!el.matches(".rl-columns")) expect([el.className, display, flexDirection]).toEqual([el.className, "flex", "column"]);
        expect([el.className, parseFloat(minHeight)]).toEqual([el.className, 0]);
      }
    } finally {
      style.remove();
    }
  });

  it("keeps a draft per Driver across sections, projects and remounts, separate from the session composer", async () => {
    be.controllers.push({ session_id: "s-b", slugs: ["driver"], last: [] });
    be.projects = [project("alpha", "s-drv"), project("beta", "s-b")];
    localStorage.setItem("bothq:draft:s-drv", "session only");
    const router = renderRelay();
    const box = () => view().getByLabelText("Message this Driver");
    await view().findByLabelText("Message this Driver");
    expect(box()).toHaveValue("");
    fireEvent.change(box(), { target: { value: "  alpha draft" } });
    go("Standing");
    go("Driver");
    expect(box()).toHaveValue("  alpha draft");
    await act(() => router.navigate("/relay/projects/beta"));
    expect(box()).toHaveValue("");
    fireEvent.change(box(), { target: { value: "beta draft" } });
    cleanup();
    const again = renderRelay("/relay/projects/beta");
    expect(await view().findByLabelText("Message this Driver")).toHaveValue("beta draft");
    expect(localStorage.length).toBe(1);
    expect(sessionStorage.length).toBe(0);
    fireEvent.change(box(), { target: { value: "" } });
    expect(localStorage.length).toBe(1);
    await act(() => again.navigate("/relay/projects/alpha"));
    expect(box()).toHaveValue("  alpha draft");
    expect(localStorage.getItem("bothq:draft:s-drv")).toBe("session only");
    expect(calls("broadcast_message")).toHaveLength(0);
  });

  it("keeps a failed draft and locks a pending send across remounts", async () => {
    renderRelay();
    const box = await view().findByLabelText("Message this Driver");
    const original = mockInvoke.getMockImplementation()!;
    let finish = () => {};
    const sent = new Promise<void>((resolve) => (finish = resolve));
    mockInvoke.mockImplementation((cmd, args) =>
      cmd === "broadcast_message" ? calls(cmd).length === 1 ? Promise.reject("offline") : sent : original(cmd, args));
    fireEvent.change(box, { target: { value: "one copy" } });
    fireEvent.submit(box.closest("form")!);
    await view().findByText(/Not sent: .*offline/);
    expect(box).toHaveValue("one copy");
    expect(localStorage.length).toBe(0);
    fireEvent.submit(box.closest("form")!);
    go("Standing");
    go("Driver");
    const reopened = view().getByLabelText("Message this Driver");
    expect(reopened).toHaveAttribute("readonly");
    fireEvent.submit(reopened.closest("form")!);
    expect(calls("broadcast_message")).toHaveLength(2);
    await act(async () => finish());
    await waitFor(() => expect(reopened).toHaveValue(""));
    expect(localStorage.length).toBe(0);
  });

  it("returns a message to its Driver's draft even when its box closes during take-back", async () => {
    be.runtime = [turnOf("s-drv", 1)];
    be.slot = { text: "first", picks: [] };
    renderRelay();
    const back = await view().findByRole("button", { name: "Take it back" });
    fireEvent.change(view().getByLabelText("Message this Driver"), { target: { value: "second" } });
    fireEvent.click(back);
    go("Standing");
    await waitFor(() => expect(be.slot).toBeNull());
    expect(localStorage.getItem("bothq:draft:s-drv")).toBeNull();
    go("Driver");
    await waitFor(() => expect(view().getByLabelText("Message this Driver")).toHaveValue("first\n\nsecond"));
    expect(calls("unstage_user_response")).toHaveLength(1);
  });

  it("sends one message with broadcast_message and never answers a card with it", async () => {
    renderRelay();
    const box = await view().findByRole("textbox", { name: "Message this Driver" });
    fireEvent.change(box, { target: { value: "Where are we?" } });
    const send = view().getByRole("button", { name: "Send to Driver" });
    fireEvent.click(send);
    fireEvent.click(send);
    await waitFor(() => expect(calls("broadcast_message")).toHaveLength(1));
    expect(calls("broadcast_message")[0][1]).toEqual({ sessionId: "s-drv", text: "Where are we?" });
    expect(calls("send_user_response")).toHaveLength(0);
    expect(calls("resolve_choice")).toHaveLength(0);
    await waitFor(() => expect(box).toHaveValue(""));
  });

  it("sends a promptcode as its prompt on Enter, starts a line on Shift+Enter, and helps while it has the focus", async () => {
    renderRelay();
    const box = await view().findByRole("textbox", { name: "Message this Driver" });
    await waitFor(() => expect(calls("get_app_setting").some(([, a]) => (a as { key: string }).key === "promptcodes")).toBe(true));
    expect(view().queryByText(/Enter sends/)).toBeNull();
    fireEvent.focus(box);
    expect(view().getByText(/Enter sends, Shift\+Enter starts a new line/)).toBeInTheDocument();
    fireEvent.change(box, { target: { value: "/where" } });
    fireEvent.keyDown(box, { key: "Enter", shiftKey: true });
    fireEvent.keyDown(box, { key: "Enter", isComposing: true });
    expect(calls("broadcast_message")).toHaveLength(0);
    fireEvent.keyDown(box, { key: "Enter" });
    await waitFor(() => expect(calls("broadcast_message")).toHaveLength(1));
    expect(calls("broadcast_message")[0][1]).toEqual({ sessionId: "s-drv", text: "\n> Where are we?\n> Short.\n\n" });
    fireEvent.blur(box);
    expect(view().queryByText(/Enter sends/)).toBeNull();
  });

  it("keeps the help until a press that took the focus is over, so the chat does not move under its click", async () => {
    renderRelay();
    const box = await view().findByRole("textbox", { name: "Message this Driver" });
    fireEvent.focus(box);
    fireEvent.pointerDown(document.body);
    fireEvent.blur(box);
    expect(view().getByText(/Enter sends/)).toBeInTheDocument();
    fireEvent.pointerUp(document.body);
    // The click comes in this same task, with the chat still in place.
    expect(view().getByText(/Enter sends/)).toBeInTheDocument();
    await waitFor(() => expect(view().queryByText(/Enter sends/)).toBeNull());
  });

  it("stages a message while the Driver is working, shows it until it is delivered, and gives it back", async () => {
    be.runtime = [
      { session_id: "s-drv", activity: "busy", pause_detail: null, slot0_busy: true, slot1_busy: false, busy_slots: [0], slot0_health: null, slot1_health: null, attention: null },
    ];
    renderRelay();
    const box = await view().findByRole("textbox", { name: "Message this Driver" });
    await waitFor(() => expect(view().getByRole("status")).toHaveTextContent("This Driver is working. If you stage a message now, it waits until the turn ends, so it cuts nothing."));
    // The help beside the field uses the button's word.
    fireEvent.focus(box);
    expect(view().getByText(/^Enter stages, Shift\+Enter starts a new line/)).toBeInTheDocument();
    fireEvent.change(box, { target: { value: "Stop that." } });
    fireEvent.click(await view().findByRole("button", { name: "Stage" }));
    expect(await view().findByText("Staged: delivered when its turn ends.")).toBeInTheDocument();
    expect(be.slot).toEqual({ text: "Stop that.", picks: [] });
    expect(box).toHaveValue("");
    // The slot is full: the next words wait in the field, and nothing replaces it.
    fireEvent.change(box, { target: { value: "And then the docs." } });
    expect(view().getByRole("button", { name: "Stage" })).toBeDisabled();
    fireEvent.submit(box.closest("form")!);
    // Taken back, it stands before them.
    fireEvent.click(view().getByRole("button", { name: "Take it back" }));
    await waitFor(() => expect(box).toHaveValue("Stop that.\n\nAnd then the docs."));
    expect(be.slot).toBeNull();
    fireEvent.submit(box.closest("form")!);
    await view().findByText("Staged: delivered when its turn ends.");
    expect(calls("stage_user_response")).toHaveLength(2);
    // A failed send can merge the newer stage into a fresh slot.
    be.slot = { id: "merged", text: "first and second", picks: [] };
    act(() => fire("session:stage_merged", { session_id: "s-drv" }));
    await view().findByText("first and second");
    const reads = calls("get_staged_response").length;
    act(() => fire("session:stage_delivered", { session_id: "s-drv", id: "older" }));
    await waitFor(() => expect(calls("get_staged_response").length).toBe(reads + 1));
    expect(view().getByText("first and second")).toBeInTheDocument();
    // Delivered: the note goes, and what was typed since stays.
    fireEvent.change(box, { target: { value: "One more." } });
    be.slot = null;
    act(() => fire("session:stage_delivered", { session_id: "s-drv" }));
    await waitFor(() => expect(view().queryByText(/^Staged/)).toBeNull());
    expect(box).toHaveValue("One more.");
    expect(calls("broadcast_message")).toHaveLength(0);
  });

  it("stages a message beside an answer, and nothing over words unsent in the session's own box", async () => {
    be.runtime = [
      { session_id: "s-drv", activity: "busy", pause_detail: null, slot0_busy: true, slot1_busy: false, busy_slots: [0], slot0_health: null, slot1_health: null, attention: null },
    ];
    const answer = { choice_id: "c-s-drv", picked: "Yes" };
    be.slot = { text: "", picks: [answer] };
    const draft = "bothq:draft:s-drv";
    localStorage.setItem(draft, "half a thought");
    try {
      renderRelay();
      const box = await view().findByRole("textbox", { name: "Message this Driver" });
      expect(await view().findByText("Answer: “Yes” (take it back on its card)")).toBeInTheDocument();
      expect(view().queryByRole("button", { name: "Take it back" })).toBeNull();
      fireEvent.change(box, { target: { value: "And the docs." } });
      fireEvent.click(view().getByRole("button", { name: "Stage" }));
      expect(await view().findByText(/^Not staged: an unsent message stands in the session's own box/)).toBeInTheDocument();
      expect([box, localStorage.getItem(draft)]).toEqual([expect.objectContaining({ value: "And the docs." }), "half a thought"]);
      expect(calls("stage_user_response")).toHaveLength(0);
      localStorage.removeItem(draft);
      fireEvent.click(view().getByRole("button", { name: "Stage" }));
      fireEvent.click(await view().findByRole("button", { name: "Take it back" }));
      expect(calls("stage_user_response")[0]![1]).toEqual({
        sessionId: "s-drv",
        text: "And the docs.",
        picks: [answer],
        read: { held: { text: "", picks: [answer] } },
      });
      // The message comes back; the answer stays staged.
      await waitFor(() => expect(box).toHaveValue("And the docs."));
      expect(be.slot).toEqual({ text: "", picks: [answer] });
    } finally {
      localStorage.removeItem(draft);
    }
  });

  it("does not hand back a message that was delivered before the click", async () => {
    be.runtime = [
      { session_id: "s-drv", activity: "busy", pause_detail: null, slot0_busy: true, slot1_busy: false, busy_slots: [0], slot0_health: null, slot1_health: null, attention: null },
    ];
    be.slot = { text: "Stop that.", picks: [] };
    renderRelay();
    const back = await view().findByRole("button", { name: "Take it back" });
    be.slot = null;
    fireEvent.click(back);
    expect(await view().findByText("Not taken back: it was delivered already")).toBeInTheDocument();
    expect(view().getByRole("textbox", { name: "Message this Driver" })).toHaveValue("");
    expect(calls("unstage_user_response")).toHaveLength(0);
  });

  it("shows a Driver's halt in its chat as its closing words, and keeps them above the answer", async () => {
    const said = () => [...view().getByLabelText("Chat with this Driver").querySelectorAll(".rl-bubble")].map((e) => e.textContent);
    be.messages = [{ ...msg(9, "driver", "text", "Reading the plan."), created_at: "2026-12-21T09:55:00Z" }];
    be.halts = [{ session_id: "s-drv", declared_by: "driver", reason: "Two ways: **A** or B. Which?", declared_at: "2026-12-21T10:00:00Z", wake_at: null, at_rest: false, driver: null }];
    renderRelay();
    // Its call is not read yet: the halt stands where it was declared.
    expect(await view().findByText(/halted — your move ·/)).toBeInTheDocument();
    expect(said()).toEqual(["Reading the plan.", "Two ways: A or B. Which?"]);
    // Read, it is the same halt, once.
    be.messages = [
      ...be.messages,
      haltCall(10, "Not this one yet.", { at: "2026-12-21T09:59:00Z" }),
      haltCall(11, "Two ways: **A** or B. Which?", { at: "2026-12-21T10:00:00Z" }),
    ];
    act(() => fire("agent:messages:batch", be.messages.slice(1)));
    expect(await view().findByText(/· and 1 earlier halt$/)).toHaveTextContent(/halted — your move ·/);
    expect(said()).toEqual(["Reading the plan.", "Two ways: A or B. Which?"]);
    // The user answers: the halt ends, and what was answered stays readable.
    be.halts = [];
    be.words = [{ message_id: 12, created_at: "2026-12-21T10:03:00Z", text: "A." }];
    act(() => fire("session:halt_cleared", { session_id: "s-drv" }));
    act(() => fire("session:resync", {}));
    await waitFor(() => expect(said()).toEqual(["Reading the plan.", "Two ways: A or B. Which?", "A."]));
    expect(view().queryByText(/your move ·/)).toBeNull();
    // Its ring stops by itself: that asks nothing, and says nothing here.
    be.halts = [{ session_id: "s-drv", declared_by: "system", reason: "Everyone passed.", declared_at: "2026-12-21T10:05:00Z", wake_at: null, at_rest: true, driver: null }];
    act(() => fire("session:awaiting_user", { session_id: "s-drv" }));
    await view().findByText(/^This Driver is at rest/);
    expect(said()).toHaveLength(3);
  });

  it("keeps the reason of a halt another declared above the answer to it, and wherever the user has been since", async () => {
    const chat = () => view().getByLabelText("Chat with this Driver");
    const said = () => [...chat().querySelectorAll(".rl-bubble")].map((e) => e.textContent);
    be.messages = [{ ...msg(9, "driver", "text", "Reading the plan."), created_at: "2026-12-21T09:55:00Z" }];
    be.halts = [{ session_id: "s-drv", declared_by: "eyes", reason: "Which **branch**?", declared_at: "2026-12-21T10:00:00Z", wake_at: null, at_rest: false, driver: null }];
    renderRelay();
    expect(await view().findByText(/halted — your move ·/)).toBeInTheDocument();
    expect(said()).toEqual(["Reading the plan.", "Which branch?"]);
    be.halts = [];
    be.words = [{ message_id: 12, created_at: "2026-12-21T10:03:00Z", text: "This one." }];
    be.messages = [...be.messages, { ...msg(13, "driver", "text", "Taken."), created_at: "2026-12-21T10:04:00Z" }];
    act(() => fire("session:halt_cleared", { session_id: "s-drv" }));
    act(() => fire("session:resync", {}));
    const all = ["Reading the plan.", "Which branch?", "This one.", "Taken."];
    await waitFor(() => expect(said()).toEqual(all));
    expect(within(chat()).getByText(/EYES/).closest("small")).toHaveTextContent(/halted ·/);
    go("Standing");
    go("Driver");
    await waitFor(() => expect(said()).toEqual(all));
  });

  it("re-reads the chat when the Driver's session posts", async () => {
    renderRelay();
    await view().findByLabelText("Chat with this Driver");
    await waitFor(() => expect(calls("get_session_user_words").length).toBeGreaterThan(0));
    be.messages = [msg(11, "driver", "text", "CI is green.")];
    const reads = calls("get_driver_lines").length;
    // Neither another session's line nor this one's tool traffic changes it.
    act(() => fire("agent:messages:batch", [{ ...msg(9, "hands", "text", "theirs"), session_id: "s-other" }]));
    act(() => fire("agent:messages:batch", [msg(10, "driver", "tool_use", '{"name":"Bash"}')]));
    expect(calls("get_driver_lines")).toHaveLength(reads);
    act(() => fire("agent:messages:batch", be.messages));
    expect(await view().findByText("CI is green.")).toBeInTheDocument();
  });

  it("catches the user's own words up on a resync, with no message batch after it", async () => {
    renderRelay();
    await view().findByLabelText("Chat with this Driver");
    await waitFor(() => expect(handlers.has("session:resync")).toBe(true));
    // The batch carrying the user's message was lost; only the resync arrives.
    be.words = [{ message_id: 12, created_at: "2026-12-21T10:00:00Z", text: "Hold the push." }];
    be.messages = [msg(12, "user", "text", "Hold the push.")];
    act(() => fire("session:resync", {}));
    expect(await view().findByText("Hold the push.")).toBeInTheDocument();
  });

  it("opens the chat at its newest line, follows new ones, and leaves a reader who scrolled up where they are", async () => {
    let height = 5000;
    const full = vi.spyOn(HTMLElement.prototype, "scrollHeight", "get").mockImplementation(() => height);
    const seen = vi.spyOn(HTMLElement.prototype, "clientHeight", "get").mockReturnValue(400);
    const resized = new Map<Element, () => void>();
    vi.stubGlobal(
      "ResizeObserver",
      class {
        constructor(private readonly told: () => void) {}
        observe = (el: Element) => void resized.set(el, this.told);
        disconnect = () => {};
      },
    );
    try {
      be.messages = [msg(8, "driver", "text", "An hours-old line."), msg(9, "driver", "text", "The newest line.")];
      renderRelay();
      expect(await view().findByText("The newest line.")).toBeInTheDocument();
      const chat = view().getByLabelText("Chat with this Driver");
      expect(chat.scrollTop).toBe(5000);

      // At the end, a new line is followed.
      height = 5200;
      be.messages = [...be.messages, msg(10, "driver", "text", "One more.")];
      act(() => fire("session:resync", {}));
      expect(await view().findByText("One more.")).toBeInTheDocument();
      expect(chat.scrollTop).toBe(5200);

      // Reading earlier lines, the user is not pulled back down, and has a way
      // back that stands there only as long.
      const back = () => view().queryByRole("button", { name: "↓ Jump to latest" });
      expect(back()).toBeNull();
      chat.scrollTop = 120;
      fireEvent.scroll(chat);
      // Beside the lines, not over them.
      expect(chat).not.toContainElement(back());
      fireEvent.click(back()!);
      expect(chat.scrollTop).toBe(5200);
      expect(back()).toBeNull();
      chat.scrollTop = 120;
      fireEvent.scroll(chat);
      height = 5400;
      be.messages = [...be.messages, msg(11, "driver", "text", "And another.")];
      act(() => fire("session:resync", {}));
      expect(await view().findByText("And another.")).toBeInTheDocument();
      expect(chat.scrollTop).toBe(120);
      expect(back()).toBeInTheDocument();

      // Back at the end, it follows again.
      chat.scrollTop = 5000;
      fireEvent.scroll(chat);
      expect(back()).toBeNull();
      height = 5600;
      be.messages = [...be.messages, msg(12, "driver", "text", "The last one.")];
      act(() => fire("session:resync", {}));
      expect(await view().findByText("The last one.")).toBeInTheDocument();
      expect(chat.scrollTop).toBe(5600);

      // What takes of its own height leaves it at the end.
      height = 5700;
      resized.get(chat)!();
      expect(chat.scrollTop).toBe(5700);
    } finally {
      vi.unstubAllGlobals();
      full.mockRestore();
      seen.mockRestore();
    }
  });
});

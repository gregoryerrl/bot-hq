import { act, cleanup, fireEvent, screen, waitFor, within } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";
import type { WatchView } from "../lib/bindings";
import { watchSentence } from "./RadioWatches";
import { be, calls, doc, fire, forYouDoc, laidOut, mockInvoke, go, paused, project, ready, renderRelay, session, tray, turnOf, view, watch } from "./relayHarness";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn() }));
vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn() }));
vi.mock("@tauri-apps/plugin-notification", () => ({
  isPermissionGranted: vi.fn(async () => true),
  requestPermission: vi.fn(async () => "granted"),
  sendNotification: vi.fn(),
}));

describe("a Driver's Log and Control", () => {
  /** A session under the Driver, which has a Close: the Driver itself has none. */
  const openWorker = async () => fireEvent.click(await view().findByRole("button", { name: /fix the parser #7/, expanded: false }));

  /** Moves the mouse further than a hand that only clicks. */
  let mouseAt = 100;
  const moveMouse = () => {
    fireEvent.mouseMove(window, { clientX: 300, clientY: (mouseAt += 50) });
    fireEvent.mouseMove(window, { clientX: 300, clientY: (mouseAt += 50) });
  };
  const click = (el: HTMLElement, detail = 1) => fireEvent.click(el, { detail, clientX: 300, clientY: mouseAt });
  /** What a click of the mouse sets off after itself has run. */
  const settled = () => act(() => new Promise((r) => setTimeout(r)));

  it("pauses no session by the click that opened its row", async () => {
    renderRelay();
    await ready();
    go("Control");
    const under = within(await view().findByRole("region", { name: "Sessions here" }));
    moveMouse();
    const row = under.getByRole("button", { name: /fix the parser #7/ });
    click(row);
    const pause = () => under.getByRole("button", { name: "Pause" });
    click(pause());
    expect(under.getByText("Move the mouse first")).toBeInTheDocument();
    // Closing it moves what stands above, the Driver's own Pause with it.
    click(row);
    await settled();
    click(view().getByRole("button", { name: "Pause" }));
    expect(calls("cancel_session_turn")).toHaveLength(0);
    click(row);
    moveMouse();
    click(pause());
    await waitFor(() => expect(calls("cancel_session_turn")).toEqual([["cancel_session_turn", { sessionId: "s-1" }]]));
  });

  it("takes no still click on Done or Pause once what stands above the panes has changed", async () => {
    laidOut();
    be.forYou = [forYouDoc(9, "s-1", "deploy-command")];
    renderRelay();
    await ready();
    const headChanges = async (fails: boolean) => {
      be.controllersFail = fails;
      act(() => fire("session:created", { session_id: "s-1" }));
      await waitFor(() => expect(view().queryAllByText(/can be short or old/)).toHaveLength(fails ? 1 : 0), { timeout: 4000 });
    };
    go("Documents");
    await settled();
    moveMouse();
    const done = () => view().getByRole("button", { name: "Done: deploy-command" });
    expect(done()).not.toHaveClass("rl-unaimed");
    await headChanges(true);
    click(done());
    await settled();
    expect(calls("set_action_item_done")).toHaveLength(0);
    go("Control");
    await settled();
    moveMouse();
    await headChanges(false);
    click(view().getByRole("button", { name: "Pause" }));
    expect(calls("cancel_session_turn")).toHaveLength(0);
  }, 10_000);

  it("shows a session whose controls open from its name on", async () => {
    // Its row stands 900 px down the pane.
    const box = vi.spyOn(HTMLElement.prototype, "getBoundingClientRect").mockImplementation(function (this: HTMLElement) {
      const pane = this.closest(".rl-rscroll");
      return { top: this.matches(".rl-rcard") ? 1000 - (pane?.scrollTop ?? 0) : 100 } as DOMRect;
    });
    try {
      renderRelay();
      await ready();
      go("Control");
      const row = await view().findByRole("button", { name: /fix the parser #7/, expanded: false });
      fireEvent.click(row);
      expect(row.closest(".rl-rscroll")!.scrollTop).toBe(900);
    } finally {
      box.mockRestore();
    }
  });

  it("reads just the log of the project that is open, even with identical list revisions", async () => {
    be.controllers.push({ session_id: "s-b", slugs: ["driver"], last: [] });
    be.docs = [doc("driver-log", "first"), doc("plan", "never open")];
    be.workerDocs = [{ ...doc("driver-log", "other"), session_id: "s-b" }];
    be.projects = [project("alpha", "s-drv"), project("beta", "s-b")];
    const router = renderRelay();
    await ready();
    go("Log");
    await view().findByText("first");
    await act(() => router.navigate("/relay/projects/beta/log"));
    expect(view().queryByText("first")).toBeNull();
    await view().findByText("other");
    expect(mockInvoke.mock.calls.filter(([cmd]) => cmd === "session_doc_read")).toEqual([
      ["session_doc_read", { sessionId: "s-drv", slug: "driver-log" }],
      ["session_doc_read", { sessionId: "s-b", slug: "driver-log" }],
    ]);
  });

  it("shows the Driver's driver-log document with its Markdown drawn, and no other document", async () => {
    be.docs = [doc("driver-log", "## Day 2\n- 02:10 **started** slice 2\n- 02:20 plan written"), doc("plan", "not the log")];
    renderRelay();
    await ready();
    go("Log");
    const log = await view().findByRole("region", { name: "driver-log" });
    expect(within(log).getByRole("heading", { name: "Day 2" })).toBeInTheDocument();
    expect(within(log).getAllByRole("listitem")[0]).toHaveTextContent(/^02:10 started slice 2$/);
    expect(view().queryByText("not the log")).not.toBeInTheDocument();
    // How old it is stands outside of what scrolls.
    const age = view().getByText(/^Last written/);
    expect(age).toHaveTextContent(/^Last written .*ago$/);
    expect(age.closest(".rl-rscroll")).toBeNull();
  });

  it("draws only the newest part of a very long log, with the way to all of it", async () => {
    be.docs = [doc("driver-log", `the first entry\n\n${"a line of an entry\n\n".repeat(4000)}the last entry`)];
    renderRelay();
    await ready();
    go("Log");
    const log = within(await view().findByRole("region", { name: "driver-log" }));
    expect(log.getByText("the last entry")).toBeInTheDocument();
    expect(log.queryByText("the first entry")).toBeNull();
    expect(log.getByRole("link", { name: "the whole document" })).toHaveAttribute(
      "href",
      "/relay/sessions/s-drv?doc=driver-log",
    );
  });

  it("says a Driver keeps no log rather than drawing an empty one", async () => {
    renderRelay();
    await ready();
    go("Log");
    expect(await view().findByText(/This Driver keeps no/)).toBeInTheDocument();
  });

  it("pauses with the classic Stop and resumes with the classic Resume", async () => {
    renderRelay();
    await ready();
    go("Control");
    fireEvent.click(await view().findByRole("button", { name: "Pause" }));
    await waitFor(() => expect(calls("cancel_session_turn")).toEqual([["cancel_session_turn", { sessionId: "s-drv" }]]));
    expect(calls("resume_session")).toHaveLength(0);
  });

  it("offers Resume on a paused Driver", async () => {
    be.runtime = paused();
    renderRelay();
    await ready();
    go("Control");
    fireEvent.click(await view().findByRole("button", { name: "Resume" }));
    await waitFor(() => expect(calls("resume_session")).toEqual([["resume_session", { sessionId: "s-drv" }]]));
    expect(view().queryByRole("button", { name: "Pause" })).not.toBeInTheDocument();
  });

  it("closes only after a confirmation that names the uncommitted files, as the classic Close", async () => {
    be.dirty = 2;
    renderRelay();
    await ready();
    go("Control");
    await openWorker();
    fireEvent.click(await view().findByRole("button", { name: "Close…" }));
    const ask = await view().findByRole("alertdialog", { name: "Close the session “fix the parser #7”" });
    expect(ask).toHaveTextContent("2 uncommitted files are kept in its worktree, not committed.");
    expect(calls("close_session")).toHaveLength(0);
    fireEvent.click(within(ask).getByRole("button", { name: "Keep it open" }));
    expect(calls("close_session")).toHaveLength(0);
    fireEvent.click(view().getByRole("button", { name: "Close…" }));
    fireEvent.click(within(await view().findByRole("alertdialog")).getByRole("button", { name: "Close it" }));
    await waitFor(() => expect(calls("close_session")).toEqual([["close_session", { sessionId: "s-1", archive: true }]]));
  });

  it("names what a close keeps and deletes, every file of it, and deletes the kept files only by the second button", async () => {
    const logs = Array.from({ length: 30 }, (_, i) => ({ name: `run-${i}.log`, size: "1.0 KB" }));
    be.worktree = {
      kept_whole: null,
      files: [{ name: "REPORT.md", size: "12 bytes" }, ...logs],
      build: [{ name: "target/", size: "3.0 GB" }],
      digest: "d1",
    };
    renderRelay();
    await ready();
    go("Control");
    await openWorker();
    fireEvent.click(await view().findByRole("button", { name: "Close…" }));
    let ask = within(await view().findByRole("alertdialog"));
    expect(ask.getByText("Kept in its worktree:")).toBeInTheDocument();
    expect(ask.getByText("Deleted as build output:")).toBeInTheDocument();
    expect(ask.getAllByRole("listitem").map((li) => li.textContent)).toEqual([
      "REPORT.md (12 bytes)",
      ...logs.map((f) => `${f.name} (1.0 KB)`),
      "target/ (3.0 GB)",
    ]);
    fireEvent.click(ask.getByRole("button", { name: "Close it" }));
    await waitFor(() => expect(calls("close_session")).toEqual([["close_session", { sessionId: "s-1", archive: true }]]));
    await waitFor(() => expect(view().queryByRole("alertdialog")).toBeNull());
    fireEvent.click(view().getByRole("button", { name: "Close…" }));
    ask = within(await view().findByRole("alertdialog"));
    fireEvent.click(ask.getByRole("button", { name: "Close and delete these too" }));
    await waitFor(() =>
      expect(calls("close_session")[1]).toEqual(["close_session", { sessionId: "s-1", archive: true, deleteShown: "d1" }]),
    );
  });

  it("asks again with the new list when the files changed since they were shown", async () => {
    const list = (name: string, digest: string) => ({ kept_whole: null, files: [{ name, size: "12 bytes" }], build: [], digest });
    be.worktree = list("REPORT.md", "d1");
    be.changed = { has_repo: true, dirty_count: 0, worktree: list("late.log", "d2") };
    renderRelay();
    await ready();
    go("Control");
    await openWorker();
    fireEvent.click(await view().findByRole("button", { name: "Close…" }));
    const first = await view().findByRole("button", { name: "Close and delete these too" });
    first.focus();
    fireEvent.click(first);
    expect(await view().findByText("late.log (12 bytes)")).toBeInTheDocument();
    const ask = within(view().getByRole("alertdialog"));
    // The focus does not stay on the button: a second Return would confirm a list nobody has read.
    expect(ask.getByRole("button", { name: "Close and delete these too" })).not.toHaveFocus();
    expect(ask.getByText(/have changed since they were listed here\. Nothing was deleted, and the session is still open\./)).toBeInTheDocument();
    expect(ask.queryByText("REPORT.md (12 bytes)")).toBeNull();
    be.changed = null;
    await waitFor(() => expect(ask.getByRole("button", { name: "Close and delete these too" })).toBeEnabled());
    fireEvent.click(ask.getByRole("button", { name: "Close and delete these too" }));
    await waitFor(() => expect(calls("close_session").map(([, args]) => (args as { deleteShown: string }).deleteShown)).toEqual(["d1", "d2"]));
    await waitFor(() => expect(view().queryByRole("alertdialog")).toBeNull());
  });

  it("offers no second button when a close has no file of somebody's to delete", async () => {
    for (const [seen, uncommitted, says] of [
      [{ kept_whole: null, files: [], build: [{ name: "dist/", size: "1.0 MB" }], digest: "d1" }, 0, "Deleted with its worktree, as build output:"],
      [{ kept_whole: "it is locked", files: [], build: [], digest: "" }, 0, "Its worktree is kept whole: it is locked."],
      [{ kept_whole: "1 uncommitted change", files: [], build: [], digest: "" }, 1, "1 uncommitted file is kept in its worktree, not committed."],
    ] as const) {
      be.worktree = seen;
      be.dirty = uncommitted;
      renderRelay();
      await ready();
      go("Control");
      await openWorker();
      fireEvent.click(await view().findByRole("button", { name: "Close…" }));
      const ask = await view().findByRole("alertdialog");
      expect(ask).toHaveTextContent(says);
      expect(ask.textContent?.match(/kept/g) ?? []).toHaveLength(says.includes("kept") ? 1 : 0);
      expect(within(ask).queryByRole("button", { name: "Close and delete these too" })).toBeNull();
      cleanup();
    }
  });

  it("pauses a session of the project, one opened at a time, and never the Driver for it", async () => {
    renderRelay();
    await ready();
    go("Control");
    const under = within(await view().findByRole("region", { name: "Sessions here" }));
    expect(under.queryByRole("button", { name: "Pause" })).toBeNull();
    expect(under.queryByText(/alpha driver|beta chore/)).toBeNull();
    fireEvent.click(under.getByRole("button", { name: /fix the parser #7/ }));
    fireEvent.click(await under.findByRole("button", { name: "Pause" }));
    await waitFor(() => expect(calls("cancel_session_turn")).toEqual([["cancel_session_turn", { sessionId: "s-1" }]]));
    fireEvent.click(under.getByRole("button", { name: "Close…" }));
    fireEvent.click(within(await under.findByRole("alertdialog", { name: "Close the session “fix the parser #7”" })).getByRole("button", { name: "Close it" }));
    await waitFor(() => expect(calls("close_session")).toEqual([["close_session", { sessionId: "s-1", archive: true }]]));
  });

  it("lets Close's question wait from when it comes, though the mouse moved while it was read", async () => {
    let answer = (_: { dirty_count: number }) => {};
    const others = mockInvoke.getMockImplementation()!;
    mockInvoke.mockImplementation((command, args) =>
      command === "check_session_dirty" ? new Promise((r) => (answer = r)) : others(command, args),
    );
    renderRelay();
    await ready();
    go("Control");
    const under = within(await view().findByRole("region", { name: "Sessions here" }));
    fireEvent.click(under.getByRole("button", { name: /fix the parser #7/ }));
    fireEvent.click(await under.findByRole("button", { name: "Close…" }));
    fireEvent.mouseMove(window, { clientX: 10, clientY: 10 });
    fireEvent.mouseMove(window, { clientX: 200, clientY: 40 });
    await act(async () => answer({ dirty_count: 0 }));
    const close = within(await under.findByRole("alertdialog")).getByRole("button", { name: "Close it" });
    fireEvent.click(close, { detail: 1 });
    expect(calls("close_session")).toHaveLength(0);
    fireEvent.mouseMove(window, { clientX: 200, clientY: 40 });
    fireEvent.mouseMove(window, { clientX: 200, clientY: 90 });
    fireEvent.click(close, { detail: 1 });
    await waitFor(() => expect(calls("close_session")).toHaveLength(1));
  });

  it("lets the question with a new list wait again, though the mouse moved before it came", async () => {
    const list = (name: string, digest: string) => ({
      has_repo: true,
      dirty_count: 0,
      worktree: { kept_whole: null, files: [{ name, size: "12 bytes" }], build: [], digest },
    });
    let answer = (_: unknown) => {};
    const others = mockInvoke.getMockImplementation()!;
    mockInvoke.mockImplementation((command, args) =>
      command === "check_session_dirty"
        ? Promise.resolve(list("REPORT.md", "d1"))
        : command === "close_session"
          ? new Promise((r) => (answer = r))
          : others(command, args),
    );
    const words = () => calls("close_session").map(([, args]) => (args as { deleteShown?: string }).deleteShown);
    const move = (y: number) => {
      fireEvent.mouseMove(window, { clientX: 200, clientY: 10 });
      fireEvent.mouseMove(window, { clientX: 200, clientY: y });
    };
    renderRelay();
    await ready();
    go("Control");
    await openWorker();
    fireEvent.click(await view().findByRole("button", { name: "Close…" }));
    const both = () => within(view().getByRole("alertdialog")).getByRole("button", { name: "Close and delete these too" });
    await view().findByText("REPORT.md (12 bytes)");
    fireEvent.click(both(), { detail: 1 });
    expect(words()).toEqual([]);
    move(40);
    fireEvent.click(both(), { detail: 1 });
    expect(words()).toEqual(["d1"]);
    // The wait that this click began is over before the answer comes.
    await act(() => new Promise((r) => setTimeout(r)));
    move(90);
    await act(async () => answer(list("late.log", "d2")));
    await waitFor(() => expect(both()).toBeEnabled());
    expect(view().getByText("late.log (12 bytes)")).toBeInTheDocument();
    fireEvent.click(both(), { detail: 1 });
    expect(words()).toEqual(["d1"]);
    move(140);
    fireEvent.click(both(), { detail: 1 });
    expect(words()).toEqual(["d1", "d2"]);
    await act(async () => answer(null));
  });

  it("says in how many work items its sessions stand and what Close does, and colours only what is worked", async () => {
    be.created = [session("s-new", "review the parser #7", "reading")];
    be.projectOfNew = Promise.resolve({ project: "alpha", provenance: "explicit" });
    be.tasks = [{ id: 30, number: 3, title: "sort the shelf", status: "running", hold: false, archived_at: null, run: { sight: "working", asking: null, last_line: "sorting" } }];
    be.runtime = [turnOf("s-new", 30)];
    renderRelay();
    await ready();
    go("Control");
    const under = within(await view().findByRole("region", { name: "Sessions here" }));
    expect(await under.findByRole("heading", { name: "Sessions here · 2 in 1 work item" })).toBeInTheDocument();
    expect(await under.findByText("1 planner task stands here too, not counted: it is controlled on its own page.")).toBeInTheDocument();
    const reason = (title: RegExp) => under.getByRole("button", { name: title }).querySelector("span");
    expect(reason(/review the parser/)).toHaveClass("rl-live", "rl-clamp2");
    expect(reason(/fix the parser/)).not.toHaveClass("rl-live");
    await openWorker();
    expect(view().getByText(/^Close… asks first\. It stops the runtime and archives the session;/)).toBeInTheDocument();
  });

  it.each([
    ["of the turn that runs", 30, "20m ago · reading", true],
    ["from before the turn that runs", 10, "20m ago · before this turn: reading", false],
    ["of no turn that runs", null, "20m ago · reading", false],
  ])("says how old a worked session's line is, in Standing and in Control: %s", async (_, minutes, words, live) => {
    be.created = [session("s-new", "review the reader", "reading")];
    be.projectOfNew = Promise.resolve({ project: "alpha", provenance: "explicit" });
    be.runtime = minutes === null ? [] : [turnOf("s-new", minutes)];
    renderRelay();
    await ready();
    go("Standing");
    const line = async () => (await view().findByRole("button", { name: /review the reader/ })).querySelector("span")!;
    await waitFor(async () => expect((await line()).textContent).toBe(words));
    expect((await line()).classList.contains("rl-live")).toBe(live);
    go("Control");
    expect((await line()).textContent).toBe(words);
    expect((await line()).classList.contains("rl-live")).toBe(live);
  });

  it.each([
    ["Parked", { held: false, session_id: "s-drv", slug: "driver", cannot_be_woken: null }, " · its Driver's move"],
    ["Your move", null, ""],
  ])("says how old each halt is, the newest first, in Standing and in Control: %s", async (region, driver, whose) => {
    be.cardless = true;
    be.created = [session("s-new", "review the reader", "reading")];
    be.projectOfNew = Promise.resolve({ project: "alpha", provenance: "explicit" });
    const halt = (session_id: string, reason: string, minutes: number) => ({
      session_id,
      declared_by: "hands",
      reason,
      declared_at: new Date(Date.now() - minutes * 60_000).toISOString(),
      wake_at: null,
      at_rest: false,
      driver,
    });
    // The older halt is that of the session listed first.
    be.halts = [halt("s-1", "The parser is built.", 42), halt("s-new", "The reader is read.", 3)];
    renderRelay();
    await ready();
    const rows = (within_: HTMLElement) => [...within_.querySelectorAll(".rl-rcard > span")].map((s) => s.textContent);
    const told = [`halted 3m ago${whose} — The reader is read.`, `halted 42m ago${whose} — The parser is built.`];
    go("Standing");
    const parked = await view().findByRole("region", { name: region });
    await waitFor(() => expect(rows(parked)).toEqual(told));
    go("Control");
    expect(rows(await view().findByRole("region", { name: "Sessions here" }))).toEqual(told);
  });

  it("tells the newer halt of two sessions on one work item, in Standing as in Control", async () => {
    be.cardless = true;
    be.created = [session("s-new", "review the parser #7", "reading")];
    be.projectOfNew = Promise.resolve({ project: "alpha", provenance: "explicit" });
    const halt = (session_id: string, reason: string, minutes: number) => ({
      session_id,
      declared_by: "hands",
      reason,
      declared_at: new Date(Date.now() - minutes * 60_000).toISOString(),
      wake_at: null,
      at_rest: false,
      driver: { held: false, session_id: "s-drv", slug: "driver", cannot_be_woken: null },
    });
    be.halts = [halt("s-1", "The parser is built.", 42), halt("s-new", "The parser is read.", 3)];
    renderRelay();
    await ready();
    const told = "review the parser #7halted 3m ago · its Driver's move — The parser is read.";
    go("Standing");
    const parked = await view().findByRole("region", { name: "Parked" });
    await waitFor(() => expect([...parked.querySelectorAll(".rl-rcard")].map((r) => r.textContent)).toEqual([told]));
    go("Control");
    const here = await view().findByRole("region", { name: "Sessions here" });
    expect(here.querySelector(".rl-rcard")?.textContent).toBe(told);
  });

  it("says what a halt that wakes by itself waits for, in Standing and in Control", async () => {
    be.cardless = true;
    be.halts = [{
      session_id: "s-1",
      declared_by: "hands",
      reason: "The build runs.",
      declared_at: new Date(Date.now() - 3 * 60_000).toISOString(),
      wake_at: new Date(Date.now() + 30 * 60_000).toISOString(),
      at_rest: false,
      driver: null,
    }];
    renderRelay();
    await ready();
    const told = /^halted 3m ago, .*wake.* — The build runs\.$/;
    go("Standing");
    const parked = await view().findByRole("region", { name: "Parked" });
    await waitFor(() => expect(parked.querySelector(".rl-rcard > span")?.textContent).toMatch(told));
    go("Control");
    const here = await view().findByRole("region", { name: "Sessions here" });
    expect(here.querySelector(".rl-rcard > span")?.textContent).toMatch(told);
  });

  it("controls the sessions that belong to no project too", async () => {
    be.pending = [tray("s-b", "choice", "Which colour?")];
    be.projects = [project("alpha", "s-drv")];
    renderRelay("/relay/unassigned/control");
    fireEvent.click(await view().findByRole("button", { name: /beta chore/ }));
    fireEvent.click(await view().findByRole("button", { name: "Pause" }));
    await waitFor(() => expect(calls("cancel_session_turn")).toEqual([["cancel_session_turn", { sessionId: "s-b" }]]));
  });

  it("shows an approved run that waits for its window, and takes it back only after asking", async () => {
    const run = (session_id: string, command_text: string) => ({
      ...tray(session_id, "approval", "Run it?"),
      status: "answered",
      scheduled: true,
      command_text,
      run_not_before: new Date(Date.now() + 30 * 60_000).toISOString(),
      run_not_after: new Date(Date.now() + 60 * 60_000).toISOString(),
    });
    be.scheduled = [run("s-1", "deploy the worker"), run("s-drv", "deploy the driver"), run("s-b", "deploy elsewhere")];
    renderRelay();
    await ready();
    go("Control");
    const row = (await view().findByText("deploy the worker")).closest<HTMLElement>("[data-testid=scheduled-runs]")!;
    expect(view().getByText("deploy the driver")).toBeInTheDocument();
    expect(view().queryByText("deploy elsewhere")).toBeNull();
    fireEvent.click(within(row).getByRole("button", { name: /Cancel/ }));
    const ask = await screen.findByRole("dialog", { name: "Cancel this scheduled run?" });
    expect(calls("cancel_scheduled_gate")).toHaveLength(0);
    be.scheduled = be.scheduled.slice(1);
    fireEvent.click(within(ask).getByRole("button", { name: "Cancel run" }));
    await waitFor(() => expect(calls("cancel_scheduled_gate")).toEqual([["cancel_scheduled_gate", { choiceId: "c-s-1" }]]));
    await waitFor(() => expect(view().queryByText("deploy the worker")).toBeNull());
  });

  it("links to its Driver's handoff document and has a context line per Driver participant only", async () => {
    be.docs = [doc("handoff-driver", "standing: slice 2"), doc("handoff-eyes", "the reviewer's own")];
    renderRelay();
    await ready();
    go("Control");
    expect(await view().findByRole("link", { name: "handoff-driver" })).toHaveAttribute(
      "href",
      "/relay/sessions/s-drv?doc=handoff-driver",
    );
    expect(view().queryByText("standing: slice 2")).not.toBeInTheDocument();
    expect(mockInvoke).not.toHaveBeenCalledWith("session_doc_read", expect.anything());
    expect(view().queryByRole("link", { name: "handoff-eyes" })).not.toBeInTheDocument();
    const ctx = await view().findByRole("region", { name: "Context" });
    await waitFor(() => expect(within(ctx).getByText(/no reading yet: one is taken when a turn ends/)).toBeInTheDocument());
    expect(within(ctx).queryByText(/EYES/)).not.toBeInTheDocument();
  });

  it("leads Control with context, names its denominator and dates a live event on receipt", async () => {
    renderRelay();
    fireEvent.click(await view().findByRole("tab", { name: "Control" }));
    const ctx = await view().findByRole("region", { name: "Context" });
    const sessions = view().getByRole("region", { name: "Sessions here" });
    expect(ctx.compareDocumentPosition(sessions) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
    const before = Date.now();
    act(() => fire("session:agent_context", {
      session_id: "s-drv", agent: "driver", used_tokens: 95, context_window: 200, compacts_at: 100,
    }));
    expect(ctx).toHaveTextContent("95% of the way to its compaction");
    expect(ctx).toHaveTextContent(/received/i);
    expect(ctx.querySelector(".rl-skin .text-error")).toHaveTextContent("95%");
    const at = Date.parse(ctx.querySelector("time")!.dateTime);
    expect(at).toBeGreaterThanOrEqual(before);
    expect(at).toBeLessThanOrEqual(Date.now());
    go("Driver");
    expect(view().queryByText("95%")).toBeNull();
  });

  it("shows the last context reading on record while no turn has ended since bot-hq started", async () => {
    const reading = (used: number | null, verdict: string, created_at: string) => ({
      model: "m", used_tokens: used, reported_window: 1_000_000, verdict, created_at,
    });
    be.readings = [reading(100_000, "usable", "2026-12-21T08:00:00Z"), reading(420_000, "usable", "2026-12-21T09:00:00Z")];
    renderRelay();
    await ready();
    go("Control");
    const ctx = await view().findByRole("region", { name: "Context" });
    await waitFor(() => expect(ctx).toHaveTextContent(/42% of its context window.*Dec 21/));
    cleanup();

    // The same measure as the live meter where the compaction point is known.
    be.readings = [{ ...reading(330_000, "usable", "2026-12-21T09:00:00Z"), compacts_at: 367_000 }];
    renderRelay();
    await ready();
    go("Control");
    const near = await view().findByRole("region", { name: "Context" });
    await waitFor(() => expect(near).toHaveTextContent(/89% of the way to its compaction.*Dec 21/));
    cleanup();

    be.readings = [reading(null, "no_usage", "2026-12-21T09:00:00Z")];
    renderRelay();
    await ready();
    go("Control");
    expect(await view().findByText(/gave no usable reading/)).toBeInTheDocument();
  });

  it("opens a long log at its newest end, and leaves the user's scroll be on a refresh", async () => {
    be.docs = [doc("driver-log", "oldest\n…\nnewest")];
    const height = vi.spyOn(HTMLElement.prototype, "scrollHeight", "get").mockReturnValue(5000);
    try {
      renderRelay();
      await ready();
      go("Log");
      await view().findByRole("region", { name: "driver-log" });
      const pane = view().getByTestId("radio-log");
      expect(pane.scrollTop).toBe(5000);
      pane.scrollTop = 120;
      be.docs = [doc("driver-log", "oldest\n…\nnewest\nnewer still")];
      act(() => fire("session:doc_changed", { session_id: "s-drv" }));
      await waitFor(() => expect(view().getByRole("region", { name: "driver-log" })).toHaveTextContent("newer still"));
      expect(pane.scrollTop).toBe(120);
    } finally {
      height.mockRestore();
    }
  });
});

describe("the radio's Watches", () => {
  const openWatches = async () => {
    renderRelay();
    await ready();
    go("Watches");
  };

  it("shows an event watch and a condition watch as stored", async () => {
    be.watches = [
      watch({ request_id: "cards", targets: ["s-1", "native:alpha"], kinds: ["decision_pending"], pending_since: 42, pending_kind: "decision_pending" }),
      watch({
        request_id: "ci",
        condition: '{"kind":"ci_run","run_id":7}',
        every_secs: 60,
        deadline: "2026-12-22T06:00:00Z",
        next_check_at: "2026-12-22T05:01:00Z",
        probe_errors: 2,
      }),
      watch({
        request_id: "blind",
        condition: '{"kind":"ci_run","run_id":8}',
        every_secs: 60,
        deadline: "2026-12-22T06:00:00Z",
        blind_since: "2026-12-22T04:38:00Z",
        blind_error: "gh run view: it did not finish within 30 seconds",
      }),
    ];
    await openWatches();
    const events = within(await view().findByRole("region", { name: "Watch cards" }));
    expect(events.getByRole("heading", { name: "Wakes this Driver on 1 kind of event in 2 places" })).toBeInTheDocument();
    expect(events.getByText("Something it has not read yet: card opened")).toBeInTheDocument();
    // What is stored stands behind a click, whole.
    expect(events.queryByText(/Kinds:/)).toBeNull();
    fireEvent.click(events.getByRole("button", { name: /As stored/ }));
    expect(events.getByText(/Sessions: fix the parser #7, planner · alpha/)).toBeInTheDocument();
    expect(events.getByText(/Kinds: decision_pending/)).toBeInTheDocument();
    expect(events.getByText(/Pending since journal row 42 \(decision_pending\)/)).toBeInTheDocument();
    const ci = within(view().getByRole("region", { name: "Watch ci" }));
    expect(ci.getByRole("heading", { name: "Wakes this Driver when CI run 7 ends" })).toBeInTheDocument();
    expect(ci.getByText(/^Still waiting · gives up /)).toBeInTheDocument();
    fireEvent.click(ci.getByRole("button", { name: /As stored/ }));
    expect(ci.getByText('{"kind":"ci_run","run_id":7}')).toBeInTheDocument();
    expect(ci.getByText(/Checked every 60 s/)).toBeInTheDocument();
    expect(ci.getByText(/2 probe errors in a row/)).toBeInTheDocument();
    expect(ci.queryByText(/could not read anything/)).toBeNull();
    // A watch that reads nothing says since when at once, and with what as stored.
    const blind = within(view().getByRole("region", { name: "Watch blind" }));
    expect(blind.getByText(/^Still waiting · could not read anything since .+ · gives up /)).toBeInTheDocument();
    fireEvent.click(blind.getByRole("button", { name: /As stored/ }));
    expect(blind.getByText(/last error: gh run view: it did not finish within 30 seconds/)).toBeInTheDocument();
    expect(calls("list_session_watches")[0]).toEqual(["list_session_watches", { sessionId: "s-drv" }]);
  });

  it("says a Driver holds no watch", async () => {
    await openWatches();
    expect(await view().findByText("This Driver holds no watch.")).toBeInTheDocument();
  });

  it("names a failed read and reads again on request", async () => {
    be.watchesFail = true;
    await openWatches();
    expect(await view().findByRole("alert", {}, { timeout: 4000 })).toHaveTextContent("Could not read its watches");
    be.watchesFail = false;
    be.watches = [watch({ request_id: "back" })];
    fireEvent.click(view().getByRole("button", { name: "Read again" }));
    expect(await view().findByRole("region", { name: "Watch back" })).toBeInTheDocument();
  });

  it("shows an ended condition as ended", async () => {
    be.watches = [watch({ request_id: "done", condition: '{"kind":"time","at":"x"}', ended: "met" })];
    await openWatches();
    expect(await view().findByText("It happened")).toBeInTheDocument();
  });

  it("says when and with what a condition ended", async () => {
    const at = new Date();
    const clock = `${String(at.getHours()).padStart(2, "0")}:${String(at.getMinutes()).padStart(2, "0")}`;
    const run = { condition: '{"kind":"ci_run","run_id":47}', ended_at: at.toISOString() };
    be.watches = [
      watch({ ...run, request_id: "ended", ended: "met", ended_detail: "CI run 47, attempt 1, completed: success", woke_at: at.toISOString() }),
      watch({ ...run, request_id: "late", ended: "expired" }),
    ];
    await openWatches();
    expect(await view().findByText(`It happened at ${clock}: CI run 47, attempt 1, completed: success · last woke it ${clock}`)).toBeInTheDocument();
    expect(view().getByText(`Its time ran out first at ${clock}`)).toBeInTheDocument();
  });

  it("says each watch in one sentence", () => {
    const say = (over: Record<string, unknown>) => watchSentence(watch(over) as unknown as WatchView);
    expect(say({})).toBe("Wakes this Driver on what needs attention in every session that holds no Driver");
    expect(say({ wake: false, kinds: ["health", "activity"], targets: ["s-1"] })).toBe(
      "Keeps a note for this Driver on 2 kinds of event in 1 place, without waking it",
    );
    const on = (condition: Record<string, unknown>) => say({ condition: JSON.stringify(condition) });
    expect(on({ kind: "git_ref", ref: "main" })).toBe("Wakes this Driver when main moves");
    expect(on({ kind: "ci_run", run_id: 47 })).toBe("Wakes this Driver when CI run 47 ends");
    expect(on({ kind: "ci_run", run_id: 47, job: "macos", until: "started" })).toBe(
      "Wakes this Driver when the macos job of CI run 47 starts",
    );
    expect(on({ kind: "ci_run" })).toBe("Wakes this Driver when a CI run ends");
    expect(on({ kind: "ci_run", job: "macos", after_attempt: 2 })).toBe(
      "Wakes this Driver when the macos job of a CI run ends, attempt 3 or later",
    );
    expect(on({ kind: "ci_run", job: "macos", until: "started" })).toBe(
      "Wakes this Driver when the macos job of a CI run starts",
    );
    expect(on({ kind: "path", until: "gone" })).toBe("Wakes this Driver when a file is gone");
    expect(on({ kind: "path", path: "/tmp/gate.log", until: "gone" })).toBe("Wakes this Driver when /tmp/gate.log is gone");
    expect(on({ kind: "path", path: "/tmp/gate.log", until: "exists" })).toBe("Wakes this Driver when /tmp/gate.log appears");
    expect(on({ kind: "path", path: "/tmp/gate.log", until: "changed" })).toBe("Wakes this Driver when /tmp/gate.log changes");
    expect(on({ kind: "process", pid: 7 })).toBe("Wakes this Driver when process 7 ends");
    expect(on({ kind: "process" })).toBe("Wakes this Driver when a process ends");
    expect(on({ kind: "time", at: "2026-12-21T10:00:00Z" })).toMatch(/^Wakes this Driver at \S/);
    expect(on({ kind: "disk", path: "/Volumes/work", below_gib: 30 })).toBe(
      "Wakes this Driver when the disk that holds /Volumes/work has less than 30 GiB free",
    );
    expect(say({ condition: "not json" })).toBe("Wakes this Driver on a condition this page cannot read");
  });
});

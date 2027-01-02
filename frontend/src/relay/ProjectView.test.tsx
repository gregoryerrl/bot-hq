import { act, cleanup, fireEvent, waitFor, within } from "@testing-library/react";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { formatShort } from "../lib/time";
import { useActivityStore } from "../stores/activity";
import { be, calls, counts, fire, forYouDoc, haltCall, LIMIT, mockInvoke, go, msg, pane, ready, renderRelay, resize, session, stands, tray, turnOf, view, watch } from "./relayHarness";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn() }));
vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn() }));
vi.mock("@tauri-apps/plugin-notification", () => ({
  isPermissionGranted: vi.fn(async () => true),
  requestPermission: vi.fn(async () => "granted"),
  sendNotification: vi.fn(),
}));

describe("a project's view", () => {
  it("says in the heading and in Control that a Driver works while its box does, though its halt is on record", async () => {
    // One word for the session ranks the halt over the turn that still ends.
    be.runtime = [
      { session_id: "s-drv", activity: "awaiting_user", slot0_busy: true, slot1_busy: false, busy_slots: ["driver"], slot0_health: null, slot1_health: null, attention: null },
    ];
    renderRelay();
    await ready();
    await waitFor(() => expect(stands()).toHaveTextContent(/^Working$/));
    expect(stands()).toHaveClass("rl-stands-works");
    expect(await view().findByText(/^This Driver is working/)).toBeInTheDocument();
    go("Control");
    expect(await view().findByRole("heading", { name: /A turn is running\.$/ })).toBeInTheDocument();
  });

  it("shows a provider-limit halt as recorded, with its wake time, in the heading and in Standing", async () => {
    be.cardless = true;
    const wake = new Date(Date.now() + 2 * 3600_000).toISOString();
    be.halts = [{ session_id: "s-drv", declared_by: "driver", reason: LIMIT, declared_at: "2026-12-21T10:00:00Z", wake_at: wake }];
    const run = (activity: string) => [{ session_id: "s-drv", activity, slot0_busy: false, slot1_busy: false, busy_slots: [], pause_detail: null, slot0_health: null, slot1_health: null, attention: null }];
    be.runtime = run("idle");
    renderRelay();
    await ready();
    await waitFor(() => expect(stands()).toHaveTextContent(/^Halted, wakes at /));
    go("Standing");
    expect(await view().findByRole("heading", { name: /^Halted, wakes by itself / })).toBeInTheDocument();
    // Under a Pause, and once its runtime is gone, nothing wakes it.
    for (const now of [run("paused"), run("idle"), []]) {
      be.runtime = now;
      act(() => useActivityStore.setState((s) => ({ bySession: { ...s.bySession } })));
      const words = now.some((r) => r.activity === "idle") ? /^Halted, wakes by itself / : /^Halted, its wake set for /;
      expect(await view().findByRole("heading", { name: words })).toBeInTheDocument();
    }
    // The reason as declared, whole.
    expect(pane().getByText((_, el) => el?.tagName === "P" && el.textContent === LIMIT)).toBeInTheDocument();
    expect(view().getByText(/^Declared by /)).toBeInTheDocument();
  });

  it("lists an open card above the Driver's halt, whose reason stays whole below", async () => {
    const reason = Array.from({ length: 40 }, (_, i) => `Part ${i} of what it says.`).join("\n");
    be.halts = [{ session_id: "s-drv", declared_by: "driver", reason, declared_at: "2026-12-21T10:00:00Z", wake_at: null }];
    be.pending = [tray("s-1", "approval", "Push the branch?")];
    renderRelay();
    await ready();
    go("Standing");
    const whole = () => pane().getByText((_, el) => el?.tagName === "P" && el.textContent === reason);
    const above = (a: Element, b: Element) => !!(a.compareDocumentPosition(b) & Node.DOCUMENT_POSITION_FOLLOWING);
    const mine = await view().findByRole("region", { name: "Your move" });
    const row = within(mine).getByRole("button", { name: /Push the branch\?/ });
    expect(above(row, whole())).toBe(true);
    // The Driver's own row comes after the cards, and the halt before what is watched.
    expect(above(row, within(mine).getByRole("button", { name: /^alpha driver/ }))).toBe(true);
    expect(mine).not.toContainElement(whole());
    expect(above(whole(), view().getByRole("region", { name: "Watching" }))).toBe(true);
    // Without a card the halt stands on top.
    be.cardless = true;
    act(() => fire("session:pending_choice", { session_id: "s-drv" }));
    await waitFor(() => expect(above(whole(), view().getByRole("region", { name: "Your move" }))).toBe(true));
  });

  it("says an ordinary halt is the user's move once its wake has passed, and counts it", async () => {
    be.cardless = true;
    be.halts = [
      {
        session_id: "s-drv",
        declared_by: "driver",
        reason: "Waiting on your card.",
        declared_at: "2026-12-21T10:00:00Z",
        wake_at: "2026-12-21T10:05:00Z",
      },
    ];
    renderRelay();
    await ready();
    expect(stands()).toHaveTextContent("Halted — your move (its wake time has passed)");
    go("Standing");
    expect(
      await view().findByRole("heading", { name: "Halted — your move (its wake time has passed)" }),
    ).toBeInTheDocument();
    expect(view().getByText(/^Declared by /)).toHaveTextContent(/· its wake time \S.* has passed$/);
    expect(view().getByRole("heading", { name: "Your move · 1" })).toBeInTheDocument();
  });

  it("says a Driver whose ring stopped by itself is at rest, in the heading and in Standing", async () => {
    be.cardless = true;
    const reason = "Every participant passed a full lap — nothing to add without you.";
    be.halts = [
      { session_id: "s-drv", declared_by: "system", reason, declared_at: "2026-12-21T10:00:00Z", wake_at: null, at_rest: true },
    ];
    renderRelay();
    await ready();
    expect(stands()).toHaveTextContent(/^At rest$/);
    go("Standing");
    expect(await view().findByRole("heading", { name: "At rest" })).toBeInTheDocument();
    expect(view().queryByRole("heading", { name: /your move/ })).toBeNull();
  });

  describe("a Driver at rest that a watch of its own wakes", () => {
    const inHours = (h: number) => new Date(Date.now() + h * 3_600_000).toISOString();
    const timed = (id: string, hours: number, over: Record<string, unknown> = {}) =>
      watch({ request_id: id, condition: JSON.stringify({ kind: "time", at: inHours(hours) }), ...over });
    const resting = { session_id: "s-drv", declared_by: "system", reason: "a full lap", declared_at: "2026-12-21T10:00:00Z", wake_at: null, at_rest: true };
    const line = async () => {
      await ready();
      return stands();
    };
    const today = /^At rest$/;
    beforeEach(() => {
      be.cardless = true;
      be.halts = [resting];
      be.runtime = [{ ...turnOf("s-drv", 1), activity: "idle", slot0_busy: false, busy_slots: [], busy_turns: [] }];
      be.watches = [
        timed("late", 90),
        timed("soon", 50),
        timed("quiet", 1, { wake: false }),
        timed("over", 1, { ended: "met" }),
        timed("due", -1),
        watch({ request_id: "ci", condition: '{"kind":"ci_run","run_id":7}' }),
      ];
    });

    it.each([
      ["running", null],
      ["not running, which the watch starts", []],
    ])("says when, of the earliest that can: %s", async (_, none) => {
      be.runtime = none ?? be.runtime;
      renderRelay();
      const at = formatShort(JSON.parse(String((be.watches[1] as { condition: string }).condition)).at, Date.now());
      await waitFor(async () => expect(await line()).toHaveTextContent(`, wakes at ${at}`));
      go("Standing");
      expect(await view().findByRole("heading", { name: `At rest, wakes at ${at}` })).toBeInTheDocument();
      expect(pane().getByText("Message to resume sooner.")).toBeInTheDocument();
      const original = view().getByText(resting.reason).closest("details");
      expect(original).not.toHaveAttribute("open");
      expect(original).toHaveTextContent("Original record");
    });

    it.each([
      ["paused", () => void (be.runtime = [{ ...(be.runtime[0] as object), activity: "paused", pause_detail: "at_rest" }])],
      ["its runtime not read", () => void (be.runtimeFails = true)],
      ["held by its own Driver", () => void (be.halts = [{ ...resting, driver: { held: true, session_id: "s-b", slug: "driver", cannot_be_woken: null } }])],
      [
        "behind an open approval card",
        () => {
          be.cardless = false;
          be.pending = [tray("s-drv", "approval", "Push the branch?")];
        },
      ],
    ])("promises no wake that cannot come: %s", async (why, block) => {
      block();
      renderRelay();
      const status = why === "held by its own Driver" ? /[Hh]eld at rest by its Driver/ : why === "paused" ? /^Paused$/ : today;
      expect(await line()).toHaveTextContent(status);
      // Its watches are not even asked for.
      await act(async () => void (await new Promise((r) => setTimeout(r, 50))));
      expect(calls("list_session_watches")).toEqual([]);
      expect(await line()).toHaveTextContent(status);
      expect(await line()).not.toHaveTextContent(/wakes at/);
    });

    it("says no time once the read fails, though an older answer had one", async () => {
      renderRelay();
      await waitFor(async () => expect(await line()).toHaveTextContent(/, wakes at /));
      be.watchesFail = true;
      go("Watches");
      expect(await view().findByRole("alert")).toHaveTextContent(/Could not read its watches/);
      expect(await line()).toHaveTextContent(today);
      expect(await line()).not.toHaveTextContent(/wakes at/);
    });
  });

  it("shows a paused Driver as paused, by whom, and says a message releases the Pause", async () => {
    be.cardless = true;
    be.runtime = [
      { session_id: "s-drv", activity: "paused", pause_detail: "at_rest", slot0_busy: false, slot1_busy: false, busy_slots: [], slot0_health: null, slot1_health: null, attention: null },
    ];
    renderRelay();
    await ready();
    await waitFor(() => expect(stands()).toHaveTextContent(/^Paused$/));
    expect(view().getByText(/a message releases the Pause/)).toBeInTheDocument();
    go("Standing");
    expect(await view().findByRole("heading", { name: /^Paused by you at / })).toBeInTheDocument();
  });

  it("shows every question of a planner task whole, and leads to its page", async () => {
    const asking = JSON.stringify({ asked: [{ question: "Which branch?", options: ["main", "next"] }, { question: "Keep the copy?", options: [] }] });
    be.tasks = [{ id: 30, number: 3, title: "sort the shelf", status: "running", hold: false, archived_at: null, run: { sight: "waiting", asking, last_line: null } }];
    be.cardless = true;
    renderRelay();
    await ready();
    go("Standing");
    const row = await view().findByRole("button", { name: /^sort the shelf/ });
    expect(row).toHaveTextContent("asks: Which branch?main · nextasks: Keep the copy?");
  });

  it("answers a halted session in place where no conversation stands beside it, and sends the Driver's own halt to the chat", async () => {
    be.cardless = true;
    be.drivers = [{ session_id: "s-1", driver: "s-drv" }];
    const halt = (session_id: string, reason: string) => ({ session_id, declared_by: "hands", reason, declared_at: "2026-12-21T10:00:00Z", wake_at: null, at_rest: false, driver: null });
    be.halts = [halt("s-1", "Two ways to split it.\nWhich one?"), halt("s-drv", "Pick the slice.")];
    resize(1000);
    const router = renderRelay();
    await ready();
    go("Standing");
    const row = await view().findByRole("button", { name: /^fix the parser #7/ });
    fireEvent.click(row);
    expect(await view().findByRole("region", { name: "Its halt" })).toHaveTextContent("Two ways to split it. Which one?");
    expect(view().getByText(/A message ends the halt\. It goes past the Driver/)).toBeInTheDocument();
    const box = view().getByRole("textbox", { name: "Message fix the parser #7" });
    fireEvent.change(box, { target: { value: "By module." } });
    // Its Driver answers first: the box stays with what is typed in it.
    be.halts = be.halts.slice(1);
    act(() => fire("session:halt_cleared", { session_id: "s-1" }));
    expect(await view().findByText(/^It is not halted any more/)).toBeInTheDocument();
    expect(box).toHaveValue("By module.");
    fireEvent.click(view().getByRole("button", { name: "Send" }));
    expect(await view().findByText("Sent to “fix the parser #7”.")).toBeInTheDocument();
    expect(calls("broadcast_message").map(([, a]) => a)).toEqual([{ sessionId: "s-1", text: "By module." }]);
    expect(view().queryByRole("textbox")).toBeNull();
    fireEvent.click(view().getByRole("button", { name: /^alpha driver/ }));
    expect(await view().findByRole("textbox", { name: "Message this Driver" })).toBeInTheDocument();
    expect(router.state.location.pathname).toBe("/relay/projects/alpha");
  });

  it("says once how many documents wait where nothing else does", async () => {
    be.cardless = true;
    be.forYou = [forYouDoc(9, "s-1", "deploy-command"), forYouDoc(8, "s-drv", "a-draft")];
    renderRelay();
    await ready();
    go("Standing");
    const mine = within(view().getByRole("region", { name: "Your move" }));
    expect(mine.getAllByText(/2 documents for you/)).toHaveLength(1);
    expect(mine.getByRole("button", { name: /^2 documents for you/ })).toBeInTheDocument();
    // With nothing there the line stays: it says so.
    be.forYou = [];
    act(() => fire("session:doc_changed", { session_id: "s-1", slug: "deploy-command" }));
    expect(await mine.findByText("Nothing here.")).toBeInTheDocument();
  });

  describe("a session that is not the user's move, read in place", () => {
    const wordsIn = (own: string, driver: string) => ({
      own: [{ ...msg(20, "hands", "text", own), session_id: "s-b" }],
      driver: { text: driver, at: "2026-12-21T10:30:00Z" },
    });
    const doc = (slug: string, updated_at: string) => ({ id: slug.length, session_id: "s-b", slug, phase: null, kind: null, body: `the text of ${slug}`, created_at: updated_at, updated_at });
    const openRow = async () => {
      be.drivers = [{ session_id: "s-b", driver: "s-drv" }];
      const router = renderRelay("/relay/projects/beta");
      fireEvent.click(await view().findByRole("button", { name: /beta chore/, expanded: false }));
      return router;
    };

    it("shows what it does, its last words, its Driver's to it and its documents, whole", async () => {
      be.runtime = [{ session_id: "s-b", activity: "busy", slot0_busy: true, slot1_busy: false, busy_slots: [], pause_detail: null, slot0_health: null, slot1_health: null, attention: null }];
      be.lastWords = wordsIn("First line.\n\nAnd **all** of the rest.", "Do the chore.\n\nThen report.");
      // The version its last rewrite put away is newer than the plan, and no document of its own.
      be.workerDocs = [doc("plan", "2026-12-21T09:00:00Z"), doc("apply@1", "2026-12-21T10:00:00Z"), doc("apply", "2026-12-21T11:00:00Z")];
      const router = await openRow();
      const own = within(await view().findByRole("region", { name: "Its last words" }));
      expect(own.getByText("all").closest("p")).toHaveTextContent("And all of the rest.");
      // Signed with no model, which can have changed since.
      expect(await own.findByText(/^HANDS ·/)).not.toHaveTextContent("Model C");
      expect(within(view().getByRole("region", { name: "Its Driver's last words to it" })).getByText("Then report.")).toBeInTheDocument();
      expect(await view().findByText("Working")).toBeInTheDocument();
      const docsOfIt = within(await view().findByRole("region", { name: "Its documents" }));
      expect(docsOfIt.getAllByRole("button").map((b) => b.textContent)).toEqual([
        expect.stringMatching(/^apply/),
        expect.stringMatching(/^plan/),
      ]);
      expect(docsOfIt.getByText("Documents · 2")).toBeInTheDocument();
      fireEvent.click(docsOfIt.getByRole("button", { name: /^plan/ }));
      expect(await docsOfIt.findByText("the text of plan")).toBeInTheDocument();
      expect(mockInvoke.mock.calls.filter(([cmd]) => cmd === "session_doc_read")).toEqual([
        ["session_doc_read", { sessionId: "s-b", slug: "plan" }],
      ]);
      expect(view().getByRole("link", { name: "Open the session" })).toHaveAttribute("href", "/relay/sessions/s-b");
      // Nothing is sent from here, and he is still at the project.
      expect(view().queryByRole("textbox", { name: /beta chore/ })).toBeNull();
      expect(router.state.location.pathname).toBe("/relay/projects/beta");
    });

    it("shows its Driver's new instruction as it comes", async () => {
      be.lastWords = wordsIn("The parser is done.", "Do the parser.");
      await openRow();
      expect(await view().findByText("Do the parser.")).toBeInTheDocument();
      be.lastWords = wordsIn("The parser is done.", "Now the printer.");
      act(() => fire("agent:messages:batch", [{ ...msg(30, "user", "system_notice", "Delegated message from driver of s-drv:\nNow the printer."), session_id: "s-b" }]));
      expect(await view().findByText("Now the printer.")).toBeInTheDocument();
    });

    it("stays open with its document when its move changes, and says its halt once", async () => {
      be.lastWords = wordsIn("Waiting for the build.", "Go on.");
      be.workerDocs = [doc("plan", "2026-12-21T09:00:00Z")];
      await openRow();
      fireEvent.click(await view().findByRole("button", { name: /^plan/ }));
      const reason = "The build runs; it wakes me.";
      be.halts = [{ session_id: "s-b", declared_by: "hands", reason, declared_at: "2026-12-21T11:00:00Z", wake_at: new Date(Date.now() + 3_600_000).toISOString(), at_rest: false, driver: null }];
      const call = { ...haltCall(21, reason, { at: "2026-12-21T11:00:00Z" }), author: "hands", session_id: "s-b" };
      be.lastWords = { own: [...(be.lastWords as { own: unknown[] }).own, call], driver: null };
      act(() => fire("session:awaiting_user", { session_id: "s-b", agent: "hands", reason }));
      act(() => fire("agent:messages:batch", [call]));
      const parked = within(await view().findByRole("region", { name: "Parked" }));
      await waitFor(() => expect(parked.getByRole("button", { name: /beta chore/ })).toHaveAttribute("aria-expanded", "true"));
      expect(parked.getByText("the text of plan")).toBeInTheDocument();
      expect(parked.getAllByText(reason)).toHaveLength(1);
      expect(await parked.findByText(/^Not running · halted, its wake set for .+$/)).toBeInTheDocument();
      // It halts for him: open still, with the box to answer it, and its words
      // are those of the halt before, which has ended.
      be.halts = [{ ...(be.halts[0] as object), reason: "Which one?", wake_at: null }];
      act(() => fire("session:awaiting_user", { session_id: "s-b", agent: "hands", reason: "Which one?" }));
      const mine = within(await view().findByRole("region", { name: "Your move" }));
      expect(await mine.findByRole("textbox", { name: "Message beta chore" })).toBeInTheDocument();
      expect(mine.getByRole("button", { name: /beta chore/ })).toHaveAttribute("aria-expanded", "true");
      expect(mine.getByText("the text of plan")).toBeInTheDocument();
      expect(within(mine.getByRole("region", { name: "Its last words" })).getByText(reason)).toBeInTheDocument();
      expect(mine.getByText("Halted — your move · not running")).toBeInTheDocument();
    });

    it("says who paused it beside its halt, and nothing of a ring that stopped by itself", async () => {
      useActivityStore.setState({ bySession: { "s-b": "paused" } });
      be.runtime = [{ session_id: "s-b", activity: "paused", slot0_busy: false, slot1_busy: false, busy_slots: [], pause_detail: "at_rest", slot0_health: null, slot1_health: null, attention: null }];
      be.halts = [{ session_id: "s-b", declared_by: "system", reason: "a full lap of passes", declared_at: "2026-12-21T11:00:00Z", wake_at: null, at_rest: true, driver: { session: "s-drv", slug: "driver", held: false, cannot_be_woken: null } }];
      be.drivers = [{ session_id: "s-b", driver: "s-drv" }];
      renderRelay("/relay/projects/beta");
      fireEvent.click(await view().findByRole("button", { name: /beta chore/, expanded: false }));
      expect(await view().findByText(/^Paused by you since .+ · at rest · its Driver's move$/)).toBeInTheDocument();
      expect(view().getByRole("region", { name: "Its halt" })).toHaveTextContent(/^Since /);
      expect(view().queryByText(/full lap/)).toBeNull();
    });

    it.each([
      ["without a runtime", [], "At rest · its Driver's move · not running"],
      ["with one", [{ session_id: "s-b", activity: "idle", slot0_busy: false, slot1_busy: false, busy_slots: [], pause_detail: null, slot0_health: null, slot1_health: null, attention: null }], "At rest · its Driver's move"],
    ])("says once that a session is at rest under its Driver, %s", async (_, runs, line) => {
      be.runtime = runs;
      be.halts = [{ session_id: "s-b", declared_by: "system", reason: "a full lap of passes", declared_at: "2026-12-21T11:00:00Z", wake_at: null, at_rest: true, driver: { session: "s-drv", slug: "driver", held: false, cannot_be_woken: null } }];
      be.drivers = [{ session_id: "s-b", driver: "s-drv" }];
      renderRelay("/relay/projects/beta");
      fireEvent.click(await view().findByRole("button", { name: /beta chore/, expanded: false }));
      expect(await view().findByText(line)).toBeInTheDocument();
      expect(view().getByRole("region", { name: "Its halt" })).toHaveTextContent(/^Since /);
    });

    it("counts its open card, and beside it only names the halt that is its Driver's", async () => {
      await openRow();
      expect(await view().findByText("Not running · a message starts it")).toBeInTheDocument();
      be.pending = [...be.pending, tray("s-b", "choice", "Which colour?")];
      be.halts = [{ session_id: "s-b", declared_by: "hands", reason: "Waits for the colour.", declared_at: "2026-12-21T11:00:00Z", wake_at: null, at_rest: false, driver: { session: "s-drv", slug: "driver", held: false, cannot_be_woken: null } }];
      act(() => fire("session:pending_choice", { session_id: "s-b" }));
      act(() => fire("session:awaiting_user", { session_id: "s-b", agent: "hands", reason: "Waits for the colour." }));
      expect(await view().findByText("Your move · 1 question · halted; not running")).toBeInTheDocument();
      expect(view().getByRole("region", { name: "Its halt" })).toHaveTextContent("Waits for the colour.");
    });

    it("tells the two sessions of an opened item apart without repeating the row's title", async () => {
      be.cardless = true;
      be.created = [session("s-2", "review the parser #7", "reading the diff")];
      renderRelay();
      await ready();
      go("Standing");
      fireEvent.click(await view().findByRole("button", { name: /^fix the parser #7/, expanded: false }));
      const watching = within(view().getByRole("region", { name: "Watching" }));
      expect(watching.getAllByRole("heading", { level: 4 }).map((h) => h.textContent)).toEqual([
        "Session 1",
        "Session 2 · review the parser #7",
      ]);
      expect(watching.getAllByText(/fix the parser #7/)).toHaveLength(1);
    });

    it("names the other session of an item on his move, and says that a task leads to its page", async () => {
      be.created = [session("s-2", "review the parser #7", "reading the diff")];
      be.tasks = [{ id: 30, number: 3, title: "sort the shelf", status: "running", hold: false, archived_at: null, run: { sight: "working", asking: null, last_line: "sorting" } }];
      const router = renderRelay();
      const mine = within(await view().findByRole("region", { name: "Your move" }));
      const other = await mine.findByRole("button", { name: "Not your move, on the same work item (#7) review the parser #7 reading the diff" });
      fireEvent.click(other);
      expect(await mine.findByText("Nothing said in it yet.")).toBeInTheDocument();
      const task = within(view().getByRole("region", { name: "Watching" })).getByRole("button", { name: "sort the shelf sorting" });
      expect(task).toHaveClass("rl-opens");
      fireEvent.click(task);
      expect(router.state.location.pathname).toBe("/relay/tasks/alpha/30");
    });
  });

  it("says none where no document waits, and says when they could not be read", async () => {
    renderRelay();
    await ready();
    await waitFor(() => expect(calls("list_action_items").length).toBeGreaterThan(0));
    await counts("Documents", 0);
    go("Documents");
    expect(pane().getByText("No open FOR YOU documents.")).toBeInTheDocument();
    cleanup();
    be.forYouFail = true;
    renderRelay();
    fireEvent.click(await view().findByRole("link", { name: /^Documents ?\?$/ }, { timeout: 4000 }));
    expect(await view().findByText("The documents for you could not all be read.")).toHaveAttribute("role", "alert");
    go("Standing");
    const words = "2 open cards · the documents for you could not be read";
    expect(pane().getByRole("alert")).toHaveTextContent(words);
  });
});

import { act, cleanup, fireEvent, render, waitFor, within } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";
import { Providers } from "../Providers";
import { cardDraft, useRelayDrafts } from "../stores/relayDrafts";
import { be, calls, counts, fire, laidOut, mockInvoke, go, ready, renderRelay, session, tray, view } from "./relayHarness";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn() }));
vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn() }));
vi.mock("@tauri-apps/plugin-notification", () => ({
  isPermissionGranted: vi.fn(async () => true),
  requestPermission: vi.fn(async () => "granted"),
  sendNotification: vi.fn(),
}));

describe("a project's Queue", () => {
  it("opens one card in a click, and never substitutes its replacement", async () => {
    const first = { ...tray("s-b", "choice", "Proceed?"), user_only_reason: "Choose here" };
    be.pending = [first];
    const original = mockInvoke.getMockImplementation()!;
    mockInvoke.mockImplementation(async (cmd, args) =>
      cmd === "list_session_tray" && (args as { sessionId: string }).sessionId === "s-b"
        ? [{ ...first, status: "superseded" }] : original(cmd, args));
    renderRelay("/relay/projects/beta");
    fireEvent.click(await counts("Queue", 1));
    fireEvent.click(await view().findByRole("button", { expanded: false, name: /Proceed/ }));
    const row = await view().findByRole("button", { expanded: true, name: /Proceed/ });
    expect(row).toHaveTextContent("only you");
    expect(row).toHaveTextContent("beta chore");
    expect(row.querySelector("time")).toHaveAttribute("dateTime", first.asked_at);
    expect(row.querySelector(".rl-cardmeta")).toHaveTextContent(/only you.*ago.*beta chore/);
    const field = view().getByLabelText("Your own answer");
    field.focus();
    fireEvent.change(field, { target: { value: "first only" } });
    be.pending = [{ ...first, choice_id: "different", prompt: "Try again?" }];
    act(() => fire("session:choice_resolved", { choice_id: first.choice_id }));
    expect(await view().findByText(/Replaced by a newer card/)).toBeInTheDocument();
    expect(view().getByText(/Find in record/)).toHaveTextContent(/closed/i);
    expect(view().getByRole("button", { expanded: false, name: /Try again/ })).not.toHaveFocus();
    expect(view().queryByLabelText("Your own answer")).toBeNull();
    expect(calls("send_user_response")).toHaveLength(0);
    expect(calls("resolve_choice")).toHaveLength(0);
  });

  it("opens the list without choosing among several cards", async () => {
    renderRelay();
    fireEvent.click(await counts("Queue", 2));
    expect(view().getByRole("link", { name: /^Queue/ })).toHaveAttribute("aria-current", "page");
    expect(view().queryByRole("region", { name: /from/ })).toBeNull();
    const row = view().getByRole("button", { name: /Push the branch/, expanded: false });
    expect(row).toHaveTextContent("fix the parser #7");
    expect(row.querySelector("time")).toBeInTheDocument();
  });

  it("keeps answer and rejection drafts apart and clears an offscreen settlement", async () => {
    renderRelay("/relay?open=c-s-drv");
    fireEvent.change(await view().findByLabelText("Your own answer"), { target: { value: "tomorrow" } });
    go("Standing");
    go("Queue");
    fireEvent.click(view().getByRole("button", { name: /Push the branch/ }));
    const reason = await view().findByLabelText("Rejection reason");
    expect(reason).toHaveValue("");
    fireEvent.change(reason, { target: { value: "needs tests" } });
    cleanup();
    renderRelay("/relay?open=c-s-drv");
    expect(await view().findByLabelText("Your own answer")).toHaveValue("tomorrow");
    expect(localStorage.length).toBe(0);
    expect(sessionStorage.length).toBe(0);
    be.pending = be.pending.slice(1);
    act(() => fire("session:choice_resolved", { choice_id: "c-s-1", picked: "(withdrawn)" }));
    expect(view().getByLabelText("Your own answer")).toHaveValue("tomorrow");
    expect(calls("send_user_response")).toHaveLength(0);
    expect(calls("resolve_choice")).toHaveLength(0);
    // Replay an old tray snapshot to check that the offscreen draft is gone.
    cleanup();
    be.pending.push(tray("s-1", "approval", "Push the branch?"));
    renderRelay("/relay?open=c-s-1");
    expect(await view().findByLabelText("Rejection reason")).toHaveValue("");
  });

  it("prunes only unchanged card drafts on a successful resync", async () => {
    render(<Providers><div /></Providers>);
    const row = (text: string) => ({ text });
    const current = cardDraft(tray("s-drv", "choice", "Which slice next?"));
    const before = new Map([["card:old", row("obsolete")], ["card:edited", row("before")], [current, row("pending")]]);
    useRelayDrafts.setState({ drafts: before });
    const original = mockInvoke.getMockImplementation()!;
    let finish = () => {};
    const trayRead = new Promise<void>((resolve) => (finish = resolve));
    mockInvoke.mockImplementation((cmd, args) =>
      cmd === "list_pending_tray" ? trayRead.then(() => original(cmd, args)) : original(cmd, args));
    act(() => fire("session:resync", {}));
    useRelayDrafts.setState({ drafts: new Map(before).set("card:edited", row("after")).set("card:new", row("new")) });
    await act(async () => finish());
    const drafts = () => useRelayDrafts.getState().drafts;
    expect(drafts().has("card:old")).toBe(false);
    expect(drafts().get("card:edited")?.text).toBe("after");
    expect(drafts().get("card:new")?.text).toBe("new");
    expect(drafts().get(current)?.text).toBe("pending");
    mockInvoke.mockImplementation((cmd, args) => cmd === "list_pending_tray" ? Promise.reject("offline") : original(cmd, args));
    await act(async () => fire("session:resync", {}));
    expect(drafts().get("card:new")?.text).toBe("new");
  });

  it("opens a card in place under its row, one at a time, and answers it there", async () => {
    const router = renderRelay();
    await ready();
    // From Standing, a card's row leads to the Queue with it open.
    go("Standing");
    const inStanding = await view().findByRole("button", { name: /Push the branch\?/ });
    fireEvent.keyDown(inStanding, { key: "a" });
    fireEvent.click(inStanding);
    const gate = await view().findByRole("region", { name: /^Approval from/ });
    expect(gate).toHaveFocus();
    expect(view().getByRole("link", { name: /^Queue/ })).toHaveAttribute("aria-current", "page");
    // A key on the row answers nothing; on the focused card it does.
    const row = view().getByRole("button", { name: /Push the branch\?/, expanded: true });
    fireEvent.keyDown(row, { key: "a" });
    expect(calls("resolve_choice")).toHaveLength(0);
    // Another row opens its card instead; its second click of two does nothing.
    const question = view().getByRole("button", { name: /Which slice next\?/, expanded: false });
    fireEvent.click(question, { detail: 1 });
    fireEvent.click(question, { detail: 2 });
    expect(view().getByRole("region", { name: /^Question from/ })).toHaveFocus();
    expect(view().queryByRole("region", { name: /^Approval from/ })).toBeNull();
    fireEvent.click(view().getByRole("button", { name: /Push the branch\?/ }));
    // The Queue's link again leaves it, and what is typed on it, alone.
    fireEvent.change(view().getByLabelText("Rejection reason"), { target: { value: "not yet" } });
    go("Queue");
    fireEvent.click(view().getByRole("button", { name: /^Reject/ }));
    await waitFor(() => expect(calls("resolve_choice").map(([, a]) => a)).toEqual([{ choiceId: "c-s-1", picked: "Reject — not yet", confirmStale: false }]));
    expect(router.state.location.pathname).toBe("/relay/projects/alpha/queue");
  });

  it("marks staged answers in Standing and the Queue until delivery, ignoring a draft", async () => {
    be.pending = [tray("s-drv", "choice", "Which slice next?")];
    renderRelay("/relay?open=c-s-drv");
    fireEvent.change(await view().findByLabelText("Your own answer"), { target: { value: "later" } });
    const mark = /Staged · delivered when the turn ends/;
    expect(view().queryByText(mark)).toBeNull();
    be.slot = { text: "", picks: [{ choice_id: "c-s-drv", picked: "Yes" }] };
    act(() => fire("session:stage_merged", { session_id: "s-drv" }));
    expect(await view().findByText(mark)).toBeInTheDocument();
    go("Standing");
    expect(await view().findByText(mark)).toBeInTheDocument();
    let release = () => {};
    be.slot = new Promise<null>((done) => (release = () => done(null)));
    act(() => fire("session:stage_delivered", { session_id: "s-drv", choice_ids: ["c-s-drv"] }));
    expect(view().queryByText(mark)).toBeNull();
    await act(async () => release());
    expect(view().queryByText(mark)).toBeNull();
    expect(calls("stage_user_response")).toHaveLength(0);
    expect(calls("send_user_response")).toHaveLength(0);
  });

  it("says in Standing and in the Queue which card only the user may answer", async () => {
    be.pending = [tray("s-1", "approval", "Push the branch?"), { ...tray("s-drv", "choice", "Which slice next?"), user_only_reason: "it spends money" }];
    renderRelay();
    await ready();
    for (const part of ["Standing", "Queue"]) {
      go(part);
      expect(await view().findByRole("button", { name: /Which slice next\?/ })).toHaveTextContent(/ · only you/);
      expect(view().getByRole("button", { name: /Push the branch\?/ })).not.toHaveTextContent("only you");
    }
    // Control's state line, a session page's own, counts its own session's cards.
    go("Control");
    expect(await view().findByRole("heading", { name: /^1 open card \(only you\) waits for you\./ })).toBeInTheDocument();
    be.pending = [...be.pending, { ...tray("s-drv", "choice", "Which day?"), choice_id: "c-day" }];
    act(() => fire("session:pending_choice", { session_id: "s-drv" }));
    expect(await view().findByRole("heading", { name: /^2 open cards \(1 only you\) wait for you\./ })).toBeInTheDocument();
    // So does the row of a session under it.
    const under = within(view().getByRole("region", { name: "Sessions here" }));
    expect(under.getByRole("button", { name: /fix the parser #7/ })).not.toHaveTextContent("only you");
    be.pending = [{ ...tray("s-1", "choice", "Which colour?"), user_only_reason: "it spends money" }];
    act(() => fire("session:pending_choice", { session_id: "s-1" }));
    await waitFor(() => expect(under.getByRole("button", { name: /fix the parser #7/ })).toHaveTextContent(/only you · 1 question/));
  });

  it("says Sent after an answer and opens nothing by itself, and keeps the open card through a refetch", async () => {
    be.pending = [tray("s-1", "approval", "Push the branch?")];
    renderRelay();
    await ready();
    go("Queue");
    fireEvent.click(await view().findByRole("button", { name: /Push the branch\?/ }));
    fireEvent.change(await view().findByLabelText("Rejection reason"), { target: { value: "not yet" } });
    // An urgent one arrives ahead of it.
    be.pending = [{ ...tray("s-drv", "approval", "Stop the job?"), urgent_reason: "it overruns" }, ...be.pending];
    act(() => fire("session:pending_choice",{ session_id: "s-drv" }));
    await counts("Queue", 2);
    expect(view().getByLabelText("Rejection reason")).toHaveValue("not yet");
    expect(view().getByRole("region", { name: /^Approval from/ })).toBeInTheDocument();
    be.pending = be.pending.slice(0, 1);
    fireEvent.click(view().getByRole("button", { name: /^Reject/ }));
    const sent = await view().findByText("Sent.");
    await waitFor(() => expect(sent.parentElement).toHaveFocus());
    expect(view().queryByRole("region", { name: /approval from/i })).toBeNull();
    expect(view().getByRole("button", { name: /Stop the job\?/, expanded: false })).toBeInTheDocument();
  });

  it("keeps the open card and what is typed while a new session's read is pending, and takes no focus from another field", async () => {
    const router = renderRelay();
    await ready();
    go("Queue");
    fireEvent.click(await view().findByRole("button", { name: /Push the branch\?/ }));
    const reason = await view().findByLabelText("Rejection reason");
    fireEvent.change(reason, { target: { value: "not yet" } });
    const elsewhere = document.body.appendChild(document.createElement("input"));
    try {
      elsewhere.focus();
      // A session is made; the answer about its project is slow.
      let answer = () => {};
      be.projectOfNew = new Promise((done) => (answer = () => done({ project: "gamma", provenance: "explicit" })));
      be.created = [session("s-new", "a new one", "starting")];
      act(() => fire("session:created", { session_id: "s-new" }));
      await waitFor(() => expect(calls("get_session_project_info").some(([, a]) => (a as { sessionId: string }).sessionId === "s-new")).toBe(true));
      expect(view().queryByText(/^Reading/)).toBeNull();
      expect(view().getByLabelText("Rejection reason")).toBe(reason);
      await act(async () => answer());
      expect(view().getByLabelText("Rejection reason")).toBe(reason);
      expect(reason).toHaveValue("not yet");
      expect(elsewhere).toHaveFocus();
      // A link opens a card, and leaves the field its keys too.
      await act(() => router.navigate("/relay?open=c-s-drv"));
      expect(await view().findByRole("region", { name: /^Question from/ })).toBeInTheDocument();
      expect(elsewhere).toHaveFocus();
    } finally {
      elsewhere.remove();
    }
  });

  it("takes no answer by the mouse from a card that has just opened, until the mouse has moved", async () => {
    be.pending = [tray("s-1", "choice", "Which slice next?")];
    renderRelay();
    await ready();
    go("Queue");
    fireEvent.click(await view().findByRole("button", { name: /Which slice next\?/ }), { detail: 1, clientX: 300, clientY: 400 });
    const yes = () => within(view().getByRole("region", { name: /^Question from/ })).getByRole("button", { name: /Yes/ });
    // A later single click, with the mouse where it was: also after the move
    // the browser reports because the page changed under it, and a small one.
    fireEvent.click(yes(), { detail: 1, clientX: 300, clientY: 400 });
    fireEvent.mouseMove(window, { clientX: 300, clientY: 400 });
    fireEvent.mouseMove(window, { clientX: 303, clientY: 404 });
    fireEvent.click(yes(), { detail: 1 });
    expect(calls("send_user_response")).toHaveLength(0);
    expect(yes()).toBeEnabled();
    // Aimed at, it answers.
    fireEvent.mouseMove(window, { clientX: 300, clientY: 440 });
    fireEvent.click(yes(), { detail: 1 });
    await waitFor(() => expect(calls("send_user_response")).toHaveLength(1));
  });

  // A short card's pane has nothing to scroll, so whatever comes or goes above
  // the card moves its answers under a mouse that has not.
  it("takes no answer by a still mouse once something above the open card has come or gone", async () => {
    laidOut();
    const question = tray("s-1", "choice", "Which slice next?");
    const approval = tray("s-drv", "approval", "Push the branch?");
    be.pending = [question];
    renderRelay();
    await ready();
    go("Queue");
    fireEvent.click(await view().findByRole("button", { name: /Which slice next\?/ }), { detail: 1 });
    const card = () => within(view().getByRole("region", { name: /^Question from/ }));
    let y = 100;
    const move = () => {
      fireEvent.mouseMove(window, { clientX: 300, clientY: (y += 50) });
      fireEvent.mouseMove(window, { clientX: 300, clientY: (y += 50) });
    };
    const refused = () => {
      fireEvent.click(card().getByRole("button", { name: /Yes/ }), { detail: 1, clientX: 300, clientY: y });
      expect(calls("send_user_response")).toHaveLength(0);
      // It says why, and stops saying so once the mouse has moved.
      expect(card().getByText("Move the mouse first")).toHaveStyle({ left: "300px", top: `${y}px` });
      move();
      expect(card().queryByText("Move the mouse first")).toBeNull();
    };
    move();
    // An approval stands above a question.
    be.pending = [question, approval];
    act(() => fire("session:pending_choice", { session_id: "s-drv" }));
    await counts("Queue", 2);
    refused();
    be.pending = [question];
    act(() => fire("session:pending_choice", { session_id: "s-drv" }));
    await counts("Queue", 1);
    refused();
    // The stations' read gives no answer, and says so above the panes.
    be.controllersFail = true;
    act(() => fire("session:created", { session_id: "s-1" }));
    await view().findByText(/can be short or old/, undefined, { timeout: 4000 });
    refused();
    be.controllersFail = false;
    act(() => fire("session:created", { session_id: "s-1" }));
    await waitFor(() => expect(view().queryByText(/can be short or old/)).toBeNull());
    refused();
    // What comes below the card moves nothing: the click is taken.
    be.pending = [question, { ...tray("s-drv", "choice", "And after that?"), asked_at: "2026-12-21T11:00:00Z" }];
    act(() => fire("session:pending_choice", { session_id: "s-drv" }));
    await counts("Queue", 2);
    fireEvent.click(card().getByRole("button", { name: /Yes/ }), { detail: 1 });
    await waitFor(() => expect(calls("send_user_response")).toHaveLength(1));
  });

  it("does not ask for the mouse at the second click of the double click that opened the card", async () => {
    be.pending = [tray("s-1", "choice", "Which slice next?")];
    renderRelay();
    await ready();
    go("Queue");
    fireEvent.click(await view().findByRole("button", { name: /Which slice next\?/ }), { detail: 1 });
    const card = within(view().getByRole("region", { name: /^Question from/ }));
    fireEvent.click(card.getByRole("button", { name: /Yes/ }), { detail: 2 });
    expect(card.queryByText("Move the mouse first")).toBeNull();
    expect(calls("send_user_response")).toHaveLength(0);
  });

  it("takes an answer after the wheel has turned, but not after the run-out of an earlier turn", async () => {
    be.pending = [tray("s-1", "choice", "Which slice next?")];
    // The test's own time: on a busy machine more than a turn's 200 ms can pass
    // between two of its lines.
    const began = performance.now();
    let later = 0;
    const clock = vi.spyOn(performance, "now").mockImplementation(() => began + later);
    try {
      renderRelay();
      await ready();
      go("Queue");
      fireEvent.click(await view().findByRole("button", { name: /Which slice next\?/ }), { detail: 1 });
      const yes = within(view().getByRole("region", { name: /^Question from/ })).getByRole("button", { name: /Yes/ });
      for (let i = 0; i < 20; i++) {
        fireEvent.wheel(window);
        later += 16;
      }
      fireEvent.click(yes, { detail: 1 });
      expect(calls("send_user_response")).toHaveLength(0);
      later += 1000;
      fireEvent.wheel(window);
      fireEvent.click(yes, { detail: 1 });
      await waitFor(() => expect(calls("send_user_response")).toHaveLength(1));
    } finally {
      clock.mockRestore();
    }
  });

  it("shows a card that opens from its row on, wherever the last one was scrolled to", async () => {
    // The first row stands at the list's top, the other 900 px below it.
    const box = vi.spyOn(HTMLElement.prototype, "getBoundingClientRect").mockImplementation(function (this: HTMLElement) {
      const pane = this.closest(".rl-rscroll");
      const at = [...(pane?.querySelectorAll(".rl-rcard") ?? [])].indexOf(this);
      return { top: at < 0 ? 100 : 100 + 900 * at - (pane?.scrollTop ?? 0) } as DOMRect;
    });
    try {
      renderRelay();
      await ready();
      go("Queue");
      const rows = (await view().findAllByRole("button", { expanded: false })).filter((b) => b.matches(".rl-rcard"));
      const pane = rows[0]!.closest<HTMLElement>(".rl-rscroll")!;
      fireEvent.click(rows[0]!);
      expect(pane.scrollTop).toBe(0);
      pane.scrollTop = 640;
      fireEvent.click(rows[1]!);
      expect(rows[1]).toHaveAttribute("aria-expanded", "true");
      expect(pane.scrollTop).toBe(900);
      // Back up to the first, its row above the pane's top by then.
      fireEvent.click(rows[0]!);
      expect(pane.scrollTop).toBe(0);
      // Chromium's own correction would come on top, while a card is open.
      expect(pane.style.overflowAnchor).toBe("none");
      fireEvent.click(rows[0]!);
      expect(pane.style.overflowAnchor).toBe("");
    } finally {
      box.mockRestore();
    }
  });

  it("moves its scroll with a row that comes above the open card, so its buttons stay under the pointer", async () => {
    be.pending = [tray("s-1", "approval", "Push the branch?")];
    // The open card's row stands 50 px down for each row above it.
    const seen = vi.spyOn(HTMLElement.prototype, "offsetTop", "get").mockImplementation(function (this: HTMLElement) {
      return 50 * [...(this.parentElement?.querySelectorAll(".rl-rcard") ?? [])].indexOf(this);
    });
    try {
      renderRelay();
      await ready();
      go("Queue");
      const row = await view().findByRole("button", { name: /Push the branch\?/ });
      fireEvent.click(row);
      const pane = row.parentElement!;
      pane.scrollTop = 7;
      be.pending = [{ ...tray("s-drv", "approval", "Stop the job?"), urgent_reason: "it overruns" }, ...be.pending];
      act(() => fire("session:pending_choice",{ session_id: "s-drv" }));
      await counts("Queue", 2);
      expect(pane.scrollTop).toBe(57);
    } finally {
      seen.mockRestore();
    }
  });

  it("steps through the cards with J and K; Enter opens one and hands it the focus", async () => {
    const key = (k: string) => fireEvent.keyDown(document.activeElement ?? document.body, { key: k });
    renderRelay("/relay/projects/alpha/queue");
    await counts("Queue", 2);
    const rows = [...document.querySelectorAll<HTMLElement>(".rl-tuned [data-rl-item]")];
    expect(rows).toHaveLength(2);
    key("j");
    expect(rows[0]).toHaveFocus();
    key("j");
    expect(rows[1]).toHaveFocus();
    key("k");
    key("k");
    expect(rows[1]).toHaveFocus();
    // Enter on a row is its click: it opens the card and focuses it.
    fireEvent.click(rows[1]!);
    await waitFor(() => expect(document.activeElement).toHaveClass("rl-qcard"));
    expect(document.activeElement).toHaveTextContent("Which slice next?");
    // A page key never decides it.
    expect(calls("resolve_choice")).toHaveLength(0);
  });

  it("shows nothing of another project's card but where it stands", async () => {
    be.pending = [tray("s-b", "choice", "Which colour?"), tray("s-1", "approval", "Push the branch?")];
    renderRelay("/relay/projects/alpha/queue?card=c-s-b");
    expect(await view().findByText(/^This card belongs to beta\./)).toBeInTheDocument();
    expect(view().queryByText(/Which colour/)).toBeNull();
    expect(view().queryByRole("button", { name: /Yes/ })).toBeNull();
    fireEvent.click(view().getByRole("link", { name: "Open it there" }));
    expect(await view().findByRole("region", { name: /^Question from/ })).toBeInTheDocument();
  });
});

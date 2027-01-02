import { act, cleanup, fireEvent, screen, waitFor, within } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";
import { be, calls, fire, forYouDoc, go, mockInvoke, project, renderRelay, session, tray, turnOf, view } from "./relayHarness";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn() }));
vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn() }));
vi.mock("@tauri-apps/plugin-notification", () => ({
  isPermissionGranted: vi.fn(async () => true),
  requestPermission: vi.fn(async () => "granted"),
  sendNotification: vi.fn(),
}));

const halt = (session_id: string, over: Record<string, unknown> = {}) => ({
  session_id,
  declared_by: "hands",
  reason: "done with this part",
  declared_at: "2026-12-21T10:00:00Z",
  wake_at: null,
  at_rest: false,
  driver: null,
  ...over,
});
const directed = (over: Record<string, unknown> = {}) => ({ driver: { session_id: "s-drv", held: false, cannot_be_woken: null, ...over } });

const card = (name: string) => within(screen.getByRole("article", { name }));
/** The Desk as it stands once everything behind it was read. */
const desk = async (at = "/relay") => {
  const router = renderRelay(at);
  await screen.findAllByRole("article");
  await waitFor(() => expect(screen.queryByText(/^reading/i)).toBeNull());
  return router;
};
const waits = () => within(screen.getByRole("navigation", { name: "What waits for you" }));
const shown = () => screen.queryAllByRole("article").map((a) => a.getAttribute("aria-label"));
const parts = () => waits().getAllByRole("link").map((a) => a.textContent).slice(1);

describe("the Desk", () => {
  it("has a card for each of 24 registrations, 21 of them never used, and reads no chat and no document for it", async () => {
    const names = Array.from({ length: 21 }, (_, i) => `unused-${String(i).padStart(2, "0")}`);
    be.projects = [project("alpha", "s-drv"), project("beta", null), project("gamma", "s-g"), ...names.map((n) => project(n, `d-${n}`, { driver_worked: false }))];
    be.created = names.map((n) => session(`d-${n}`, `${n} driver`, ""));
    await desk();
    expect(await screen.findByRole("link", { name: "All projects (24)" })).toHaveAttribute("aria-current", "page");
    expect(shown()).toHaveLength(24);
    for (const n of names) {
      expect(card(n).getByRole("link")).toHaveAttribute("href", `/relay/projects/${n}`);
      // Ready, and nothing else.
      expect(screen.getByRole("article", { name: n })).toHaveTextContent(new RegExp(`^${n}Ready$`));
    }
    const quiet = within(screen.getByRole("region", { name: "Projects: Quiet" }));
    expect(quiet.getByRole("heading", { name: "Quiet · 23" })).toBeInTheDocument();
    for (const read of ["get_session_messages", "get_driver_lines", "get_session_user_words", "session_doc_list", "session_doc_read", "read_action_item"]) {
      expect(calls(read)).toHaveLength(0);
    }
  });

  it("opens a project from the whole head of its card, and a list from its count", async () => {
    be.projects = [project("alpha", "s-drv"), project("beta", "s-b")];
    const router = await desk();
    const head = card("beta").getByRole("link", { name: "beta" });
    expect(head).toHaveAccessibleDescription("At rest");
    expect(head).toHaveClass("rl-phead");
    fireEvent.click(card("beta").getByText("At rest"));
    await waitFor(() => expect(router.state.location.pathname).toBe("/relay/projects/beta"));
    await act(() => router.navigate("/relay"));
    const count = await within(await screen.findByRole("article", { name: "alpha" })).findByRole("link", { name: /^2 cards/ });
    expect(count.closest(".rl-phead")).toBeNull();
    fireEvent.click(count);
    await waitFor(() => expect(router.state.location.pathname).toBe("/relay/projects/alpha/queue"));
  });

  it("says Ready of a Driver that never worked, beside what waits in its project", async () => {
    be.projects = [project("alpha", "s-drv", { driver_worked: false }), project("beta", "s-b")];
    await desk();
    expect(screen.getByRole("article", { name: "alpha" })).toHaveTextContent(/^alphaReady2 cards$/);
    expect(screen.getByRole("article", { name: "beta" })).toHaveTextContent(/^betaAt rest$/);
  });

  it("groups by the highest need, each card with the way to what it counts", async () => {
    be.projects = [project("alpha", "s-drv"), project("beta", null), project("delta", null), project("epsilon", null)];
    be.created = ["delta", "epsilon"].map((p) => session(`s-${p}`, `${p} work`, "working"));
    be.moved = { "s-delta": "delta", "s-epsilon": "epsilon" };
    be.pending = [{ ...tray("s-1", "approval", "Stop it?"), urgent_reason: "it overruns", user_only_reason: "money" }, tray("s-drv", "choice", "Which?")];
    be.halts = [halt("s-b")];
    be.runtime = [turnOf("s-delta", 3)];
    await desk();
    const groups = () => screen.getAllByRole("heading", { level: 2 }).map((h) => h.textContent);
    await waitFor(() => expect(groups()).toEqual(["Critical · 1", "Waiting for you · 1", "Working · 1", "Quiet · 1"]));
    expect(shown()).toEqual(["alpha", "beta", "delta", "epsilon"]);
    const waiting = within(card("alpha").getByRole("group", { name: "What waits in alpha" }));
    expect(waiting.getByRole("link")).toHaveTextContent(/^2 cards · 1 urgent · 1 only you$/);
    expect(waiting.getByRole("link")).toHaveAttribute("href", "/relay/projects/alpha/queue");
    expect(card("alpha").getByRole("link", { name: /^Urgent approval, only you: it overruns$/ })).toBeInTheDocument();
    expect(card("beta").getByRole("link", { name: "1 reply" })).toHaveAttribute("href", "/relay/sessions/s-b");
    expect(screen.getByRole("article", { name: "delta" })).toHaveTextContent(/1 at work$/);
    // Nothing is answered from here.
    expect(within(document.querySelector<HTMLElement>(".rl-projects")!).getAllByRole("button").map((b) => b.textContent)).toEqual([
      expect.stringMatching(/^1 critical/), "Register a project",
    ]);
  });

  it("says how long a Driver works by the runtime's own start, over a reload too", async () => {
    be.cardless = true;
    be.runtime = [turnOf("s-drv", 3)];
    await desk();
    expect(await card("alpha").findByText("Working · 3 min")).toBeInTheDocument();
    expect(screen.getByRole("region", { name: "Projects: Working" })).toContainElement(screen.getByRole("article", { name: "alpha" }));
    expect(card("alpha").getByText(/^its Driver wrote/)).toBeInTheDocument();
    cleanup();
    be.runtime = [{ ...turnOf("s-drv", 3), busy_turns: [] }];
    await desk();
    expect(await card("alpha").findByText("Working")).toBeInTheDocument();
  });

  it("says that a provider refuses a Driver, under Critical, and never that it is ready", async () => {
    be.cardless = true;
    be.projects = [project("alpha", "s-drv", { driver_worked: false }), project("beta", null)];
    const failing = [{ agent: "driver", since: "2026-12-21T09:00:00Z", on: "refused", line: "no", account: "claude ~/.claude", row: null }];
    be.runtime = [{ ...turnOf("s-drv", 3), activity: "idle", slot0_busy: false, busy_slots: [], busy_turns: [], failing }];
    await desk();
    const critical = within(await screen.findByRole("region", { name: "Projects: Critical" }));
    expect(await critical.findByText("Refused by its provider")).toBeInTheDocument();
    expect(critical.getByText(/is refused by its provider since/)).toBeInTheDocument();
    expect(screen.queryByText("Ready")).toBeNull();
  });

  it("calls nothing quiet, ready or none while a read behind it gave no answer, names it and asks again", async () => {
    const others = mockInvoke.getMockImplementation()!;
    let fails = true;
    mockInvoke.mockImplementation(async (cmd, args) => {
      if (cmd === "list_pending_tray" && fails) throw { kind: "DbError", message: "unreadable" };
      return others(cmd, args);
    });
    be.projects = [project("alpha", "s-drv", { driver_worked: false }), project("beta", null)];
    renderRelay("/relay");
    expect(await screen.findByText(/^No answer from the tray/, {}, { timeout: 4000 })).toBeInTheDocument();
    // Every project can be reached all the same.
    expect(shown()).toEqual(["alpha", "beta"]);
    expect(screen.getByRole("heading", { name: "Nothing known to wait · 2" })).toBeInTheDocument();
    expect(screen.queryByText("Ready")).toBeNull();
    expect(waits().getByText("not fully read")).toBeInTheDocument();
    expect(waits().queryByText("Nothing")).toBeNull();
    fails = false;
    fireEvent.click(screen.getByRole("button", { name: "Try again" }));
    expect(await waits().findByRole("link", { name: "2 cards" })).toBeInTheDocument();
  });

  it("says of one Driver whose state gave no answer so on its own project's card, and on no other", async () => {
    be.cardless = true;
    be.projects = [project("alpha", "s-drv"), project("beta", "s-b"), project("gamma", "s-g", { driver_worked: false })];
    be.created = [session("s-g", "gamma driver", "")];
    be.stuck = [{ session_id: "s-drv", kind: "unread", why: "unknown: a restart's record is in use" }];
    await desk();
    expect(await screen.findByRole("heading", { name: "Nothing known to wait · 1" })).toBeInTheDocument();
    expect(screen.getByRole("heading", { name: "Quiet · 2" })).toBeInTheDocument();
    expect(screen.getByRole("article", { name: "alpha" })).toHaveTextContent(/^alphaNot fully read$/);
    expect(screen.getByRole("article", { name: "beta" })).toHaveTextContent(/^betaAt rest$/);
    expect(screen.getByRole("article", { name: "gamma" })).toHaveTextContent(/^gammaReady$/);
    fireEvent.click(screen.getByRole("button", { name: "Not everything could be read" }));
    expect(screen.getByRole("alert")).toHaveTextContent("Could not be read: whether “alpha driver” can go on.");
    cleanup();

    // A read that is about all of them stays a word of all of them.
    be.stuck = [];
    be.stuckFail = true;
    renderRelay("/relay");
    expect(await screen.findByRole("button", { name: "Not everything could be read" }, { timeout: 4000 })).toBeInTheDocument();
    expect(screen.getByRole("heading", { name: "Nothing known to wait · 3" })).toBeInTheDocument();
    expect(screen.getAllByText("Not fully read")).toHaveLength(3);
  });

  it("heads the cards by what they are, also while the pointer keeps them where they stood", async () => {
    be.cardless = true;
    be.projects = [project("alpha", "s-drv"), project("beta", "s-b")];
    be.stuck = [{ session_id: "s-drv", kind: "unread", why: "unknown" }];
    await desk();
    await screen.findByRole("heading", { name: "Nothing known to wait · 1" });
    fireEvent.pointerEnter(document.querySelector(".rl-needs")!);
    be.stuck = [];
    expect(await screen.findAllByRole("heading", { name: "Quiet · 1" }, { timeout: 5000 })).toHaveLength(1);
    await waitFor(() => expect(screen.getAllByRole("heading", { name: "Quiet · 1" })).toHaveLength(2), { timeout: 5000 });
    fireEvent.pointerLeave(document.querySelector(".rl-needs")!);
    expect(await screen.findByRole("heading", { name: "Quiet · 2" })).toBeInTheDocument();
  }, 15_000);

  it("says that the projects could not be read rather than that there are none", async () => {
    be.projectsFail = true;
    renderRelay("/relay");
    expect(await screen.findByText(/^No answer from the projects/, {}, { timeout: 4000 })).toBeInTheDocument();
    expect(screen.queryByText("No project is registered yet.")).toBeNull();
    expect(shown()).toEqual([]);
  });

  it("names a session whose project could not be read apart from what belongs to none, and counts its card", async () => {
    be.projects = [project("alpha", "s-drv")];
    be.pending = [tray("s-1", "choice", "Which?"), tray("s-b", "choice", "Which?")];
    be.ownersFail = ["s-1"];
    renderRelay("/relay");
    const unread = await screen.findByText(/^Whose this session is could not be read/, {}, { timeout: 4000 });
    expect(unread).toHaveTextContent(/fix the parser #7 \(1 card\)$/);
    expect(waits().getByRole("link", { name: "2 cards" })).toBeInTheDocument();
    expect(card("No project").getByRole("link", { name: "1 card" })).toHaveAttribute("href", "/relay/unassigned/queue?card=c-s-b");
    expect(card("No project").getByRole("link", { name: "No project" })).toHaveAttribute("href", "/relay/unassigned");
    // It is no registration.
    expect(screen.getByRole("link", { name: "All projects (1)" })).toBeInTheDocument();
  });
});

describe("what the Desk counts for the user", () => {
  const only = async (halts: unknown[], pending: unknown[] = []) => {
    cleanup();
    be.halts = halts;
    be.pending = pending;
    await desk();
    return parts();
  };

  it("leaves a halt to the Driver that directs the session, unless that one cannot be woken", async () => {
    expect(await only([halt("s-1", directed())])).toEqual([]);
    expect(waits().getByText("Nothing")).toBeInTheDocument();
    expect(await only([halt("s-1", directed({ held: true }))])).toEqual([]);
    expect(await only([halt("s-1", directed({ held: true, cannot_be_woken: "no runtime" }))])).toEqual(["1 reply"]);
    expect(await only([halt("s-1")])).toEqual(["1 reply"]);
  });

  it("leaves a Driver at rest out, and counts the halt it declared, or its card once", async () => {
    expect(await only([halt("s-drv", { declared_by: "system", at_rest: true })])).toEqual([]);
    expect(await only([halt("s-drv")])).toEqual(["1 reply"]);
    expect(card("alpha").getByRole("link", { name: "1 reply" })).toHaveAttribute("href", "/relay/projects/alpha");
    expect(await only([halt("s-drv")], [tray("s-drv", "choice", "Which?")])).toEqual(["1 card"]);
  });
});

describe("what the Desk is kept to", () => {
  it("is kept by each part of what waits, and by a name, and is so again on the way back", async () => {
    be.pending = [tray("s-1", "choice", "Which?")];
    be.halts = [halt("s-b")];
    be.forYou = [forYouDoc(9, "s-b", "a-note")];
    const router = await desk();
    expect(parts()).toEqual(["1 card", "1 reply", "1 document"]);
    fireEvent.click(waits().getByRole("link", { name: "1 card" }));
    expect(shown()).toEqual(["alpha"]);
    expect(waits().getByRole("link", { name: "1 card" })).toHaveAttribute("aria-current", "page");
    fireEvent.click(waits().getByRole("link", { name: "1 document" }));
    expect(shown()).toEqual(["beta"]);
    fireEvent.click(card("beta").getByRole("link", { name: "beta" }));
    expect(await view().findByRole("heading", { level: 1, name: "beta" })).toBeInTheDocument();
    fireEvent.click(view().getByRole("link", { name: "Desk" }));
    expect(router.state.location.search).toBe("?show=documents");
    expect(shown()).toEqual(["beta"]);
    expect(card("beta").getByRole("link", { name: "beta" })).toHaveFocus();
    fireEvent.click(screen.getByRole("link", { name: "All projects (2)" }));
    fireEvent.change(screen.getByRole("searchbox", { name: "Find a project by its name" }), { target: { value: "ALP" } });
    expect(shown()).toEqual(["alpha"]);
    fireEvent.change(screen.getByRole("searchbox", { name: "Find a project by its name" }), { target: { value: "none such" } });
    expect(screen.getByText("No project here under this filter.")).toBeInTheDocument();
  });

  it("says for G how many sessions each project has, with the way to each group of them", async () => {
    be.runtime = [turnOf("s-b", 3)];
    const router = await desk("/relay/agents");
    expect(router.state.location.search).toBe("?show=sessions");
    expect(shown()).toHaveLength(2);
    const of = (name: string) => within(card(name).getByRole("group", { name: `Sessions of ${name}` }));
    expect(of("alpha").getByRole("link", { name: "1 session" })).toHaveAttribute("href", "/relay/projects/alpha/agents");
    expect(of("alpha").getByRole("link", { name: "1 your move" })).toHaveAttribute("href", "/relay/projects/alpha/agents#yours");
    const scrolled = vi.fn();
    Element.prototype.scrollIntoView = function () {
      scrolled((this as HTMLElement).dataset.state);
    };
    try {
      fireEvent.click(await of("beta").findByRole("link", { name: "1 working" }));
      await waitFor(() => expect(scrolled).toHaveBeenCalledWith("busy"));
      expect(scrolled).toHaveBeenCalledTimes(1);
    } finally {
      delete (Element.prototype as Partial<Element>).scrollIntoView;
    }
  });

  it("moves no card while the pointer or the focus is on them, and says what is new at once", async () => {
    be.cardless = true;
    await desk();
    expect(shown()).toEqual(["alpha", "beta"]);
    const waiting = () => screen.queryByRole("region", { name: "Projects: Waiting for you" });
    const ask = async () => {
      be.cardless = false;
      be.pending = [tray("s-b", "choice", "Which?")];
      act(() => fire("session:pending_choice", { session_id: "s-b", choice_id: "c-s-b" }));
      expect(await card("beta").findByRole("link", { name: "1 card" })).toBeInTheDocument();
    };
    fireEvent.pointerEnter(document.querySelector(".rl-needs")!);
    await ask();
    expect(waiting()).toBeNull();
    expect(shown()).toEqual(["alpha", "beta"]);
    card("alpha").getByRole("link", { name: "alpha" }).focus();
    fireEvent.pointerLeave(document.querySelector(".rl-needs")!);
    expect(waiting()).toBeNull();
    act(() => (document.activeElement as HTMLElement).blur());
    expect(waiting()).not.toBeNull();
    expect(shown()).toEqual(["beta", "alpha"]);
  });
});

it("holds no card by the focus that the way back gives", async () => {
  be.cardless = true;
  await desk();
  fireEvent.click(card("alpha").getByRole("link", { name: "alpha" }));
  fireEvent.click(await view().findByRole("link", { name: "Desk" }));
  expect(card("alpha").getByRole("link", { name: "alpha" })).toHaveFocus();
  be.cardless = false;
  be.pending = [tray("s-b", "choice", "Which?")];
  act(() => fire("session:pending_choice", { session_id: "s-b", choice_id: "c-s-b" }));
  expect(await screen.findByRole("region", { name: "Projects: Waiting for you" })).toBeInTheDocument();
});

describe("a project that is registered from the Desk", () => {
  it("opens the Library's own dialog and reads the projects again", async () => {
    await desk();
    fireEvent.click(screen.getByRole("button", { name: "Register a project" }));
    const dialog = within(await screen.findByRole("dialog"));
    be.projects = [...be.projects, project("gamma", null)];
    fireEvent.change(dialog.getByPlaceholderText(/name/i), { target: { value: "gamma" } });
    fireEvent.click(dialog.getByRole("button", { name: /^(Create|Register)/ }));
    expect(await screen.findByRole("article", { name: "gamma" })).toBeInTheDocument();
    expect(screen.getByText("“gamma” is registered.")).toHaveAttribute("role", "status");
    expect(calls("cl_create_project")).toHaveLength(1);
  });
});

it("steps over the Desk's projects with J and opens the focused one", async () => {
  await desk();
  fireEvent.keyDown(document.body, { key: "j" });
  expect(document.activeElement).toHaveTextContent("alpha");
  fireEvent.keyDown(document.activeElement!, { key: "j" });
  expect(document.activeElement).toHaveTextContent("beta");
  fireEvent.click(document.activeElement!);
  expect(await view().findByRole("heading", { level: 1, name: "beta" })).toBeInTheDocument();
  go("Queue");
});

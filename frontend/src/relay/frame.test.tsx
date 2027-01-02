import { act, cleanup, fireEvent, screen, waitFor, within } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";
import { be, calls, doc, fire, forYouDoc, go, mockInvoke, pane, project, ready, renderRelay, resize, session, stands, tray, view } from "./relayHarness";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn() }));
vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn() }));
vi.mock("@tauri-apps/plugin-notification", () => ({
  isPermissionGranted: vi.fn(async () => true),
  requestPermission: vi.fn(async () => "granted"),
  sendNotification: vi.fn(),
}));

const box = () => screen.getByLabelText("Message this Driver");
/** A document of `s-1` as the inventory lists it. */
const inventoried = (id: number, slug: string, over: Record<string, unknown> = {}) => ({
  id, session_id: "s-1", session_title: "fix the parser #7", session_closed: false, session_archived: false, slug,
  phase: null, for_you: false, done: false, settled: false, bytes: 10, updated_at: "2026-12-21T09:30:00Z", archived_version: false, ...over,
});
const change = () => act(() => fire("project:changed", {}));

describe("one destination for a project's Driver", () => {
  it.each([
    ["/relay/sessions/s-drv", "/relay/projects/alpha"],
    ["/relay/classic/sessions/s-drv", "/relay/projects/alpha"],
    ["/relay?radio=s-drv&pane=chat", "/relay/projects/alpha"],
    ["/relay?radio=s-drv&pane=log", "/relay/projects/alpha/log"],
    ["/relay?radio=s-drv&pane=cards", "/relay/projects/alpha/queue"],
    ["/relay?radio=s-drv&pane=docs", "/relay/projects/alpha/documents"],
    ["/relay?open=c-s-1", "/relay/projects/alpha/queue?card=c-s-1"],
    ["/relay?doc=9", "/relay/projects/alpha/documents"],
    ["/relay/sessions/s-drv?doc=plan", "/relay/projects/alpha/documents?session=s-drv&slug=plan"],
    ["/relay/sessions/s-drv?at=", "/relay/projects/alpha"],
    ["/relay/sessions/s-drv?at=x", "/relay/projects/alpha"],
    ["/relay/sessions/s-drv?when=x", "/relay/projects/alpha"],
  ])("leads %s to the project, and Back to where it was come from", async (link, to) => {
    be.docs = [doc("plan", "the text of the plan")];
    be.forYou = [forYouDoc(9, "s-1", "deploy-command")];
    const router = renderRelay("/relay/day");
    await act(() => router.navigate(link));
    await waitFor(() => expect(router.state.location.pathname + router.state.location.search).toBe(to));
    expect(screen.queryAllByLabelText("Message this Driver").length).toBeLessThanOrEqual(1);
    await act(() => router.navigate(-1));
    expect(router.state.location.pathname).toBe("/relay/day");
  });

  it.each([
    ["a Driver's", "s-drv", "?at=5", "record"],
    ["a worker's", "s-1", "?at=5", "record"],
    ["a worker's", "s-1", "?at=", "live"],
    ["a worker's", "s-1", "?at=x", "live"],
  ])("leaves %s session %s%s on its own page, as its %s", async (_, id, search, page) => {
    const others = mockInvoke.getMockImplementation()!;
    mockInvoke.mockImplementation(async (cmd, args) =>
      cmd === "get_session" ? session(id, "its title", "working") : cmd === "read_record_around" ? { lines: [], older: false, newer: false } : others(cmd, args),
    );
    const router = renderRelay(`/relay/sessions/${id}${search}`);
    await (page === "record"
      ? screen.findByText(/^A view of the record/)
      : screen.findByPlaceholderText("Message every participant of this session…"));
    expect(router.state.location.pathname + router.state.location.search).toBe(`/relay/sessions/${id}${search}`);
    expect(screen.queryAllByRole("textbox")).toHaveLength(page === "record" ? 0 : 1);
    expect(screen.queryByLabelText("Message this Driver")).toBeNull();
  });

  it("draws no conversation before the registry has answered, and then only the project's", async () => {
    let answer = () => {};
    const late = new Promise<void>((done) => (answer = done));
    const others = mockInvoke.getMockImplementation()!;
    mockInvoke.mockImplementation(async (cmd, args) => (cmd === "list_projects" ? late.then(() => others(cmd, args)) : others(cmd, args)));
    const router = renderRelay("/relay/sessions/s-drv");
    expect(await screen.findByText("Reading whose session this is…")).toBeInTheDocument();
    expect(screen.getByRole("link", { name: "To the Desk" })).toBeInTheDocument();
    expect(screen.queryByRole("textbox")).toBeNull();
    await act(async () => answer());
    await ready();
    expect(router.state.location.pathname).toBe("/relay/projects/alpha");
  });

  it("says when the registry could not be read, and asks again", async () => {
    be.projectsFail = true;
    renderRelay("/relay/sessions/s-drv");
    expect(await screen.findByText(/^Could not read whose session this is/, {}, { timeout: 4000 })).toHaveAttribute("role", "alert");
    be.projectsFail = false;
    fireEvent.click(screen.getByRole("button", { name: "Try again" }));
    await ready();
  });

  it.each(["/relay?open=c-s-1", "/relay?doc=9"])("leads %s nowhere before the registry has answered", async (link) => {
    be.forYou = [forYouDoc(9, "s-1", "deploy-command")];
    let answer = () => {};
    const late = new Promise<void>((done) => (answer = done));
    const others = mockInvoke.getMockImplementation()!;
    mockInvoke.mockImplementation(async (cmd, args) => (cmd === "list_projects" ? late.then(() => others(cmd, args)) : others(cmd, args)));
    const router = renderRelay(link);
    await waitFor(() => expect(calls("get_session_project_info").length).toBeGreaterThan(0));
    await act(() => new Promise((r) => setTimeout(r, 20)));
    expect(router.state.location.pathname).toBe("/relay");
    expect(screen.getByText(/^Reading/)).toBeInTheDocument();
    await act(async () => answer());
    await waitFor(() => expect(router.state.location.pathname).toMatch(/^\/relay\/projects\/alpha\//));
  });

  it.each(["/relay?open=c-s-1", "/relay?doc=9"])("says for %s when the registry could not be read", async (link) => {
    be.forYou = [forYouDoc(9, "s-1", "deploy-command")];
    be.projectsFail = true;
    const router = renderRelay(link);
    expect(await screen.findByText(/^Could not read/, {}, { timeout: 4000 })).toHaveAttribute("role", "alert");
    expect(router.state.location.pathname).toBe("/relay");
    be.projectsFail = false;
    fireEvent.click(screen.getByRole("button", { name: "Try again" }));
    await waitFor(() => expect(router.state.location.pathname).toMatch(/^\/relay\/projects\/alpha\//));
  });

  it("says that a project is not registered rather than open another", async () => {
    renderRelay("/relay/projects/gamma");
    expect(await screen.findByText("No project “gamma” is registered.")).toBeInTheDocument();
    expect(screen.queryByRole("textbox")).toBeNull();
  });
});

describe("a Driver that is replaced", () => {
  it("keeps what is typed for the old one, sends nothing to the new one, and opens it on a click only", async () => {
    be.controllers.push({ session_id: "s-b", slugs: ["driver"], last: [] });
    renderRelay();
    await ready();
    fireEvent.change(box(), { target: { value: "for the first" } });
    be.projects = [project("alpha", "s-b"), project("beta", null)];
    change();
    expect(await view().findByText(/^Another Driver has taken this one's place\./)).toBeInTheDocument();
    expect(view().getByText("This project has a new Driver.")).toHaveAttribute("role", "alert");
    expect(box()).toHaveValue("for the first");
    fireEvent.submit(box().closest("form")!);
    expect(calls("broadcast_message")).toHaveLength(0);
    fireEvent.click(view().getAllByRole("button", { name: "Open the new Driver" })[0]!);
    await waitFor(() => expect(box()).toHaveValue(""));
    fireEvent.change(box(), { target: { value: "for the second" } });
    fireEvent.submit(box().closest("form")!);
    await waitFor(() => expect(calls("broadcast_message").map(([, a]) => a)).toEqual([{ sessionId: "s-b", text: "for the second" }]));
  });

  it("says so where bot-hq has none yet, and draws the one that comes", async () => {
    be.projects = [project("alpha", null), project("beta", null)];
    renderRelay();
    expect(await view().findByText("bot-hq has no Driver for this project yet. It makes one by itself.")).toBeInTheDocument();
    expect(stands()).toHaveTextContent("No Driver yet");
    expect(screen.queryByLabelText("Message this Driver")).toBeNull();
    be.projects = [project("alpha", "s-drv"), project("beta", null)];
    change();
    await ready();
  });
});

describe("the view's two shapes", () => {
  it("shows one surface at a time where there is no room for two, the hidden conversation out of the order of focus", async () => {
    resize(1000);
    renderRelay();
    await ready();
    const typed = box();
    fireEvent.change(typed, { target: { value: "half a thought" } });
    expect(document.querySelector(".rl-tuned")).toBeNull();
    go("Queue");
    expect(typed.closest("[hidden]")).not.toBeNull();
    expect(screen.queryByRole("textbox", { name: "Message this Driver" })).toBeNull();
    const more = screen.getByRole("combobox", { name: "More of this project" });
    expect(within(more).getAllByRole("option").map((o) => o.textContent?.replace(/ \(.*/, ""))).toEqual([
      "More…", "Sessions & agents", "Documents", "Library", "Standing", "Log", "Watches", "Control",
    ]);
    resize(1099);
    go("Driver");
    expect(box()).toBe(typed);
    expect(typed).toHaveValue("half a thought");
    resize(1100, 600);
    expect(box()).toBe(typed);
    expect(pane().getByRole("tab", { name: "Standing", selected: true })).toBeInTheDocument();
    resize(1100, 599);
    expect(document.querySelector(".rl-tuned")).toBeNull();
  });

  it("changes only the transcript between Lines and Everything, over the same box", async () => {
    renderRelay();
    await ready();
    const typed = box();
    fireEvent.change(typed, { target: { value: "half a thought" } });
    fireEvent.click(view().getByRole("button", { name: "Everything" }));
    expect(await view().findByRole("region", { name: "The whole transcript" })).toBeInTheDocument();
    expect(view().queryByLabelText("Chat with this Driver")).toBeNull();
    expect(screen.getAllByRole("textbox")).toEqual([typed]);
    expect(typed).toHaveValue("half a thought");
    fireEvent.click(view().getByRole("button", { name: "Lines" }));
    expect(view().getByLabelText("Chat with this Driver")).toBeInTheDocument();
    expect(box()).toBe(typed);
  });
});

describe("what belongs where", () => {
  it("counts a session in its own project, and only names it where its Driver directs it from", async () => {
    be.drivers = [{ session_id: "s-b", driver: "s-drv" }];
    be.pending = [tray("s-b", "choice", "Which colour?")];
    const router = renderRelay();
    await ready();
    const away = within(await view().findByRole("region", { name: "Directed in other projects" }));
    expect(away.getByRole("link")).toHaveTextContent(/^In beta\s*beta chore$/);
    expect(view().getByRole("link", { name: /^Queue ?0$/ })).toBeInTheDocument();
    await act(() => router.navigate("/relay/projects/beta"));
    expect(await view().findByRole("link", { name: /^Queue ?1$/ })).toBeInTheDocument();
  });

  it("has a page for what belongs to no project, without a conversation or a Library", async () => {
    be.projects = [project("alpha", "s-drv")];
    be.pending = [tray("s-b", "choice", "Which colour?")];
    renderRelay("/relay/unassigned");
    fireEvent.click(await view().findByRole("button", { name: /Which colour\?/ }));
    expect(await view().findByRole("region", { name: /^Question from/ })).toBeInTheDocument();
    expect(screen.queryByLabelText("Message this Driver")).toBeNull();
    expect(view().queryByRole("link", { name: "Library" })).toBeNull();
  });
});

it("places a session by the registry again once its folder is registered", async () => {
  be.projects = [project("alpha", "s-drv")];
  be.pending = [tray("s-b", "choice", "Which colour?")];
  // The backend has no project for its folder before.
  const others = mockInvoke.getMockImplementation()!;
  mockInvoke.mockImplementation(async (cmd, args) =>
    cmd === "get_session_project_info" && (args as { sessionId: string }).sessionId === "s-b" && be.projects.length === 1
      ? { project: null, provenance: "none" }
      : others(cmd, args));
  const router = renderRelay("/relay/unassigned/queue");
  expect(await view().findByRole("button", { name: /Which colour/ })).toBeInTheDocument();
  be.projects = [project("alpha", "s-drv"), project("beta", null)];
  await change();
  await waitFor(() => expect(view().queryByRole("button", { name: /Which colour/ })).toBeNull());
  await act(() => router.navigate("/relay/projects/beta/queue"));
  expect(await view().findByRole("button", { name: /Which colour/ })).toBeInTheDocument();
});

it("keeps the sessions of no project listed when the last open one closes", async () => {
  be.projects = [project("alpha", "s-drv")];
  const others = mockInvoke.getMockImplementation()!;
  let closed = false;
  mockInvoke.mockImplementation(async (cmd, args) => {
    const got = await others(cmd, args);
    if (cmd === "list_sessions" && closed) return (got as { id: string }[]).filter((s) => s.id !== "s-b");
    if (cmd === "list_closed_sessions") return closed ? [{ ...session("s-b", "beta chore", "done"), closed_at: "2026-12-21T12:00:00Z" }] : [];
    return got;
  });
  renderRelay("/relay/unassigned/agents");
  expect(await view().findByRole("link", { name: /beta chore/ })).toBeInTheDocument();
  fireEvent.click(view().getByRole("button", { name: /^Closed sessions/ }));
  closed = true;
  act(() => fire("session:closed", { session_id: "s-b" }));
  expect(await view().findByRole("link", { name: /beta chore.*closed/ })).toBeInTheDocument();
  expect(view().getByRole("heading", { name: "Planner tasks" })).toBeInTheDocument();
  // Nothing open is left, which is for Standing and the Queue to say.
  for (const part of [/^Standing/, /^Queue/]) {
    fireEvent.click(view().getByRole("link", { name: part }));
    expect(await view().findByText("Everything that is open belongs to a project.")).toBeInTheDocument();
  }
});

describe("a session that moves to another project while another read is under way", () => {
  /** `s-1` becomes beta's; the project of a session that has just come stays unread. */
  const move = async () => {
    be.created = [session("s-new", "just begun", "x")];
    be.projectOfNew = new Promise(() => {});
    be.moved = { "s-1": "beta" };
    await act(async () => fire("session:list_changed", {}));
    await waitFor(() => expect(calls("get_session_project_info").some(([, a]) => (a as { sessionId: string }).sessionId === "s-new")).toBe(true));
  };

  it("takes its card out of the old project's Queue, and the open one with it", async () => {
    renderRelay("/relay/projects/alpha/queue?card=c-s-1");
    expect(await view().findByRole("button", { name: /^Approve/ })).toBeInTheDocument();
    await move();
    await waitFor(() => expect(view().queryByRole("button", { name: /^Approve/ })).toBeNull());
    expect(view().queryByRole("button", { name: /Push the branch/ })).toBeNull();
    expect(view().getByRole("link", { name: /^Queue ?1$/ })).toBeInTheDocument();
    go("Driver");
    go("Queue");
    expect(view().getByRole("button", { name: /Which slice next/ })).toBeInTheDocument();
    expect(view().queryByRole("button", { name: /Push the branch/ })).toBeNull();
  });

  it("takes its documents out of the old project's", async () => {
    be.forYou = [forYouDoc(9, "s-1", "deploy-command"), forYouDoc(8, "s-drv", "a-draft")];
    renderRelay("/relay/projects/alpha/documents");
    expect(await view().findByRole("button", { name: "Done: deploy-command" })).toBeInTheDocument();
    await move();
    await waitFor(() => expect(view().queryByRole("button", { name: "Done: deploy-command" })).toBeNull());
    expect(view().getByRole("button", { name: "Done: a-draft" })).toBeInTheDocument();
  });

  it("takes its Pause, Resume and Close out of the old project's Control", async () => {
    renderRelay("/relay/projects/alpha/control");
    fireEvent.click(await view().findByRole("button", { name: /fix the parser/ }));
    const its = () => view().queryByRole("button", { name: /^Close/ });
    await waitFor(() => expect(its()).toBeInTheDocument());
    await move();
    await waitFor(() => expect(its()).toBeNull());
    expect(view().queryByRole("button", { name: /fix the parser/ })).toBeNull();
  });

  it("offers none of its settled documents to be put back in the old project", async () => {
    const at = new Date().toISOString();
    be.takenDocs = ["s-1", "s-drv"].map((session_id, id) => ({
      id, session_id, audit_id: id + 1, slug: `${session_id}-draft`, source_slug: "lead", source_session: "alpha",
      why: "sent", at, expires_at: new Date(Date.now() + 60_000).toISOString(),
    }));
    renderRelay("/relay/projects/alpha/documents");
    fireEvent.click(await view().findByRole("button", { name: "Taken off · 2" }));
    expect(view().getByRole("button", { name: "Put it back: s-1-draft" })).toBeInTheDocument();
    await move();
    await waitFor(() => expect(view().queryByRole("button", { name: "Put it back: s-1-draft" })).toBeNull());
    expect(view().getByRole("button", { name: "Put it back: s-drv-draft" })).toBeInTheDocument();
  });

  it("takes the box that answers its halt out of the old project's Standing", async () => {
    resize(1000);
    be.cardless = true;
    be.halts = [{ session_id: "s-1", reason: "Which way?", kind: "mark_awaiting_user", declared_by: "hands", declared_at: new Date().toISOString(), wake_at: null }];
    renderRelay("/relay/projects/alpha/standing");
    fireEvent.click(await view().findByRole("button", { name: /fix the parser/ }));
    expect(await view().findByRole("textbox")).toBeInTheDocument();
    await move();
    await waitFor(() => expect(view().queryByRole("textbox")).toBeNull());
  });
});

describe("a document's own page", () => {
  const text = () => screen.queryByText(/^the text of/);
  const page = (project: string, session: string) => `/relay/projects/${project}/documents?session=${session}&slug=plan`;

  it("draws nothing of a document of another project, and leads to it there", async () => {
    be.docs = [doc("plan", "the text of the Driver's")];
    be.workerDocs = [{ ...doc("plan", "the text of a worker's"), session_id: "s-b" }];
    const router = renderRelay(page("alpha", "s-b"));
    expect(await view().findByText(/This document belongs to beta\./)).toBeInTheDocument();
    expect(calls("session_doc_read")).toHaveLength(0);
    expect(calls("session_doc_list").filter(([, a]) => (a as { sessionId: string }).sessionId === "s-b")).toHaveLength(0);
    expect(text()).toBeNull();
    fireEvent.click(view().getByRole("link", { name: "Open it there" }));
    expect(await screen.findByText("the text of a worker's")).toBeInTheDocument();
    expect(router.state.location.pathname).toBe("/relay/projects/beta/documents");
  });

  it("keeps the phase document its address names, whatever phase the session is in or comes to", async () => {
    be.workerDocs = ["plan", "apply", "verify"].map((of, i) => ({ ...doc(of, `the text of ${of}`), id: i + 1, session_id: "s-1", phase: of }) as never);
    let phase = "apply";
    let answer = () => {};
    const late = new Promise<void>((done) => (answer = done));
    const others = mockInvoke.getMockImplementation()!;
    mockInvoke.mockImplementation(async (cmd, args) => (cmd === "get_session_phase" ? late.then(() => phase) : others(cmd, args)));
    renderRelay(page("alpha", "s-1"));
    expect(await screen.findByText("the text of plan")).toBeInTheDocument();
    await act(async () => answer());
    await act(() => new Promise((r) => setTimeout(r, 20)));
    expect(text()).toHaveTextContent("the text of plan");
    phase = "verify";
    const asked = calls("get_session_phase").length;
    act(() => fire("session:phase_changed", { session_id: "s-1", phase }));
    await waitFor(() => expect(calls("get_session_phase").length).toBeGreaterThan(asked));
    await act(() => new Promise((r) => setTimeout(r, 20)));
    expect(text()).toHaveTextContent("the text of plan");
  });

  it("shows a reviewer's notes first when they are what was chosen", async () => {
    be.workerDocs = ["verify", "verify-eyes"].map((of, i) => ({ ...doc(of, `the text of ${of}`), id: i + 1, session_id: "s-1", phase: "verify" }) as never);
    renderRelay(page("alpha", "s-1").replace("slug=plan", "slug=verify-eyes"));
    await screen.findByText("the text of verify");
    expect(screen.getAllByText(/^the text of/).map((el) => el.textContent)).toEqual(["the text of verify-eyes", "the text of verify"]);
  });

  it("asks whose a closed session is, and says when that could not be read", async () => {
    be.workerDocs = [{ ...doc("plan", "the text of a worker's"), session_id: "s-old" }];
    be.ownersFail = ["s-old"];
    renderRelay(page("alpha", "s-old"));
    expect(await view().findByText(/^Which project this document belongs to could not be read/, {}, { timeout: 4000 })).toHaveAttribute("role", "alert");
    expect(calls("session_doc_read")).toHaveLength(0);
    be.ownersFail = [];
    fireEvent.click(view().getAllByRole("button", { name: "Try again" }).at(-1)!);
    expect(await screen.findByText("the text of a worker's")).toBeInTheDocument();
  });
});

describe("the inventory of documents", () => {
  it("lists by session, closed and archived ones said, versions under History, and tells two of one name apart", async () => {
    const old = { session_id: "s-old", session_title: "an older one", session_closed: true, session_archived: true };
    be.inventory = [inventoried(1, "plan"), inventoried(2, "plan@1", { archived_version: true }), inventoried(3, "plan", old)];
    renderRelay("/relay/projects/alpha/documents");
    const mine = within(await view().findByRole("region", { name: "Documents of fix the parser #7" }));
    const theirs = within(view().getByRole("region", { name: "Documents of an older one" }));
    expect(theirs.getByText("Closed")).toBeInTheDocument();
    expect(theirs.getByText("Archived")).toBeInTheDocument();
    expect(mine.queryByText("Closed")).toBeNull();
    expect(mine.getByRole("link", { name: /^plan/ })).toHaveAttribute("href", "/relay/projects/alpha/documents?session=s-1&slug=plan");
    expect(theirs.getByRole("link", { name: /^plan/ })).toHaveAttribute("href", "/relay/projects/alpha/documents?session=s-old&slug=plan");
    fireEvent.click(mine.getByRole("button", { name: /History/ }));
    expect(mine.getByRole("link", { name: /^plan@1/ })).toBeInTheDocument();
    // Only names were read.
    expect(calls("session_doc_read")).toHaveLength(0);
  });

  it("reads the next page on a click, counts over all of them, and says when a page fails", async () => {
    const others = mockInvoke.getMockImplementation()!;
    let fails = true;
    mockInvoke.mockImplementation(async (cmd, args) => {
      if (cmd !== "list_project_documents") return others(cmd, args);
      const before = (args as { before: unknown }).before;
      if (before && fails) throw { kind: "DbError", message: "unreadable" };
      return { items: [inventoried(before ? 1 : 2, before ? "the-first" : "the-last")], next: before ? null : { updated_at: "x", id: 2 }, total: 201, open_for_you: 0 };
    });
    renderRelay("/relay/projects/alpha/documents");
    expect(await view().findByRole("button", { name: "All · 201" })).toBeInTheDocument();
    fireEvent.click(await view().findByRole("button", { name: /Older/ }));
    expect(await view().findByText(/could not be read to its end/)).toBeInTheDocument();
    expect(view().getByRole("link", { name: /^the-last/ })).toBeInTheDocument();
    fails = false;
    fireEvent.click(view().getByRole("button", { name: "Try again" }));
    expect(await view().findByRole("link", { name: /^the-first/ })).toBeInTheDocument();
  });
});

describe("the way back to a list", () => {
  const where = (router: ReturnType<typeof renderRelay>) => router.state.location.pathname + router.state.location.search;
  const fold = (name: RegExp) => view().findByRole("button", { name });

  it("finds the documents as they stood: what they are kept to, History open, each project's own", async () => {
    be.workerDocs = [{ ...doc("plan@1", "the text of a version"), session_id: "s-1" }];
    be.inventory = [inventoried(1, "plan", { for_you: true }), inventoried(2, "plan@1", { archived_version: true, for_you: true })];
    const router = renderRelay("/relay/projects/alpha/documents");
    fireEvent.click(await fold(/^History/));
    fireEvent.click(view().getByRole("button", { name: "For you" }));
    // The other list of the two is another one.
    expect(await fold(/^History/)).toHaveAttribute("aria-expanded", "false");
    fireEvent.click(await fold(/^History/));
    fireEvent.click(view().getByRole("link", { name: /^plan@1/ }));
    expect(await screen.findByText("the text of a version")).toBeInTheDocument();
    expect(where(router)).toBe("/relay/projects/alpha/documents?session=s-1&slug=plan%401&show=foryou");
    fireEvent.click(view().getByRole("link", { name: "Back to the documents" }));
    expect(where(router)).toBe("/relay/projects/alpha/documents?show=foryou");
    expect(await view().findByRole("link", { name: /^plan@1/ })).toBeInTheDocument();
    expect(view().getByRole("button", { name: "For you" })).toHaveAttribute("aria-pressed", "true");
    // Closed by hand it stays closed.
    fireEvent.click(await fold(/^History/));
    fireEvent.click(view().getByRole("link", { name: /^plan/ }));
    fireEvent.click(await view().findByRole("link", { name: "Back to the documents" }));
    expect(await fold(/^History/)).toHaveAttribute("aria-expanded", "false");
    await act(() => router.navigate("/relay/projects/beta/documents"));
    expect(await fold(/^History/)).toHaveAttribute("aria-expanded", "false");
  });

  it.each([
    ["the Driver's, read in place", "s-drv", "a draft of it"],
    ["a worker's, read in place", "s-1", "a draft of it"],
    ["the Driver's, taken off the list", "s-drv", "Taken off"],
  ])("keeps to what is for the user behind a document of %s", async (_, id, from) => {
    be.docs = [doc("draft", "the text of it")];
    be.workerDocs = [{ ...doc("draft", "the text of it"), session_id: "s-1" }];
    const taken = from === "Taken off";
    be.forYou = taken ? [] : [{ ...forYouDoc(9, id, "draft"), first_line: from }];
    be.takenDocs = !taken ? [] : [{
      id: 9, session_id: id, audit_id: 1, slug: "draft", source_slug: "lead", source_session: "s-drv", why: "sent",
      at: new Date().toISOString(), expires_at: new Date(Date.now() + 60_000).toISOString(),
    }];
    const others = mockInvoke.getMockImplementation()!;
    mockInvoke.mockImplementation(async (cmd, args) => (cmd === "get_session" ? session(id, "its title", "working") : others(cmd, args)));
    const router = renderRelay("/relay/projects/alpha/documents?show=foryou");
    fireEvent.click(await view().findByRole("button", { name: new RegExp(from) }));
    fireEvent.click(await view().findByRole("link", { name: taken ? /^draft ·/ : "its session's page" }));
    await screen.findByText("the text of it");
    // It is rewritten meanwhile: on the way back stands what was read, and Done waits.
    be.forYou = be.forYou.map((d) => ({ ...d, body: "another text", updated_at: "2026-12-21T13:00:00Z" }));
    await act(async () => fire("session:doc_changed", { session_id: id, slug: "draft" }));
    fireEvent.click(await screen.findByRole("link", { name: id === "s-1" ? "Back to alpha" : "Back to the documents" }));
    expect(where(router)).toBe("/relay/projects/alpha/documents?show=foryou");
    // What was open there is open, in both of its lists.
    for (const list of ["For you", /^All/]) {
      fireEvent.click(view().getByRole("button", { name: list }));
      expect(await view().findByRole("button", { name: new RegExp(taken ? "^Taken off" : "^draft") })).toHaveAttribute("aria-expanded", "true");
    }
    if (taken) return;
    expect(view().getByText("the whole of draft")).toBeInTheDocument();
    await waitFor(() => expect(view().getByRole("button", { name: "Done: draft" })).toBeDisabled());
    expect(calls("read_action_item")).toHaveLength(1);
    // Closed and opened by hand it is read anew.
    fireEvent.click(view().getByRole("button", { name: /^draft/ }));
    fireEvent.click(view().getByRole("button", { name: /^draft/ }));
    expect(await view().findByText("another text")).toBeInTheDocument();
    await waitFor(() => expect(view().getByRole("button", { name: "Done: draft" })).toBeEnabled());
  });

  it("is where the user was in a text read in place, not at its row", async () => {
    // A row stands 500 px down the pane: one that opens is brought to its top.
    const box = vi.spyOn(HTMLElement.prototype, "getBoundingClientRect").mockImplementation(function (this: HTMLElement) {
      return { top: this.tagName === "LI" ? 500 : 0, left: 0, width: 0, bottom: 0, height: 0 } as DOMRect;
    });
    try {
      be.docs = [doc("draft", "the text of it")];
      be.forYou = [forYouDoc(9, "s-drv", "draft")];
      renderRelay("/relay/projects/alpha/documents");
      const pane = () => document.querySelector<HTMLElement>(".rl-tuned .rl-rscroll")!;
      fireEvent.click(await view().findByRole("button", { name: /^draft/ }));
      await view().findByText("the whole of draft");
      expect(pane().scrollTop).toBeGreaterThan(0);
      pane().scrollTop = 1234;
      fireEvent.scroll(pane());
      fireEvent.click(view().getByRole("link", { name: "its session's page" }));
      fireEvent.click(await view().findByRole("link", { name: "Back to the documents" }));
      expect(await view().findByText("the whole of draft")).toBeInTheDocument();
      await act(() => new Promise((r) => setTimeout(r, 20)));
      expect(pane().scrollTop).toBe(1234);
    } finally {
      box.mockRestore();
    }
  });

  it("brings the row an address asks for to the top, wherever the list was left", async () => {
    const box = vi.spyOn(HTMLElement.prototype, "getBoundingClientRect").mockImplementation(function (this: HTMLElement) {
      return { top: this.tagName === "LI" ? 500 - (this.closest(".rl-rscroll")?.scrollTop ?? 0) : 0, left: 0, width: 0, bottom: 0, height: 0 } as DOMRect;
    });
    try {
      be.forYou = [forYouDoc(9, "s-1", "draft")];
      const router = renderRelay("/relay/projects/alpha/documents");
      const pane = () => document.querySelector<HTMLElement>(".rl-tuned .rl-rscroll")!;
      fireEvent.click(await view().findByRole("button", { name: /^draft/ }));
      await view().findByText("the whole of draft");
      pane().scrollTop = 9000;
      fireEvent.scroll(pane());
      for (const [address, top] of [["?doc=9", 500], ["", 500]] as const) {
        await act(() => router.navigate("/relay/projects/alpha/queue"));
        await act(() => router.navigate(`/relay/projects/alpha/documents${address}`));
        await view().findByText("the whole of draft");
        await act(() => new Promise((r) => setTimeout(r, 20)));
        expect(pane().scrollTop).toBe(top);
        fireEvent.scroll(pane());
      }
    } finally {
      box.mockRestore();
    }
  });

  it("keeps the text of the one open row alone, and reads anew what is opened", async () => {
    be.forYou = [forYouDoc(9, "s-1", "first"), forYouDoc(8, "s-1", "second")];
    const router = renderRelay("/relay/projects/alpha/documents");
    const row = (name: string) => view().findByRole("button", { name: new RegExp(`^${name}`) });
    const rewrite = (id: number, body: string) => (be.forYou = be.forYou.map((d) => (d.id === id ? { ...d, body } : d)));
    const reads = (id: number) => calls("read_action_item").filter(([, a]) => (a as { id: number }).id === id).length;
    const leave = () => act(() => router.navigate("/relay/projects/alpha/queue"));
    fireEvent.click(await row("first"));
    await view().findByText("the whole of first");
    await leave();
    rewrite(9, "first, again");
    // An address takes its place.
    await act(() => router.navigate("/relay/projects/alpha/documents?doc=8"));
    await view().findByText("the whole of second");
    // So does the same address, asked for again.
    rewrite(8, "second, again");
    await act(() => router.navigate("/relay/projects/alpha/documents?doc=8"));
    expect(await view().findByText("second, again")).toBeInTheDocument();
    fireEvent.click(await row("first"));
    expect(await view().findByText("first, again")).toBeInTheDocument();
    expect(reads(9)).toBe(2);
    // Another row does.
    fireEvent.click(await row("second"));
    await waitFor(() => expect(reads(8)).toBe(3));
    rewrite(9, "first, a third time");
    fireEvent.click(await row("first"));
    expect(await view().findByText("first, a third time")).toBeInTheDocument();
    // And Done does, which takes the row away.
    await waitFor(() => expect(view().getByRole("button", { name: "Done: first" })).toBeEnabled());
    fireEvent.click(view().getByRole("button", { name: "Done: first" }));
    const undone = await view().findByRole("button", { name: "Not done" });
    rewrite(9, "first, at last");
    fireEvent.click(undone);
    expect(await view().findByText("first, at last")).toBeInTheDocument();
    expect(view().queryByText("first, a third time")).toBeNull();
  });

  it("leaves Day its own read of a document that is kept open in its project", async () => {
    be.forYou = [forYouDoc(9, "s-1", "draft")];
    const router = renderRelay("/relay/projects/alpha/documents");
    fireEvent.click(await view().findByRole("button", { name: /^draft/ }));
    await view().findByText("the whole of draft");
    be.forYou = be.forYou.map((d) => ({ ...d, body: "another text", updated_at: "2026-12-21T13:00:00Z" }));
    await act(async () => fire("session:doc_changed", { session_id: "s-1", slug: "draft" }));
    await act(() => router.navigate("/relay/day"));
    fireEvent.click(await screen.findByRole("button", { name: /^draft/ }));
    expect(await screen.findByText("another text")).toBeInTheDocument();
    expect(screen.queryByText("the whole of draft")).toBeNull();
  });

  it("opens the document an address asks for rather than the one that was open", async () => {
    be.forYou = [forYouDoc(9, "s-1", "first"), forYouDoc(8, "s-1", "second")];
    const router = renderRelay("/relay/projects/alpha/documents");
    fireEvent.click(await view().findByRole("button", { name: /^first/ }));
    await act(() => router.navigate("/relay/projects/alpha/queue"));
    await act(() => router.navigate("/relay/projects/alpha/documents?doc=8"));
    expect(await view().findByRole("button", { name: /^second/ })).toHaveAttribute("aria-expanded", "true");
    expect(view().getByRole("button", { name: /^first/ })).toHaveAttribute("aria-expanded", "false");
    await act(() => router.navigate("/relay/projects/alpha/queue"));
    await act(() => router.navigate("/relay/projects/alpha/documents"));
    expect(await view().findByRole("button", { name: /^second/ })).toHaveAttribute("aria-expanded", "true");
  });

  it.each([
    ["a worker's document, by its link,", "s-1", "Back to alpha"],
    ["a worker's document, by the window's history,", "s-1", null],
    ["the Driver's document, by its link,", "s-drv", "Back to the documents"],
    ["the Driver's document, by the window's history,", "s-drv", null],
  ])("is from %s as the list stood, also where an address had asked for a document", async (_, id, back) => {
    const box = vi.spyOn(HTMLElement.prototype, "getBoundingClientRect").mockImplementation(function (this: HTMLElement) {
      return { top: this.tagName === "LI" ? 500 - (this.closest(".rl-rscroll")?.scrollTop ?? 0) : 0, left: 0, width: 0, bottom: 0, height: 0 } as DOMRect;
    });
    try {
      be.docs = [doc("first", "its own page"), doc("second", "its own page")];
      be.workerDocs = be.docs.map((d) => ({ ...d, session_id: "s-1" }));
      be.forYou = [forYouDoc(9, id, "first"), forYouDoc(8, id, "second")];
      const others = mockInvoke.getMockImplementation()!;
      mockInvoke.mockImplementation(async (cmd, args) => (cmd === "get_session" ? session(id, "its title", "working") : others(cmd, args)));
      const router = renderRelay("/relay/day");
      await act(() => router.navigate("/relay?doc=9"));
      const pane = () => document.querySelector<HTMLElement>(".rl-tuned .rl-rscroll")!;
      const goAndReturn = async () => {
        fireEvent.click(view().getByRole("link", { name: "its session's page" }));
        await screen.findByText("its own page");
        if (back) fireEvent.click(screen.getByRole("link", { name: back }));
        else await act(() => router.navigate(-1));
        await view().findByRole("button", { name: /^first/ });
        await act(() => new Promise((r) => setTimeout(r, 20)));
      };
      // The text it asked for was read down to here.
      await view().findByText("the whole of first");
      expect(pane().scrollTop).toBe(500);
      pane().scrollTop = 1234;
      fireEvent.scroll(pane());
      await goAndReturn();
      expect(view().getByText("the whole of first")).toBeInTheDocument();
      expect(pane().scrollTop).toBe(1234);
      // And here another one was opened after it.
      fireEvent.click(view().getByRole("button", { name: /^second/ }));
      await view().findByText("the whole of second");
      pane().scrollTop = 2345;
      fireEvent.scroll(pane());
      await goAndReturn();
      expect(view().getByText("the whole of second")).toBeInTheDocument();
      expect(view().getByRole("button", { name: /^first/ })).toHaveAttribute("aria-expanded", "false");
      expect(pane().scrollTop).toBe(2345);
      // Asked for anew, it is opened anew.
      await act(() => router.navigate("/relay?doc=9"));
      expect(await view().findByText("the whole of first")).toBeInTheDocument();
      expect(pane().scrollTop).toBe(500);
    } finally {
      box.mockRestore();
    }
  });

  it.each([
    ["had not ended", "what stands under it", 1234],
    ["had not ended", "what stands over it", 100],
    ["had failed", "what stands under it", 1234],
    ["had failed", "what stands over it", 100],
  ])("is where the user was also at a row whose read %s, with %s in view", async (read, _, left) => {
    // The row stands 500 px down the list, and its text, once read, is 5000 px
    // long; the line that it could not be read is longer than the one it is read.
    const LONG = 5000, SHORT = 40, FAILED = 60;
    const box = vi.spyOn(HTMLElement.prototype, "getBoundingClientRect").mockImplementation(function (this: HTMLElement) {
      const text = this.classList.contains("rl-doc");
      const top = text || this.tagName === "LI" ? (text ? 530 : 500) - (this.closest(".rl-rscroll")?.scrollTop ?? 0) : 0;
      const height = !text ? 0 : this.textContent!.includes("the whole of draft") ? LONG : this.textContent!.includes("Could not read") ? FAILED : SHORT;
      return { top, left: 0, width: 0, bottom: top + height, height } as DOMRect;
    });
    try {
      let failing = read === "had failed", come = () => {};
      const comes = new Promise<void>((done) => (come = done));
      be.forYou = [forYouDoc(9, "s-1", "draft")];
      const others = mockInvoke.getMockImplementation()!;
      mockInvoke.mockImplementation(async (cmd, args) => {
        if (cmd === "read_action_item" && failing) throw new Error("no answer");
        if (cmd === "read_action_item") await comes;
        return others(cmd, args);
      });
      // A read is tried a second time by itself.
      const failed = () => view().findByText(/^Could not read the document/, {}, { timeout: 4000 });
      const router = renderRelay("/relay/projects/alpha/documents");
      const pane = () => document.querySelector<HTMLElement>(".rl-tuned .rl-rscroll")!;
      fireEvent.click(await view().findByRole("button", { name: /^draft/ }));
      expect(pane().scrollTop).toBe(500);
      if (failing) await failed();
      pane().scrollTop = left;
      fireEvent.scroll(pane());
      await act(() => router.navigate("/relay/projects/alpha/queue"));
      await act(() => router.navigate("/relay/projects/alpha/documents"));
      await view().findByText("Reading the document…");
      const reading = failing && left > 500 ? left - FAILED + SHORT : left;
      expect(pane().scrollTop).toBe(reading);
      if (failing) {
        await failed();
        expect(pane().scrollTop).toBe(left);
        failing = false;
        fireEvent.click(await view().findByRole("button", { name: "Try again" }));
        await view().findByText("Reading the document…");
        expect(pane().scrollTop).toBe(reading);
      }
      await act(async () => come());
      await view().findByText("the whole of draft");
      // What is seen stays where it is: a text that comes in over it takes the place along.
      expect(pane().scrollTop).toBe(left > 500 ? reading + LONG - SHORT : left);
    } finally {
      box.mockRestore();
    }
  });

  it("is the end of the list again, where its text takes the place of a longer line that it could not be read", async () => {
    // As a browser does: no further than what stands in the pane is long.
    const text = () => document.querySelector(".rl-foryou .rl-doc")?.textContent ?? "";
    const height = () => (text().includes("the whole of draft") ? 5000 : text().includes("Could not read") ? 60 : 40);
    const tops = new WeakMap<Element, number>();
    const box = vi.spyOn(HTMLElement.prototype, "getBoundingClientRect").mockImplementation(function (this: HTMLElement) {
      const doc = this.classList.contains("rl-doc");
      const top = doc ? 530 - (this.closest(".rl-rscroll")?.scrollTop ?? 0) : 0;
      return { top, left: 0, width: 0, bottom: top + (doc ? height() : 0), height: doc ? height() : 0 } as DOMRect;
    });
    const from = vi.spyOn(Element.prototype, "scrollTop", "get").mockImplementation(function (this: Element) {
      return tops.get(this) ?? 0;
    });
    const to = vi.spyOn(Element.prototype, "scrollTop", "set").mockImplementation(function (this: Element, top: number) {
      tops.set(this, Math.min(top, 2000 + height()));
    });
    try {
      let failing = true;
      be.forYou = [forYouDoc(9, "s-1", "draft")];
      const others = mockInvoke.getMockImplementation()!;
      mockInvoke.mockImplementation(async (cmd, args) => {
        if (cmd === "read_action_item" && failing) throw new Error("no answer");
        return others(cmd, args);
      });
      const router = renderRelay("/relay/projects/alpha/documents");
      const pane = () => document.querySelector<HTMLElement>(".rl-tuned .rl-rscroll")!;
      const goAndReturn = async () => {
        await act(() => router.navigate("/relay/projects/alpha/queue"));
        await act(() => router.navigate("/relay/projects/alpha/documents"));
        await view().findByText("the whole of draft");
        // Whatever draws the page again leaves it there.
        await act(async () => fire("project:changed", {}));
        expect(pane().scrollTop).toBe(7000);
      };
      fireEvent.click(await view().findByRole("button", { name: /^draft/ }));
      await view().findByText(/^Could not read the document/, {}, { timeout: 4000 });
      pane().scrollTop = 9999;
      fireEvent.scroll(pane());
      expect(pane().scrollTop).toBe(2060);
      failing = false;
      await goAndReturn();
      await goAndReturn();
    } finally {
      for (const spy of [box, from, to]) spy.mockRestore();
    }
  });

  it("is the other list's own after the filter was switched, whenever a text arrives", async () => {
    const box = vi.spyOn(HTMLElement.prototype, "getBoundingClientRect").mockImplementation(function (this: HTMLElement) {
      return { top: this.tagName === "LI" ? 500 - (this.closest(".rl-rscroll")?.scrollTop ?? 0) : 0, left: 0, width: 0, bottom: 0, height: 0 } as DOMRect;
    });
    try {
      let come = () => {};
      be.docRead = new Promise((done) => (come = done));
      be.forYou = [forYouDoc(9, "s-1", "draft")];
      renderRelay("/relay/projects/alpha/documents?show=foryou");
      const pane = () => document.querySelector<HTMLElement>(".rl-tuned .rl-rscroll")!;
      await view().findByRole("button", { name: /^draft/ });
      pane().scrollTop = 120;
      fireEvent.scroll(pane());
      fireEvent.click(view().getByRole("button", { name: /^All/ }));
      fireEvent.click(view().getByRole("button", { name: /^draft/ }));
      expect(pane().scrollTop).toBe(500);
      fireEvent.click(view().getByRole("button", { name: "For you" }));
      expect(pane().scrollTop).toBe(120);
      await act(async () => come());
      await view().findByText("the whole of draft");
      expect(pane().scrollTop).toBe(120);
    } finally {
      box.mockRestore();
    }
  });

  it("is each list's own also where a text above it came, or went, while the other list was shown", async () => {
    // What both lists begin with is 600 px high, and as much more as the text
    // that is open in it.
    const LONG = 5000, SHORT = 40;
    const box = vi.spyOn(HTMLElement.prototype, "getBoundingClientRect").mockImplementation(function (this: HTMLElement) {
      const text = document.querySelector(".rl-tuned .rl-doc");
      const open = !text ? 0 : text.textContent!.includes("the whole of draft") ? LONG : SHORT;
      const [from, height] = this === text ? [530, open] : this.dataset.rlPart === "in both" ? [0, 600 + open] : [this.tagName === "LI" ? 500 : 0, 0];
      const top = this.closest(".rl-stationdocs") ? from - this.closest(".rl-rscroll")!.scrollTop : 0;
      return { top, left: 0, width: 0, bottom: top + height, height } as DOMRect;
    });
    try {
      let come = () => {};
      be.docRead = new Promise((done) => (come = done));
      be.forYou = [forYouDoc(9, "s-1", "draft")];
      renderRelay("/relay/projects/alpha/documents");
      const pane = () => document.querySelector<HTMLElement>(".rl-tuned .rl-rscroll")!;
      const show = (name: RegExp) => fireEvent.click(view().getByRole("button", { name }));
      const scrollTo = (top: number) => {
        pane().scrollTop = top;
        fireEvent.scroll(pane());
      };
      fireEvent.click(await view().findByRole("button", { name: /^draft/ }));
      scrollTo(1234);
      show(/^For you$/);
      // Over that text, where nothing moves.
      scrollTo(120);
      await act(async () => come());
      await view().findByText("the whole of draft");
      expect(pane().scrollTop).toBe(120);
      for (let i = 0; i < 2; i++) {
        show(/^All/);
        expect(pane().scrollTop).toBe(1234 + LONG - SHORT);
        fireEvent.scroll(pane());
        show(/^For you$/);
        expect(pane().scrollTop).toBe(120);
      }
      // Closed here, it is gone there too.
      fireEvent.click(view().getByRole("button", { name: /^draft/ }));
      fireEvent.scroll(pane());
      show(/^All/);
      expect(pane().scrollTop).toBe(1234 - SHORT);
      fireEvent.scroll(pane());
      // And opened again in the other, where it had not stood before.
      show(/^For you$/);
      fireEvent.click(view().getByRole("button", { name: /^draft/ }));
      await view().findByText("the whole of draft");
      show(/^All/);
      expect(pane().scrollTop).toBe(1234 + LONG - SHORT);
    } finally {
      box.mockRestore();
    }
  });

  // Five rows for the user of 100 px each, and a text under the one that is
  // open: of 3000 px under the first, else of 5000.
  const LONG = 5000;
  const fiveRows = () => {
    const names = ["plan", "draft", "note", "last", "letter"];
    be.forYou = names.map((n, i) => forYouDoc(20 - i, "s-1", n));
    return vi.spyOn(HTMLElement.prototype, "getBoundingClientRect").mockImplementation(function (this: HTMLElement) {
      const text = document.querySelector(".rl-tuned .rl-doc");
      const open = text ? be.forYou.findIndex((d) => d.slug === text.getAttribute("aria-label")) : -1;
      const long = open === 0 ? 3000 : LONG;
      const row = be.forYou.findIndex((d) => this.tagName === "LI" && this.querySelector(".rl-atitle")?.textContent === d.slug);
      const from = this === text ? 100 * (open + 1) : row < 0 ? 0 : 100 * row + (open >= 0 && row > open ? long : 0);
      const height = this === text ? long : this.dataset.rlPart === "in both" ? 500 + (text ? long : 0) : 0;
      const top = this.closest(".rl-stationdocs") ? from - this.closest(".rl-rscroll")!.scrollTop : 0;
      return { top, left: 0, width: 0, bottom: top + height, height } as DOMRect;
    });
  };
  const docsPane = () => document.querySelector<HTMLElement>(".rl-tuned .rl-rscroll")!;
  const clickRow = async (n: string) => fireEvent.click(await view().findByRole("button", { name: new RegExp(`^${n}`) }));
  const leaveAt = (top: number) => {
    docsPane().scrollTop = top;
    fireEvent.scroll(docsPane());
  };

  it.each([
    ["closed", "draft", 0],
    ["changed for one above it", "plan", 3000],
    ["changed for one below it", "letter", 0],
  ])("is between the rows for the user where it was, a text above it %s in the other list", async (_, name, over) => {
    const box = fiveRows();
    try {
      renderRelay("/relay/projects/alpha/documents");
      await clickRow("draft");
      await view().findByText("the whole of draft");
      // At the third row, under the text of the second.
      leaveAt(230 + LONG);
      await clickRow("For you$");
      await clickRow(name);
      if (name !== "draft") await view().findByText(`the whole of ${name}`);
      fireEvent.scroll(docsPane());
      await clickRow("All");
      expect(docsPane().scrollTop).toBe(230 + over);
      // And under the one that has come over it, back in the other list and here.
      fireEvent.scroll(docsPane());
      await clickRow("For you$");
      await clickRow("All");
      expect(docsPane().scrollTop).toBe(230 + over);
    } finally {
      box.mockRestore();
    }
  });

  it.each([
    ["All", "For you$", "closed", "draft", 100],
    ["For you$", "All", "closed", "draft", 100],
    ["All", "For you$", "changed for one above it", "plan", 3100],
    ["All", "For you$", "changed for one below it", "letter", 100],
  ])("is at the row of the text it stood in, in %s, when the other list (%s) has it %s", async (here, there, _, name, top) => {
    const box = fiveRows();
    try {
      renderRelay("/relay/projects/alpha/documents");
      await clickRow(here);
      await clickRow("draft");
      await view().findByText("the whole of draft");
      // Near the end of the text, which begins at 200.
      leaveAt(4900);
      await clickRow(there);
      await clickRow(name);
      if (name !== "draft") await view().findByText(`the whole of ${name}`);
      await clickRow(here);
      expect(docsPane().scrollTop).toBe(top);
    } finally {
      box.mockRestore();
    }
  });

  it("is in the text it stood in when that is open again, and where its row stood when that is gone too", async () => {
    const box = fiveRows();
    try {
      renderRelay("/relay/projects/alpha/documents");
      await clickRow("draft");
      await view().findByText("the whole of draft");
      leaveAt(4900);
      await clickRow("For you$");
      await clickRow("draft");
      await clickRow("draft");
      await view().findByText("the whole of draft");
      await clickRow("All");
      expect(docsPane().scrollTop).toBe(4900);
      fireEvent.scroll(docsPane());
      await clickRow("For you$");
      await waitFor(() => expect(view().getByRole("button", { name: "Done: draft" })).toBeEnabled());
      fireEvent.click(view().getByRole("button", { name: "Done: draft" }));
      await waitFor(() => expect(view().queryByRole("button", { name: /^draft/ })).toBeNull());
      // The next row stands there now.
      await clickRow("All");
      expect(docsPane().scrollTop).toBe(100);
    } finally {
      box.mockRestore();
    }
  });

  it.each(["the open", "the done"])("is on Day where the user was in one of %s documents, its text read in place", async (which) => {
    const box = vi.spyOn(HTMLElement.prototype, "getBoundingClientRect").mockImplementation(function (this: HTMLElement) {
      return { top: this.tagName === "LI" ? 500 - (this.closest(".rl-scroll")?.scrollTop ?? 0) : 0, left: 0, width: 0, bottom: 0, height: 0 } as DOMRect;
    });
    try {
      const done = which === "the done";
      be.forYou = [forYouDoc(9, "s-1", "draft"), { ...forYouDoc(8, "s-1", "letter"), done: true }];
      const name = done ? "letter" : "draft";
      be.takenDocs = [{
        id: 7, session_id: "s-1", audit_id: 1, slug: "note", source_slug: "lead", source_session: "s-drv", why: "sent",
        at: new Date().toISOString(), expires_at: new Date(Date.now() + 60_000).toISOString(),
      }];
      const others = mockInvoke.getMockImplementation()!;
      mockInvoke.mockImplementation(async (cmd, args) => (cmd === "get_session" ? session("s-1", "its title", "working") : others(cmd, args)));
      const router = renderRelay("/relay/day");
      const pane = () => document.querySelector<HTMLElement>(".rl-scroll")!;
      const row = () => screen.findByRole("button", { name: new RegExp(`^${name}`) });
      await screen.findByRole("button", { name: /^draft/ });
      fireEvent.click(await screen.findByRole("button", { name: /^Taken off/ }));
      if (done) fireEvent.click(await screen.findByRole("button", { name: /^Done ·/ }));
      fireEvent.click(await row());
      await screen.findByText(`the whole of ${name}`);
      pane().scrollTop = 1234;
      fireEvent.scroll(pane());
      fireEvent.click(screen.getByRole("link", { name: "its session's page" }));
      const back = await screen.findByRole("link", { name: "Back to Day" });
      expect(screen.queryByText(`the whole of ${name}`)).toBeNull();
      fireEvent.click(back);
      expect(where(router)).toBe("/relay/day");
      // In the first drawing already: the place is put back over it.
      expect(screen.getByText(`the whole of ${name}`)).toBeInTheDocument();
      expect(screen.getByRole("button", { name: /^Taken off/ })).toHaveAttribute("aria-expanded", "true");
      await act(() => new Promise((r) => setTimeout(r, 20)));
      expect(await row()).toHaveAttribute("aria-expanded", "true");
      expect(pane().scrollTop).toBe(1234);
      expect(calls("read_action_item")).toHaveLength(1);
    } finally {
      box.mockRestore();
    }
  });

  it("still has the older documents that were read, however long one of them was read", async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    try {
      const others = mockInvoke.getMockImplementation()!;
      mockInvoke.mockImplementation(async (cmd, args) => {
        if (cmd !== "list_project_documents") return others(cmd, args);
        const before = (args as { before: unknown }).before;
        return { items: [inventoried(before ? 1 : 2, before ? "the-first" : "the-last")], next: before ? null : { updated_at: "x", id: 2 }, total: 2, open_for_you: 0 };
      });
      renderRelay("/relay/projects/alpha/documents");
      fireEvent.click(await view().findByRole("button", { name: /^Older/ }));
      fireEvent.click(await view().findByRole("link", { name: /^the-first/ }));
      const back = await view().findByRole("link", { name: "Back to the documents" });
      await act(() => vi.advanceTimersByTimeAsync(20 * 60_000));
      fireEvent.click(back);
      expect(await view().findByRole("link", { name: /^the-first/ })).toBeInTheDocument();
    } finally {
      vi.useRealTimers();
    }
  });

  it("finds the finished tasks and the closed sessions open, and as many of these looked through", async () => {
    be.tasks = [{ id: 31, number: 3, title: "a finished one", status: "done", hold: false, archived_at: null, run: null }];
    const closed = Array.from({ length: 61 }, (_, i) => ({ ...session(`s-old-${i}`, `old work ${i}.`, "done"), closed_at: "2026-12-21T12:00:00Z" }));
    const others = mockInvoke.getMockImplementation()!;
    mockInvoke.mockImplementation(async (cmd, args) => (cmd === "list_closed_sessions" ? closed : cmd === "get_session" ? closed[60] : others(cmd, args)));
    const router = renderRelay("/relay/projects/alpha/agents");
    fireEvent.click(await fold(/^Done/));
    fireEvent.click(await fold(/^Closed sessions/));
    fireEvent.click(await view().findByRole("button", { name: "Look further back" }));
    fireEvent.click(await view().findByRole("link", { name: /^old work 60\./ }));
    await waitFor(() => expect(where(router)).toBe("/relay/sessions/s-old-60"));
    fireEvent.click(await screen.findByRole("link", { name: "Back to alpha" }));
    expect(where(router)).toBe("/relay/projects/alpha/agents");
    expect(await view().findByRole("link", { name: /^old work 60\./ })).toBeInTheDocument();
    fireEvent.click(await view().findByRole("link", { name: /a finished one/ }));
    await waitFor(() => expect(where(router)).toBe("/relay/tasks/alpha/31"));
    fireEvent.click(await screen.findByRole("link", { name: "Back to alpha" }));
    expect(await view().findByRole("link", { name: /a finished one/ })).toBeInTheDocument();
  });
});

describe("the documents for the user", () => {
  it("are counted among those read, and as all there are only once all are read", async () => {
    const others = mockInvoke.getMockImplementation()!;
    const page = (from: number, forYou: number[], next: number | null) => ({
      items: [0, 1, 2].map((i) => inventoried(from - i, `doc-${from - i}`, { for_you: forYou.includes(from - i) })),
      next: next && { updated_at: "x", id: next }, total: 9, open_for_you: 1,
    });
    mockInvoke.mockImplementation(async (cmd, args) => {
      if (cmd !== "list_project_documents") return others(cmd, args);
      const before = (args as { before: { id: number } | null }).before?.id;
      return !before ? page(9, [], 7) : before === 7 ? page(6, [5], 4) : page(3, [2, 1], null);
    });
    renderRelay("/relay/projects/alpha/documents?show=foryou");
    const list = async (heading: string) => within((await view().findByRole("heading", { name: heading })).parentElement!);
    const note = () => view().getByRole("button", { name: "Look further back" }).parentElement!;
    const first = await list("Documents for you");
    await waitFor(() => expect(note()).toHaveTextContent("None for you among the newest 3 of 9 documents."));
    expect(first.queryByRole("link")).toBeNull();
    fireEvent.click(view().getByRole("button", { name: "Look further back" }));
    expect(await view().findByRole("link", { name: /^doc-5/ })).toBeInTheDocument();
    expect(note()).toHaveTextContent("1 for you among the newest 6 of 9 documents.");
    expect(view().queryByText(/are listed/)).toBeNull();
    fireEvent.click(view().getByRole("button", { name: "Look further back" }));
    expect((await list("Every document for you · 3")).getAllByRole("link")).toHaveLength(3);
    expect(view().queryByText(/among the newest/)).toBeNull();
    fireEvent.click(view().getByRole("button", { name: "All · 9" }));
    expect((await list("Every document")).getAllByRole("link")).toHaveLength(9);
  });
});

describe("the page-wide keys", () => {
  const key = (k: string) => fireEvent.keyDown(document.activeElement ?? document.body, { key: k });
  const focused = () => document.activeElement?.textContent ?? "";
  /** What `n` presses of J go through. */
  const walk = (n: number) => Array.from({ length: n }, () => (key("j"), focused()));
  const at = (router: ReturnType<typeof renderRelay>) => router.state.location.pathname + router.state.location.search;

  it("steps through the rows of Standing, and through what is directed elsewhere only from within it", async () => {
    be.drivers = [{ session_id: "s-b", driver: "s-drv" }];
    be.forYou = [forYouDoc(9, "s-1", "deploy-command")];
    renderRelay("/relay/projects/alpha/standing");
    const away = within(await view().findByRole("region", { name: "Directed in other projects" })).getByRole("link");
    const mine = pane().getAllByRole("button").filter((b) => b.matches(".rl-rcard"));
    // Two cards, and the one row of his documents.
    expect(mine).toHaveLength(3);
    // Every row that is drawn, in its order, and around again.
    expect(walk(mine.length + 1)).toEqual([...mine, mine[0]].map((b) => b.textContent));
    away.focus();
    key("j");
    expect(away).toHaveFocus();
    key("k");
    expect(away).toHaveFocus();
  });

  it("keeps to one list of a project's documents, sessions and tasks", async () => {
    be.forYou = [forYouDoc(9, "s-1", "deploy-command"), forYouDoc(8, "s-drv", "a-draft")];
    be.inventory = [inventoried(1, "plan"), inventoried(2, "verify")];
    be.tasks = [{ id: 30, number: 3, title: "sort the shelf", status: "running", hold: false, archived_at: null, run: null }];
    renderRelay("/relay/projects/alpha/documents");
    await view().findByRole("link", { name: /^verify/ });
    expect(walk(3)).toEqual([/^deploy-command/, /^a-draft/, /^deploy-command/].map((m) => expect.stringMatching(m)));
    view().getByRole("link", { name: /^verify/ }).focus();
    expect(walk(2)).toEqual([/^plan/, /^verify/].map((m) => expect.stringMatching(m)));
    go("Sessions & agents");
    const task = await view().findByRole("link", { name: /sort the shelf/ });
    await view().findByRole("link", { name: /fix the parser/ });
    expect(walk(4).join()).not.toMatch(/sort the shelf/);
    task.focus();
    key("j");
    expect(task).toHaveFocus();
  });

  it("keeps to one list of Day", async () => {
    be.forYou = [forYouDoc(9, "s-1", "deploy-command")];
    renderRelay("/relay/day");
    const document_ = await screen.findByRole("button", { name: /^deploy-command/ });
    await screen.findByRole("button", { name: /Which slice next/ });
    expect(walk(3).join()).not.toMatch(/deploy-command/);
    document_.focus();
    key("j");
    expect(document_).toHaveFocus();
  });

  it("moves nothing behind the open map, wherever the focus is", async () => {
    const router = renderRelay("/relay/projects/alpha/queue");
    const row = await view().findByRole("button", { name: /Push the branch/ });
    const map = () => screen.queryByRole("dialog", { name: "Keyboard map" });
    for (const from of [() => map()!, () => row]) {
      key("?");
      from().focus();
      const held = document.activeElement;
      for (const k of ["h", "q", "g", "d", "r", "j", "k", "/"]) key(k);
      expect(at(router)).toBe("/relay/projects/alpha/queue");
      expect(held).toHaveFocus();
      expect(screen.getAllByRole("dialog")).toEqual([map()]);
      key("Escape");
      expect(map()).toBeNull();
    }
    key("?");
    key("?");
    expect(map()).toBeNull();
    key("g");
    await waitFor(() => expect(at(router)).toBe("/relay/projects/alpha/agents"));
  });

  it.each([
    ["Approve", /Push the branch/, ["x", "a"], "a", { picked: "Approve" }],
    ["Yes", /Which slice next/, ["2", "1"], "1", { picks: [{ choice_id: "c-s-drv", picked: "Yes" }] }],
  ])("answers no card behind the open map, and does once it is closed: %s", async (option, row, keys, after, sent) => {
    const answers = () => [...calls("resolve_choice"), ...calls("send_user_response")].map(([, a]) => a);
    renderRelay("/relay/projects/alpha/queue");
    fireEvent.click(await view().findByRole("button", { name: row }));
    await waitFor(() => expect(document.activeElement).toHaveClass("rl-qcard"));
    const card = document.activeElement as HTMLElement;
    await waitFor(() => expect(within(card).getByRole("button", { name: new RegExp(option) })).toBeEnabled());
    key("?");
    expect(screen.getByRole("dialog", { name: "Keyboard map" })).toHaveFocus();
    // The focus can go back to the page under it.
    card.focus();
    for (const k of keys) key(k);
    await act(() => new Promise((r) => setTimeout(r, 20)));
    expect(answers()).toEqual([]);
    key("Escape");
    expect(card).toHaveFocus();
    key(after);
    await waitFor(() => expect(answers()).toEqual([expect.objectContaining(sent)]));
  });

  it.each(["Enter", " "])("presses nothing behind the open map with the key '%s', but the map's own button", async (k) => {
    /** As a browser does: the key clicks what has the focus, unless it was taken. */
    const press = () => {
      const on = document.activeElement as HTMLElement;
      const down = fireEvent.keyDown(on, { key: k });
      const up = fireEvent.keyUp(on, { key: k });
      if (down && up) fireEvent.click(on, { detail: 0 });
    };
    renderRelay("/relay/projects/alpha/queue");
    fireEvent.click(await view().findByRole("button", { name: /Push the branch/ }));
    const approve = await view().findByRole("button", { name: /^Approve/ });
    await waitFor(() => expect(approve).toBeEnabled());
    key("?");
    approve.focus();
    press();
    await act(() => new Promise((r) => setTimeout(r, 20)));
    expect(calls("resolve_choice")).toHaveLength(0);
    within(screen.getByRole("dialog", { name: "Keyboard map" })).getByRole("button", { name: "Close" }).focus();
    press();
    expect(screen.queryByRole("dialog")).toBeNull();
    approve.focus();
    press();
    await waitFor(() => expect(calls("resolve_choice")).toHaveLength(1));
  });

  it("does nothing over a dialog, in the box of the Driver or on a hosted page", async () => {
    const router = renderRelay("/relay/projects/alpha/agents");
    fireEvent.click(await view().findByRole("button", { name: "+ Session" }));
    await screen.findByRole("dialog");
    // The focus can be on nothing of it.
    for (const k of ["h", "q", "j"]) fireEvent.keyDown(document.body, { key: k });
    expect(at(router)).toBe("/relay/projects/alpha/agents");
    await act(() => router.navigate("/relay/projects/alpha"));
    cleanup();
    const second = renderRelay("/relay/projects/alpha");
    const box = await screen.findByRole("textbox", { name: "Message this Driver" });
    box.focus();
    for (const k of ["h", "q", "j", "?"]) key(k);
    expect(at(second)).toBe("/relay/projects/alpha");
    expect(box).toHaveFocus();
    expect(screen.queryByRole("dialog")).toBeNull();
    await act(() => second.navigate("/relay/classic/sessions/s-1"));
    await screen.findByText("a hosted session");
    for (const k of ["h", "q", "j", "?"]) fireEvent.keyDown(document.body, { key: k });
    expect(at(second)).toBe("/relay/classic/sessions/s-1");
    expect(screen.queryByRole("dialog")).toBeNull();
  });

  it("holds a hosted page's keys too while the map is open over it, and closes by Escape", async () => {
    const router = renderRelay("/relay/classic/sessions/s-1");
    const page = await screen.findByText("a hosted session");
    const heard = vi.fn();
    page.addEventListener("keydown", heard);
    fireEvent.click(screen.getByRole("button", { name: "More" }));
    fireEvent.click(screen.getByRole("button", { name: "Keyboard map" }));
    for (const k of ["a", "Enter", "h"]) fireEvent.keyDown(page, { key: k });
    expect(heard).not.toHaveBeenCalled();
    expect(at(router)).toBe("/relay/classic/sessions/s-1");
    key("Escape");
    expect(screen.queryByRole("dialog")).toBeNull();
    fireEvent.keyDown(page, { key: "a" });
    expect(heard).toHaveBeenCalledTimes(1);
  });
});

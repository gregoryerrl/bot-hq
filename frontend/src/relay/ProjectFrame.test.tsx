import { act, fireEvent, screen, waitFor, within } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";
import { be, calls, doc, fire, forYouDoc, go, mockInvoke, pane, project, ready, renderRelay, resize, stands, tray, view } from "./relayHarness";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn() }));
vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn() }));
vi.mock("@tauri-apps/plugin-notification", () => ({
  isPermissionGranted: vi.fn(async () => true),
  requestPermission: vi.fn(async () => "granted"),
  sendNotification: vi.fn(),
}));

const box = () => screen.getByLabelText("Message this Driver");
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
    ["/relay?doc=9", "/relay/projects/alpha/documents?doc=9"],
    ["/relay/sessions/s-drv?doc=plan", "/relay/projects/alpha/documents?session=s-drv&slug=plan"],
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

describe("the inventory of documents", () => {
  const row = (id: number, slug: string, over: Record<string, unknown> = {}) => ({
    id, session_id: "s-1", session_title: "fix the parser #7", session_closed: false, session_archived: false, slug,
    phase: null, for_you: false, done: false, settled: false, bytes: 10, updated_at: "2026-12-21T09:30:00Z", archived_version: false, ...over,
  });

  it("lists by session, closed and archived ones said, versions under History, and tells two of one name apart", async () => {
    const old = { session_id: "s-old", session_title: "an older one", session_closed: true, session_archived: true };
    be.inventory = [row(1, "plan"), row(2, "plan@1", { archived_version: true }), row(3, "plan", old)];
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
      return { items: [row(before ? 1 : 2, before ? "the-first" : "the-last")], next: before ? null : { updated_at: "x", id: 2 }, total: 201, open_for_you: 0 };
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

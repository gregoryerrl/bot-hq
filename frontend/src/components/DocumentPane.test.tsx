import { act, cleanup, render, screen, fireEvent, waitFor } from "@testing-library/react";
import { describe, it, expect, vi, beforeEach } from "vitest";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { invoke } from "@tauri-apps/api/core";
import { formatTimestamp } from "../lib/time";
import { DocumentPane } from "./DocumentPane";
import type { SessionTrayView } from "../lib/bindings";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn() }));

const mockInvoke = vi.mocked(invoke);

type Fixture = { slug: string; body: string };
function summaries(rows: Fixture[]) {
  return rows.filter((d) => !/@\d+$/.test(d.slug))
    .map(({ body, ...row }) => ({ ...row, bytes: new TextEncoder().encode(body).length }));
}
function reply(rows: Fixture[], cmd: string, args?: unknown) {
  if (cmd === "session_doc_list") return summaries(rows);
  if (cmd === "session_doc_read") return rows.find((d) => d.slug === (args as { slug: string }).slug) ?? null;
  return [];
}

function trayRow(over: Partial<SessionTrayView> = {}): SessionTrayView {
  return {
    id: 1,
    session_id: "s1",
    choice_id: "c-1",
    agent: "brian",
    kind: "choice",
    prompt: "Ship it?",
    options: ["Yes", "No"],
    status: "pending",
    picked_option: null,
    asked_at: "2026-07-29T00:00:00Z",
    answered_at: null,
    supersedes_id: null,
    command_text: null,
    stale: false,
    ...over,
  } as SessionTrayView;
}

/** The session's roster, as `list_session_participants` returns it (rc3 D10). */
const ROSTER = [
  {
    id: 1,
    slug: "hands",
    role_display_name: "HANDS",
    model_display_name: "Claude Opus 5",
    turn_position: 0,
    participation_mode: "active",
    enabled: true,
  },
];

function renderTray(rows: SessionTrayView[], participants: unknown[] = []) {
  mockInvoke.mockImplementation((cmd: string) => {
    if (cmd === "list_session_tray") return Promise.resolve(rows);
    if (cmd === "discard_choice") return Promise.resolve(true);
    if (cmd === "list_session_participants") return Promise.resolve(participants);
    // session_doc_list and friends are list-shaped; the pane filters them.
    return Promise.resolve([]);
  });
  const qc = new QueryClient({
    defaultOptions: { queries: { retry: false } },
  });
  return render(
    <QueryClientProvider client={qc}>
      <DocumentPane sessionId="s1" sessionPhase="apply" />
    </QueryClientProvider>,
  );
}

async function openTray(rows: SessionTrayView[], participants: unknown[] = []) {
  renderTray(rows, participants);
  // The Tray tab is phase-independent and starts closed.
  fireEvent.click(await screen.findByRole("tab", { name: /tray/i }));
}

describe("tray card attribution (rc3 D10)", () => {
  beforeEach(() => {
    mockInvoke.mockReset();
  });

  it("keeps the Driver's reasoning apart from answered picks and out of the pending count", async () => {
    await openTray([trayRow({ status: "answered", picked_option: "Approve", decided_by: "lead of alpha (delegated controller)", answer_why: "review passed" })]);
    expect(screen.getByText(/No pending input/)).toBeInTheDocument();
    fireEvent.click(await screen.findByText("Driver answers · 1"));
    expect(screen.getByText("Approved by lead of alpha (delegated controller): review passed")).toBeInTheDocument();
    expect(screen.getByText("Ship it?")).toBeInTheDocument();
  });

  it("names who asked as ROLE · Model, resolved through the session's roster", async () => {
    // Tested as ONE chain: the stored `agent` slug goes through
    // `list_session_participants` and comes out as the card's asked-by line.
    // The tray was named in the D10 sweep list and was still printing
    // `entry.agent` straight from the row.
    await openTray([trayRow({ agent: "hands" })], ROSTER);

    expect(await screen.findByText("Ship it?")).toBeInTheDocument();
    expect(screen.getByText("HANDS · Claude Opus 5")).toBeInTheDocument();
    // The slug is an internal key; it must not reach the card.
    expect(screen.queryByText("hands")).toBeNull();
  });

  it("does not print a legacy agent name when the roster cannot place it", async () => {
    // A card parked before the rekey keeps `agent = 'brian'` forever — rc3 D10
    // kept that history readable on purpose, but not by that name.
    await openTray([trayRow({ agent: "brian" })], ROSTER);
    await screen.findByText("Ship it?");

    expect(screen.getByText("Unknown participant")).toBeInTheDocument();
    expect(screen.queryByText(/^brian$/i)).toBeNull();
  });
});

describe("a document asked for by its slug (Relay's FOR YOU links)", () => {
  const doc = (slug: string, body: string, phase: string | null = null) => ({
    id: slug.length,
    session_id: "s1",
    slug,
    body,
    phase,
    created_at: "2026-07-29T00:00:00Z",
    updated_at: "2026-07-29T00:00:00Z",
  });
  const renderPane = (openDoc?: string | null) => {
    mockInvoke.mockReset();
    const rows = [doc("apply", "the changelog", "apply"), doc("deploy-command", "run this"), doc("apply@1", "previous")];
    mockInvoke.mockImplementation(async (cmd, args) => reply(rows, cmd, args));
    const qc = new QueryClient({ defaultOptions: { queries: { retry: false } } });
    render(
      <QueryClientProvider client={qc}>
        <DocumentPane sessionId="s1" sessionPhase="apply" openDoc={openDoc} />
      </QueryClientProvider>,
    );
  };

  it("reads an archive only by name, outside editable tabs", async () => {
    renderPane("apply@1");
    expect(await screen.findByText("previous")).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Edit" })).toBeNull();
    expect(screen.queryByRole("tab", { name: "apply@1" })).toBeNull();
    expect(mockInvoke.mock.calls.filter(([cmd]) => cmd === "session_doc_read")).toEqual([
      ["session_doc_read", { sessionId: "s1", slug: "apply@1" }],
    ]);
  });

  it("shows that document first, and another tab on a click", async () => {
    renderPane("deploy-command");
    expect(await screen.findByText("run this")).toBeInTheDocument();
    expect(screen.queryByText("the changelog")).toBeNull();
    fireEvent.click(screen.getByRole("tab", { name: "A" }));
    expect(await screen.findByText("the changelog")).toBeInTheDocument();
  });

  it("follows the phase as before when none is asked for, or it is gone", async () => {
    renderPane("deleted-since");
    expect(await screen.findByText("the changelog")).toBeInTheDocument();
  });
});

describe("a document opened at the part that matched (openDocPlace)", () => {
  const doc = (slug: string, phase: string | null, body: string, day = 1) => ({
    id: day,
    session_id: "s1",
    slug,
    body,
    phase,
    created_at: "2026-07-01T00:00:00Z",
    updated_at: `2026-07-${String(day).padStart(2, "0")}T00:00:00Z`,
  });
  type Props = Partial<Parameters<typeof DocumentPane>[0]>;
  const DOCS = [
    doc("apply", "apply", "# Changes\n\none\n\n## The `gate`\n\ntwo", 9),
    doc("plan", "plan", "the plan", 3),
    doc("notes", null, "# Notes\n\nthree\n\n## Last\n\nfour", 5),
  ];
  const open = (props: Props, docs: Fixture[] = DOCS) => {
    mockInvoke.mockReset();
    mockInvoke.mockImplementation(async (cmd, args) => reply(docs, cmd, args));
    const qc = new QueryClient({ defaultOptions: { queries: { retry: false } } });
    const ui = (p: Props) => (
      <QueryClientProvider client={qc}>
        <DocumentPane sessionId="s1" openNewest {...p} />
      </QueryClientProvider>
    );
    const view = render(ui(props));
    return { qc, set: (p: Props) => view.rerender(ui(p)) };
  };
  const paneOf = (el: HTMLElement) => el.closest<HTMLElement>("[data-doc-scroller]")!;
  // The pane's top is at 40. In it an article is 1000 px high and starts 10
  // down; the title of a document stands 20 down, a second heading 600.
  beforeEach(() => {
    vi.spyOn(HTMLElement.prototype, "getBoundingClientRect").mockImplementation(function (this: HTMLElement) {
      const pane = this.closest<HTMLElement>("[data-doc-scroller]");
      if (!pane || this === pane) return { top: 40, height: 500 } as DOMRect;
      const down = this.tagName === "ARTICLE" ? 10 : this.tagName === "H1" ? 20 : 600;
      return { top: 40 + down - pane.scrollTop, height: this.tagName === "ARTICLE" ? 1000 : 20 } as DOMRect;
    });
    return () => vi.restoreAllMocks();
  });

  it("places a second Find hit in the open phase without rereading either article", async () => {
    const rows = [...DOCS, doc("apply-eyes", "apply", "review", 10)];
    const hit = (key: string, heading: string): Props => ({
      openDoc: "apply", openDocAt: key, openDocPlace: { heading, part: 1, parts: 2 },
    });
    const pane = open(hit("first", "Changes"), rows);
    const text = await screen.findByText("two");
    await screen.findByText("review");
    const scroller = paneOf(text);
    scroller.scrollTop = 7;
    pane.set(hit("second", "The `gate`"));
    await act(async () => {});
    expect(mockInvoke.mock.calls.filter(([cmd]) => cmd === "session_doc_read")).toHaveLength(2);
    expect(screen.getByText("two")).toBe(text);
    expect(scroller.scrollTop).toBe(600);
  });

  it.each([
    ["at once where the document asked for stands first", true, 600],
    ["after an earlier sibling fails where it keeps its place", false, 0],
  ])("places the exact hit %s", async (_, openNewest, before) => {
    let reject!: (error: Error) => void;
    const earlier = new Promise((_, fail) => { reject = fail; });
    const rows = [doc("apply-eyes", "apply", "review", 10), ...DOCS];
    open({ openNewest, openDoc: "apply", openDocAt: "hit", openDocPlace: { heading: "The `gate`", part: 1, parts: 2 } }, rows);
    mockInvoke.mockImplementation(async (cmd, args) =>
      cmd === "session_doc_read" && (args as { slug: string }).slug === "apply-eyes" ? earlier : reply(rows, cmd, args));
    const pane = paneOf(await screen.findByText("two"));
    expect(pane.scrollTop).toBe(before);
    await act(async () => reject(new Error("read failed")));
    expect(pane.scrollTop).toBe(600);
    expect(mockInvoke.mock.calls.filter(([cmd]) => cmd === "session_doc_read")).toHaveLength(2);
  });

  it("opens a phase's document at the heading the part stands under", async () => {
    // Beside `openNewest`, which would show the newest from its top.
    open({ openDoc: "apply", openDocAt: "a", openDocPlace: { heading: "The `gate`", part: 1, parts: 2 } }, [...DOCS, doc("newer", null, "newer", 20)]);
    const two = await screen.findByText("two");
    expect(paneOf(two).scrollTop).toBe(600);
  });

  it("opens a custom document, and stands about where a part without a heading is", async () => {
    open({ openDoc: "notes", openDocAt: "a", openDocPlace: { heading: null, part: 1, parts: 4 } });
    expect(paneOf(await screen.findByText("four")).scrollTop).toBe(260);
  });

  it("does so once for a request, and leaves him where he goes from there", async () => {
    const at = (key: string): Props => ({ openDoc: "notes", openDocAt: key, openDocPlace: { heading: "Last", part: 1, parts: 2 } });
    const pane = open(at("a"));
    const scroller = paneOf(await screen.findByText("four"));
    expect(scroller.scrollTop).toBe(600);
    scroller.scrollTop = 5;
    pane.qc.setQueryData(["session_doc_list", { sessionId: "s1" }], summaries([...DOCS, doc("later", null, "later", 12)]));
    await screen.findByRole("tab", { name: "later" });
    pane.set(at("a"));
    expect(paneOf(screen.getByText("four")).scrollTop).toBe(5);
    fireEvent.click(screen.getByRole("tab", { name: "P" }));
    expect(await screen.findByText("the plan")).toBeInTheDocument();
    // Another request for the same part goes there again.
    pane.set(at("b"));
    expect(paneOf(await screen.findByText("four")).scrollTop).toBe(600);
  });

  it("follows the phase as before when the document is gone", async () => {
    open({ openNewest: false, sessionPhase: "apply", openDoc: "gone", openDocAt: "a", openDocPlace: { heading: "Last", part: 1, parts: 2 } });
    expect(paneOf(await screen.findByText("two")).scrollTop).toBe(0);
  });
});

describe("opening on the newest document (openNewest)", () => {
  const doc = (slug: string, phase: string | null, day: number) => ({
    id: day,
    session_id: "s1",
    slug,
    body: `body of ${slug}`,
    phase,
    created_at: "2026-07-01T00:00:00Z",
    updated_at: `2026-07-${String(day).padStart(2, "0")}T00:00:00Z`,
  });
  type Props = Partial<Parameters<typeof DocumentPane>[0]>;
  const open = (docs: Fixture[], tray: SessionTrayView[] = [], first: Props = {}) => {
    mockInvoke.mockReset();
    mockInvoke.mockImplementation(async (cmd, args) => cmd === "list_session_tray" ? tray : reply(docs, cmd, args));
    const qc = new QueryClient({ defaultOptions: { queries: { retry: false } } });
    const ui = (props: Props) => (
      <QueryClientProvider client={qc}>
        <DocumentPane sessionId="s1" openNewest {...props} />
      </QueryClientProvider>
    );
    const view = render(ui(first));
    return { qc, set: (props: Props) => view.rerender(ui(props)), again: () => render(ui(first)) };
  };
  const DOCS = [doc("investigate", "investigate", 3), doc("plan@2", null, 28), doc("handoff-hands", null, 27), doc("plan", "plan", 9), doc("notes", null, 5)];

  it("shows the newest one whatever its phase, and stays there", async () => {
    const pane = open(DOCS);
    expect(await screen.findByText("body of plan")).toBeInTheDocument();
    expect(mockInvoke.mock.calls.filter(([cmd]) => cmd === "session_doc_read")).toEqual([
      ["session_doc_read", { sessionId: "s1", slug: "plan" }],
    ]);
    // The session's phase read lands after the documents, and moves later.
    pane.set({ sessionPhase: "investigate" });
    pane.set({ sessionPhase: "verify" });
    pane.qc.setQueryData(["session_doc_list", { sessionId: "s1" }], summaries([...DOCS, doc("newer", null, 20)]));
    pane.qc.setQueryData(["list_session_tray", { sessionId: "s1" }], [trayRow()]);
    await waitFor(() => expect(screen.getByRole("tab", { name: "newer" })).toBeInTheDocument());
    expect(screen.getByText("body of plan")).toBeInTheDocument();
  });

  it("opens on the part appended last, leads there again, and says that the session has gone on", async () => {
    // The appended part stands 700 px down its pane, whose own top is at 40.
    const box = vi.spyOn(HTMLElement.prototype, "getBoundingClientRect").mockImplementation(function (this: HTMLElement) {
      const pane = this.closest(".overflow-y-auto")!;
      const top = this === pane ? 0 : this.tagName === "DIV" ? 700 : 100;
      return { top: 40 + top - (this === pane ? 0 : pane.scrollTop) } as DOMRect;
    });
    try {
      const long = { ...doc("apply", "apply", 9), body: "Not ready.\n\n---\n_appended 2026-07-09T00:00:00Z_\n\nReady now." };
      const pane = open([doc("plan", "plan", 3), long], [], { lastSaidAt: "2026-07-20T00:00:00Z" });
      const readyNow = await screen.findByText("Ready now.");
      const scroller = readyNow.closest(".overflow-y-auto")!;
      expect(scroller.scrollTop).toBe(700);
      expect(screen.getByText(/^This document was written .+; the session has gone on since\.$/)).toBeInTheDocument();
      // More is appended while it is read: nothing moves by itself.
      scroller.scrollTop = 20;
      const more = { ...long, body: `${long.body}\n\n---\n_appended 2026-07-10T00:00:00Z_\n\nAnd more.` };
      mockInvoke.mockImplementation(async (cmd, args) => reply([doc("plan", "plan", 3), more], cmd, args));
      pane.qc.setQueryData(["session_doc_list", { sessionId: "s1" }], summaries([doc("plan", "plan", 3), more]));
      const appended = await screen.findByText("And more.");
      expect(scroller.scrollTop).toBe(20);
      // Nor does a browser that keeps its place by the nodes: these are new.
      expect(appended).not.toBe(readyNow);
      fireEvent.click(screen.getByRole("button", { name: "Newest part" }));
      expect(scroller.scrollTop).toBe(700);
      // A newer document comes: this one is not called the newest any longer.
      pane.qc.setQueryData(["session_doc_list", { sessionId: "s1" }], summaries([doc("plan", "plan", 3), more, doc("newer", null, 12)]));
      await waitFor(() => expect(screen.queryByText(/the session has gone on/)).toBeNull());
      expect(screen.getByText("And more.")).toBeInTheDocument();
      // One the user picks opens from its top.
      fireEvent.click(screen.getByRole("tab", { name: "P" }));
      expect((await screen.findByText("body of plan")).closest(".overflow-y-auto")!.scrollTop).toBe(0);
      expect(screen.queryByText(/the session has gone on/)).toBeNull();
      expect(screen.queryByRole("button", { name: "Newest part" })).toBeNull();
    } finally {
      box.mockRestore();
    }
    // The classic pane draws the document as one.
    cleanup();
    open([{ ...doc("apply", "apply", 9), body: "A.\n\n---\n_appended 2026-07-09T00:00:00Z_\n\nB." }], [], { openNewest: false, sessionPhase: "apply", lastSaidAt: "2026-07-20T00:00:00Z" });
    expect(await screen.findByText("B.")).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Newest part" })).toBeNull();
    expect(screen.queryByText(/the session has gone on/)).toBeNull();
  });

  it("finds a link's address in the other part of the document", async () => {
    const body = [
      "See [the list][list].\n\n[plan]: https://example.com/plan",
      "---\n_appended 2026-07-09T00:00:00Z_",
      "As [the plan][plan] says.\n\n[list]: https://example.com/list",
    ].join("\n\n");
    open([{ ...doc("apply", "apply", 9), body }]);
    expect(await screen.findByRole("link", { name: "the list" })).toHaveAttribute("href", "https://example.com/list");
    const later = screen.getByRole("link", { name: "the plan" });
    expect(later).toHaveAttribute("href", "https://example.com/plan");
    // Drawn apart all the same, from its rule on.
    expect(later.closest("[data-part]")).toHaveTextContent(/^appended 2026-07-09T00:00:00Z As the plan says\.$/);
  });

  it("chooses once the documents are read, not when their read has failed", async () => {
    const pane = open(DOCS);
    const answer = mockInvoke.getMockImplementation()!;
    let fails = true;
    mockInvoke.mockImplementation((cmd, args) =>
      cmd === "session_doc_list" && fails ? Promise.reject({ kind: "DbError", message: "unreadable" }) : answer(cmd, args),
    );
    cleanup();
    pane.qc.clear();
    pane.again();
    expect(await screen.findByText(/unreadable/)).toBeInTheDocument();
    fails = false;
    await pane.qc.invalidateQueries({ queryKey: ["session_doc_list"] });
    expect(await screen.findByText("body of plan")).toBeInTheDocument();
  });

  it("does not open on the Tray for a card, which the page draws itself", async () => {
    open(DOCS, [trayRow()]);
    expect(await screen.findByText("body of plan")).toBeInTheDocument();
    expect(await screen.findByRole("tab", { name: /Tray.*1/ })).toHaveAttribute("aria-selected", "false");
  });

  it("shows a document asked for first in its phase, from its top, until a tab is picked", async () => {
    const VERIFY = [doc("verify", "verify", 9), doc("verify-eyes", "verify", 8), doc("plan", "plan", 7)];
    const slots = () => [...document.querySelectorAll<HTMLElement>("[data-doc-slot]")].map((el) => el.dataset["docSlot"]);
    const scroller = () => document.querySelector("[data-doc-scroller]")!;
    const pane = open(VERIFY, [], { openDoc: "verify-eyes", openDocAt: "a" });
    expect(await screen.findByText("body of verify")).toBeInTheDocument();
    expect(slots()).toEqual(["verify-eyes", "verify"]);
    // Another one of the phase is asked for while this one is read.
    scroller().scrollTop = 300;
    pane.set({ openDoc: "verify", openDocAt: "b" });
    await waitFor(() => expect(slots()).toEqual(["verify", "verify-eyes"]));
    expect(scroller().scrollTop).toBe(0);
    pane.set({ openDoc: "verify-eyes", openDocAt: "c" });
    await waitFor(() => expect(slots()).toEqual(["verify-eyes", "verify"]));
    fireEvent.click(screen.getByRole("tab", { name: "V" }));
    expect(slots()).toEqual(["verify", "verify-eyes"]);
    // A question that names one leads to it the same way.
    cleanup();
    open(VERIFY, [trayRow({ prompt: "Read `verify-eyes` first?" })]);
    fireEvent.click(await screen.findByRole("tab", { name: /Tray/ }));
    fireEvent.click(await screen.findByRole("button", { name: "verify-eyes" }));
    await screen.findByText("body of verify");
    expect(slots()).toEqual(["verify-eyes", "verify"]);
    // The classic pane keeps the order of the list.
    cleanup();
    open(VERIFY, [], { openNewest: false, openDoc: "verify-eyes", openDocAt: "a" });
    await screen.findByText("body of verify");
    expect(slots()).toEqual(["verify", "verify-eyes"]);
  });

  describe("with a sibling of the newest document asked for afterwards", () => {
    // Each document of the pane is 700 px high; a second heading stands 250 px down its own.
    beforeEach(() => {
      vi.spyOn(HTMLElement.prototype, "getBoundingClientRect").mockImplementation(function (this: HTMLElement) {
        const pane = this.closest("[data-doc-scroller]");
        if (!pane || this === pane) return { top: 0, height: 500 } as DOMRect;
        const nth = [...pane.querySelectorAll("[data-doc-slot]")].findIndex((slot) => slot.contains(this));
        return { top: nth * 700 + (this.tagName === "H2" ? 250 : 0) - pane.scrollTop, height: 700 } as DOMRect;
      });
      return () => vi.restoreAllMocks();
    });
    const NOTES = { ...doc("verify-eyes", "verify", 8), body: "First.\n\n## The finding\n\nIt fails." };
    const VERIFY = [NOTES, { ...doc("verify", "verify", 9), body: "Not yet.\n\n---\n_appended 2026-07-09T00:00:00Z_\n\nReady now." }];
    const scroller = () => document.querySelector("[data-doc-scroller]")!;
    const slots = () => [...document.querySelectorAll<HTMLElement>("[data-doc-slot]")].map((el) => el.dataset["docSlot"]);
    /** Nothing was named: the pane lands on the newest, which is not the first of its phase. */
    const landed = async (tray: SessionTrayView[] = []) => {
      const pane = open(VERIFY, tray, { lastSaidAt: "2026-07-20T00:00:00Z" });
      await screen.findByText("Ready now.");
      await screen.findByText("It fails.");
      await waitFor(() => expect(scroller().scrollTop).toBe(700));
      expect(slots()).toEqual(["verify-eyes", "verify"]);
      return pane;
    };

    it("shows what the page asks for, from its top, and lands on the newest no more", async () => {
      const pane = await landed();
      expect(screen.getByText(/the session has gone on since/)).toBeInTheDocument();
      pane.set({ openDoc: "verify-eyes", openDocAt: "b", lastSaidAt: "2026-07-20T00:00:00Z" });
      await screen.findByText("It fails.");
      expect(slots()).toEqual(["verify-eyes", "verify"]);
      expect(scroller().scrollTop).toBe(0);
      // It was said of the newest one.
      expect(screen.queryByText(/the session has gone on since/)).toBeNull();
      // Nor by a tab from there.
      fireEvent.click(screen.getByRole("tab", { name: "P" }));
      fireEvent.click(screen.getByRole("tab", { name: "V" }));
      expect(await screen.findByText("Ready now.")).toBeInTheDocument();
      expect(scroller().scrollTop).toBe(0);
    });

    it("shows what a question on the Tray names, from its top", async () => {
      await landed([trayRow({ prompt: "Read `verify-eyes` first?" })]);
      fireEvent.click(screen.getByRole("tab", { name: /Tray/ }));
      fireEvent.click(await screen.findByRole("button", { name: "verify-eyes" }));
      await screen.findByText("Ready now.");
      expect(slots()).toEqual(["verify-eyes", "verify"]);
      expect(scroller().scrollTop).toBe(0);
    });

    it("stays at a hit's place when the newest one's text is read after it", async () => {
      const pane = await landed();
      // Written again, so that it is read again.
      const again = VERIFY.map((d) => ({ ...d, updated_at: d.updated_at.replace("T00", "T01") }));
      let answer = () => {};
      const late = new Promise<void>((done) => (answer = done));
      mockInvoke.mockImplementation(async (cmd, args) => {
        if (cmd === "session_doc_read" && (args as { slug: string }).slug === "verify") await late;
        return reply(again, cmd, args);
      });
      pane.qc.removeQueries({ queryKey: ["session_doc_read"] });
      pane.qc.setQueryData(["session_doc_list", { sessionId: "s1" }], summaries(again));
      pane.set({ openDoc: "verify-eyes", openDocAt: "b", openDocPlace: { heading: "The finding", part: 1, parts: 2 } });
      await waitFor(() => expect(screen.getByText("It fails.")).toBeInTheDocument());
      await waitFor(() => expect(scroller().scrollTop).toBe(250));
      expect(screen.queryByText("Ready now.")).toBeNull();
      await act(async () => answer());
      expect(await screen.findByText("Ready now.")).toBeInTheDocument();
      expect(scroller().scrollTop).toBe(250);
    });
  });

  it("finds the place of a hit in a document that is asked for after another of its phase", async () => {
    // The heading stands 250 px down its document.
    const box = vi.spyOn(HTMLElement.prototype, "getBoundingClientRect").mockImplementation(function (this: HTMLElement) {
      const pane = this.closest("[data-doc-scroller]");
      const down = this.tagName === "H2" ? 250 : 0;
      return { top: this === pane ? 0 : down - (pane?.scrollTop ?? 0), height: 1000 } as DOMRect;
    });
    try {
      const notes = { ...doc("verify-eyes", "verify", 8), body: "First.\n\n## The finding\n\nIt fails." };
      const pane = open([doc("verify", "verify", 9), notes], [], { openDoc: "verify", openDocAt: "a" });
      await screen.findByText("It fails.");
      pane.set({ openDoc: "verify-eyes", openDocAt: "b", openDocPlace: { heading: "The finding", part: 1, parts: 2 } });
      await waitFor(() => expect(document.querySelector<HTMLElement>("[data-doc-slot]")!.dataset["docSlot"]).toBe("verify-eyes"));
      await waitFor(() => expect(document.querySelector("[data-doc-scroller]")!.scrollTop).toBe(250));
    } finally {
      box.mockRestore();
    }
  });

  it("leaves first place to a document asked for, and follows the phase when there is none", async () => {
    open(DOCS, [trayRow()], { openDoc: "notes" });
    expect(await screen.findByText("body of notes")).toBeInTheDocument();
    cleanup();
    const pane = open([]);
    expect(await screen.findByText("No investigate documents yet.")).toBeInTheDocument();
    pane.set({ sessionPhase: "apply" });
    expect(await screen.findByText("No apply documents yet.")).toBeInTheDocument();
  });
});

describe("tray discard", () => {
  beforeEach(() => {
    mockInvoke.mockReset();
  });

  it("confirms before discarding, then calls discard_choice", async () => {
    await openTray([trayRow()]);
    fireEvent.click(
      await screen.findByRole("button", {
        name: /discard this card without answering/i,
      }),
    );

    // Confirm step exists — a mis-click must not destroy a live question.
    expect(await screen.findByText(/discard this card\?/i)).toBeInTheDocument();
    expect(mockInvoke).not.toHaveBeenCalledWith("discard_choice", expect.anything());

    fireEvent.click(screen.getByRole("button", { name: "Discard" }));
    await waitFor(() =>
      expect(mockInvoke).toHaveBeenCalledWith("discard_choice", {
        choiceId: "c-1",
      }),
    );
  });

  it("never resolves the choice — discarding is not an answer", async () => {
    await openTray([trayRow()]);
    fireEvent.click(
      await screen.findByRole("button", {
        name: /discard this card without answering/i,
      }),
    );
    fireEvent.click(await screen.findByRole("button", { name: "Discard" }));

    await waitFor(() =>
      expect(mockInvoke).toHaveBeenCalledWith("discard_choice", {
        choiceId: "c-1",
      }),
    );
    // The whole point of the trash button: nothing is sent back to the agent.
    expect(mockInvoke).not.toHaveBeenCalledWith(
      "resolve_choice",
      expect.anything(),
    );
  });

  it("cancelling the confirm leaves the card alone", async () => {
    await openTray([trayRow()]);
    fireEvent.click(
      await screen.findByRole("button", {
        name: /discard this card without answering/i,
      }),
    );
    fireEvent.click(await screen.findByRole("button", { name: "Cancel" }));

    expect(mockInvoke).not.toHaveBeenCalledWith(
      "discard_choice",
      expect.anything(),
    );
    expect(screen.getByText("Ship it?")).toBeInTheDocument();
  });

  it("does not offer a second way to answer an approval", async () => {
    // **Changed subject at rc3 D33.** This used to check the warning shown when
    // discarding an approval from the tray. Approvals are no longer answerable
    // here at all — they take the input slot (`ApprovalGate`), and leaving an
    // Approve button (or a Discard) in the tray as well would rebuild the exact
    // defect the gate exists to fix: two paths into one row, which is what
    // produced "I answered it and a second one appeared".
    //
    // Discard was also the wrong verb for a gate. Something is synchronously
    // blocked on the answer, so the explicit no is **Reject**, which tells the
    // hook. Discarding just walked away from a held-open command.
    await openTray([
      trayRow({
        command_text: "gh pr create --base staging",
        prompt: "Run gated command in this session's repo?",
        options: ["Approve", "Reject"],
      }),
    ]);
    // rc3 D35 dropped the pointer notice too: the gate replaces the input box
    // AND halts the session, so it is unmissable without the tray narrating
    // it. An approval simply is not tray business.
    expect(
      await screen.findByText(/No pending input — you're all caught up/i),
    ).toBeInTheDocument();
    expect(screen.queryByText(/APPROVAL/)).toBeNull();
    expect(screen.queryByRole("button", { name: "Approve" })).toBeNull();
    expect(
      screen.queryByRole("button", {
        name: /discard this card without answering/i,
      }),
    ).toBeNull();
  });

  it("does not render a HALT as a tray item — it is a declared state", async () => {
    // The reported defect, verbatim: "An agent-declared halt displays 'One
    // item on tray'. There is nothing on tray... halt is not on tray anymore,
    // its a declared state." The halt lives in the banner above the input box;
    // the durable row is an implementation detail the tray must not count.
    await openTray([
      trayRow({
        kind: "halt",
        options: [],
        prompt: "Waiting on the tinker output.",
      }),
    ]);
    expect(
      await screen.findByText(/No pending input — you're all caught up/i),
    ).toBeInTheDocument();
    // Neither a card…
    expect(screen.queryByText(/Waiting on the tinker output/)).toBeNull();
    // …nor a badge: the Tray pill shows no count for it.
    expect(screen.queryByText("1")).toBeNull();
  });

  it("still lists an ordinary question, which IS parkable", async () => {
    // The division D33 draws: a question waits for you and the session carries
    // on, so it keeps its card, its options and its Discard. Only approvals —
    // where something is blocked right now — lose the tray.
    await openTray([
      trayRow({
        command_text: null,
        prompt: "Which branch should this target?",
        options: ["main", "staging"],
      }),
    ]);
    expect(
      await screen.findByText("Which branch should this target?"),
    ).toBeInTheDocument();
    expect(screen.queryByText(/APPROVAL/)).toBeNull();
    expect(
      screen.getByRole("button", {
        name: /discard this card without answering/i,
      }),
    ).toBeInTheDocument();
  });
});

describe("tray staging (rc3 D34)", () => {
  beforeEach(async () => {
    mockInvoke.mockReset();
    // Both stores are module singletons; start each case from a known state.
    const { useActivityStore } = await import("../stores/activity");
    const { useTrayStaging } = await import("../stores/trayStaging");
    useActivityStore.getState().clearSession("s1");
    useTrayStaging.setState({ staged: {} });
  });

  it("STAGES a pick while the box is open, instead of resolving it", async () => {
    // The user's design, verbatim: "remove the send button on tray items. On
    // Halt, sending a message will also send all of the answers on all tray
    // items." No activity event seeded = nobody working = the box is open —
    // the same isLocked rule the composer reads, so the two surfaces agree.
    await openTray([trayRow()]);
    fireEvent.click(await screen.findByRole("button", { name: "Yes" }));

    expect(await screen.findByText(/staged: Yes/)).toBeInTheDocument();
    expect(screen.getByText(/sends with your message/)).toBeInTheDocument();
    // The defect this replaces: the first click fired resolve_choice, which
    // released the ring and locked the box before the other questions could
    // be answered or a message added.
    expect(mockInvoke).not.toHaveBeenCalledWith(
      "resolve_choice",
      expect.anything(),
    );
  });

  it("lets the user change or withdraw a staged pick", async () => {
    await openTray([trayRow()]);
    fireEvent.click(await screen.findByRole("button", { name: "Yes" }));
    // Re-picking overwrites — staged is a draft, not an answer.
    fireEvent.click(screen.getByRole("button", { name: "No" }));
    expect(await screen.findByText(/staged: No/)).toBeInTheDocument();
    expect(screen.queryByText(/staged: Yes/)).toBeNull();

    fireEvent.click(screen.getByRole("button", { name: "undo" }));
    expect(screen.queryByText(/staged:/)).toBeNull();
    expect(mockInvoke).not.toHaveBeenCalledWith(
      "resolve_choice",
      expect.anything(),
    );
  });

  it("stages even while participants are working — one batch, no exceptions", async () => {
    // **Changed subject at rc3 D35, hours after it was written.** The first
    // version resolved immediately mid-work, on the theory that a parked
    // question should stay answerable any time. The user hit exactly that
    // branch and overruled it: "Clicking on choices on parked questions
    // immediately sends the answer, I thought I was clear on this that answers
    // will be sent in one batch." A click stages, whatever the session is
    // doing; the composer's Send is the only delivery.
    const { useActivityStore } = await import("../stores/activity");
    useActivityStore.getState().setActivity("s1", "busy", { hands: true });

    await openTray([trayRow()]);
    fireEvent.click(await screen.findByRole("button", { name: "Yes" }));

    expect(await screen.findByText(/staged: Yes/)).toBeInTheDocument();
    expect(mockInvoke).not.toHaveBeenCalledWith(
      "resolve_choice",
      expect.anything(),
    );
  });

  it("stages the Other box as it is typed — there is no send on a question", async () => {
    // "I type on the 'other:' box on question, then click send from the input
    // box, all answers including my message will get sent." Typing stages;
    // emptying withdraws; no button exists to press.
    await openTray([trayRow()]);
    const other = await screen.findByPlaceholderText(/Other — type a custom/);
    fireEvent.change(other, { target: { value: "ship it tomorrow" } });
    expect(await screen.findByText(/staged: ship it tomorrow/)).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: /^Send$/ })).toBeNull();

    fireEvent.change(other, { target: { value: "" } });
    expect(screen.queryByText(/staged:/)).toBeNull();
    expect(mockInvoke).not.toHaveBeenCalledWith(
      "resolve_choice",
      expect.anything(),
    );
  });
});

// Round 11 (the user's ideas.md): an untagged session doc is a CUSTOM
// document — its own tab beside Tray | I P A V, named by its slug — so a
// session can surface a task checklist, an issue write-up, a scratchpad,
// whatever the work needs, without bending it into an IPAV phase. The phase
// docs' archived versions (`<slug>@<n>`) are untagged too and must NOT become
// tabs.
describe("custom document tabs", () => {
  beforeEach(() => { mockInvoke.mockReset(); });

  const docs = [
    {
      id: 1,
      session_id: "s1",
      slug: "apply",
      body: "# apply doc",
      phase: "apply",
      created_at: "2026-08-18T10:00:00Z",
      updated_at: "2026-08-18T10:00:00Z",
    },
    {
      id: 2,
      session_id: "s1",
      slug: "tasks.md",
      body: "- [ ] first task",
      phase: null,
      created_at: "2026-08-18T10:01:00Z",
      updated_at: "2026-08-18T10:01:00Z",
    },
    {
      id: 3,
      session_id: "s1",
      slug: "plan@1",
      body: "an archived plan",
      phase: null,
      created_at: "2026-08-18T10:02:00Z",
      updated_at: "2026-08-18T10:02:00Z",
    },
  ];

  function renderDocs(taken: unknown[] = [], documents: "tabs" | "menu" = "tabs") {
    mockInvoke.mockImplementation((cmd: string, args?: unknown) => {
      if (cmd === "list_settled_documents") return Promise.resolve(taken);
      return Promise.resolve(reply(docs, cmd, args));
    });
    const qc = new QueryClient({
      defaultOptions: { queries: { retry: false } },
    });
    const view = render(
      <QueryClientProvider client={qc}>
        <DocumentPane sessionId="s1" sessionPhase="apply" documents={documents} />
      </QueryClientProvider>,
    );
    return { ...view, qc };
  }

  const opened = [2, docs[1].updated_at, docs[1].body];
  it("saves the displayed body while a newer list revision is loading", async () => {
    const { qc } = renderDocs();
    fireEvent.click(await screen.findByRole("tab", { name: "tasks.md" }));
    await screen.findByText("first task");
    const long = { ...docs[1], body: "start\n\n" + "a".repeat(270_000) + "\n\nend" };
    mockInvoke.mockImplementation(async (cmd, args) => reply([long], cmd, args));
    qc.setQueryData(["session_doc_list", { sessionId: "s1" }], summaries([long]));
    await screen.findByText("end");
    let finish!: (row: unknown) => void;
    const delayed = new Promise((resolve) => { finish = resolve; });
    const newer = { ...docs[1], updated_at: docs[2].updated_at, body: "written meanwhile" };
    mockInvoke.mockImplementation(async (cmd, args) => cmd === "session_doc_read" ? delayed : reply([newer], cmd, args));
    mockInvoke.mockClear();
    qc.setQueryData(["session_doc_list", { sessionId: "s1" }], summaries([newer]));
    await waitFor(() => expect(mockInvoke).toHaveBeenCalledWith("session_doc_read", { sessionId: "s1", slug: "tasks.md" }));
    fireEvent.click(screen.getByRole("button", { name: "Edit" }));
    await act(async () => finish(newer));
    const editor = screen.getByRole("textbox", { name: "Edit tasks.md" });
    expect(editor).toHaveValue(long.body);
    fireEvent.change(editor, { target: { value: "mine" } });
    fireEvent.click(screen.getByRole("button", { name: "Save" }));
    expect(mockInvoke).toHaveBeenCalledWith("session_doc_save", {
      sessionId: "s1", slug: "tasks.md", body: "mine", opened: [long.id, long.updated_at, long.body],
    });
  });

  it("keeps the Edit version through a refresh before typing and names the archive", async () => {
    const { qc } = renderDocs();
    fireEvent.click(await screen.findByRole("tab", { name: "tasks.md" }));
    fireEvent.click(await screen.findByRole("button", { name: "Edit" }));
    const changed = docs.map(d => d.id === 2 ? { ...d, id: 4, body: "agent", updated_at: docs[2].updated_at } : d);
    mockInvoke.mockImplementation(async (cmd, args) => reply(changed, cmd, args));
    qc.setQueryData(["session_doc_list", { sessionId: "s1" }], summaries(changed));
    await screen.findByTitle(formatTimestamp(docs[2].updated_at));
    mockInvoke.mockImplementation(async (cmd, args) => cmd === "session_doc_save" ? ["tasks.md@2", "hands", docs[2].updated_at] : reply(changed, cmd, args));
    fireEvent.change(screen.getByRole("textbox", { name: "Edit tasks.md" }), { target: { value: "mine" } });
    fireEvent.click(screen.getByRole("button", { name: "Save" }));
    expect(mockInvoke).toHaveBeenCalledWith("session_doc_save", { sessionId: "s1", slug: "tasks.md", body: "mine", opened });
    expect(await screen.findByText(/hands.*tasks.md@2/)).toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: "Read archived version" }));
    expect(await screen.findByText(/tasks.md@2.*not found/)).toBeInTheDocument();
  });

  it.each(["Cancel", "Save"])("ends the draft hold after same-name recreation and %s", async (finish) => {
    const { qc } = renderDocs();
    const key = ["session_doc_list", { sessionId: "s1" }];
    fireEvent.click(await screen.findByRole("tab", { name: "tasks.md" }));
    fireEvent.click(await screen.findByRole("button", { name: "Edit" }));
    fireEvent.change(screen.getByRole("textbox", { name: "Edit tasks.md" }), { target: { value: "mine" } });
    const archived = docs.map(d => d.id === 2 ? { ...d, slug: "tasks.md@1" } : d);
    qc.setQueryData(key, summaries(archived));
    await screen.findByText(/put away while you were editing/i);
    const recreated = [...archived, { ...docs[1], id: 4, body: "new" }];
    mockInvoke.mockImplementation(async (cmd, args) => reply(recreated, cmd, args));
    qc.setQueryData(key, summaries(recreated));
    await waitFor(() => expect(screen.queryByText(/put away while you were editing/i)).toBeNull());
    fireEvent.click(screen.getByRole("button", { name: finish }));
    await screen.findByRole("button", { name: "Edit" });
    qc.setQueryData(key, summaries(archived));
    await waitFor(() => expect(screen.queryByRole("tab", { name: "tasks.md" })).toBeNull());
  });

  it.each(["tabs", "menu"] as const)("keeps unsaved words when an open document is put away (%s)", async (mode) => {
    const { qc } = renderDocs([], mode);
    const key = ["session_doc_list", { sessionId: "s1" }];
    await screen.findByText("apply doc");
    if (mode === "tabs") fireEvent.click(screen.getByRole("tab", { name: "tasks.md" }));
    else fireEvent.change(screen.getByRole("combobox"), { target: { value: "tasks.md" } });
    fireEvent.click(await screen.findByRole("button", { name: "Edit" }));
    const editor = screen.getByRole("textbox", { name: "Edit tasks.md" });
    fireEvent.change(editor, { target: { value: "my unsaved answer" } });
    qc.setQueryData(key, summaries(docs.map(d => d.id === 2 ? { ...d, body: "another version" } : d)));
    await waitFor(() => expect(editor).toHaveValue("my unsaved answer"));
    qc.setQueryData(key, summaries(docs.map(d => d.id === 2 ? { ...d, slug: "tasks.md@1" } : d)));
    expect(await screen.findByText(/put away while you were editing/i)).toBeInTheDocument();
    expect(screen.getByRole("textbox", { name: "Edit tasks.md" })).toHaveValue("my unsaved answer");
    if (mode === "tabs") {
      mockInvoke.mockRejectedValueOnce(new Error("Save failed"));
      fireEvent.click(screen.getByRole("button", { name: "Save" }));
      await screen.findByText(/Save failed/);
      expect(editor).toHaveValue("my unsaved answer");
      fireEvent.click(screen.getByRole("button", { name: "Save" }));
      await waitFor(() => expect(mockInvoke).toHaveBeenCalledWith("session_doc_save", {
        sessionId: "s1", slug: "tasks.md", body: "my unsaved answer", opened,
      }));
    } else {
      fireEvent.change(editor, { target: { value: docs[1].body } }); // Undo must leave Save and Cancel available.
      fireEvent.click(screen.getByRole("button", { name: "Cancel" }));
    }
    await waitFor(() => expect(screen.queryByRole("textbox", { name: "Edit tasks.md" })).toBeNull());
    expect(screen.queryByText(/put away while you were editing/i)).toBeNull();
  });

  it("keeps a settled document in its own classic tab without a badge, with a human-only return", async () => {
    renderDocs(["s1", "s2"].map((session_id, id) => ({
      id, session_id, slug: "tasks.md", audit_id: id + 2, source_slug: "lead", source_session: "alpha",
      at: new Date().toISOString(), expires_at: new Date(Date.now() + 60000).toISOString(), why: "sent",
    })));
    const tab = await screen.findByRole("tab", { name: "tasks.md" });
    expect(tab).not.toHaveTextContent("FOR YOU");
    fireEvent.click(await screen.findByRole("button", { name: "Taken off · 1" }));
    fireEvent.click(screen.getByRole("button", { name: "Put it back: tasks.md" }));
    expect(mockInvoke).not.toHaveBeenCalledWith("put_document_back", expect.anything());
    fireEvent.click(tab);
    expect(await screen.findByText("first task")).toBeInTheDocument();
  });

  it("reports an unreadable history and keeps known rows through a failed refresh", async () => {
    let fail = true;
    mockInvoke.mockImplementation(async (cmd, args) => {
      if (cmd.startsWith("session_doc_")) return reply(docs, cmd, args);
      if (cmd !== "list_settled_documents") return [];
      if (fail) throw new Error("offline");
      return [{ id: 2, session_id: "s1", slug: "tasks.md", audit_id: 7, source_slug: "lead", source_session: "alpha",
        at: new Date().toISOString(), expires_at: new Date(Date.now() + 60000).toISOString(), why: "sent" }];
    });
    const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
    render(
      <QueryClientProvider client={client}>
        <DocumentPane sessionId="s1" sessionPhase="apply" />
      </QueryClientProvider>,
    );
    const warning = "Could not read which documents were taken off your list.";
    expect(await screen.findByText(warning)).toBeInTheDocument();
    const refresh = () => client.invalidateQueries({ queryKey: ["list_settled_documents"] });
    fail = false;
    await refresh();
    fireEvent.click(await screen.findByRole("button", { name: "Taken off · 1" }));
    fail = true;
    await refresh();
    await waitFor(() => expect(client.getQueryState(["list_settled_documents", {}])?.status).toBe("error"));
    expect(screen.queryByText(warning)).toBeNull();
    expect(screen.getByRole("button", { name: "Put it back: tasks.md" })).toBeInTheDocument();
  });

  it("offers an untagged doc as its own tab, and not the archived versions", async () => {
    renderDocs();
    // The custom tab appears once the live list lands.
    const tab = await screen.findByRole("tab", { name: "tasks.md" });
    expect(tab).toBeInTheDocument();
    expect(screen.queryByRole("tab", { name: "plan@1" })).toBeNull();
    // Phase docs are still where they were — under their phase, not as tabs.
    expect(screen.queryByRole("tab", { name: "apply" })).toBeNull();
  });

  it("shows the custom doc when its tab is picked, and returns to a phase on click", async () => {
    renderDocs();
    fireEvent.click(await screen.findByRole("tab", { name: "tasks.md" }));
    expect(await screen.findByText("first task")).toBeInTheDocument();
    // Back to the phase view via its pill.
    fireEvent.click(screen.getByRole("tab", { name: "A" }));
    await waitFor(() =>
      expect(screen.queryByText("first task")).toBeNull(),
    );
    expect(await screen.findByText("apply doc")).toBeInTheDocument();
  });

  // Feedback #89: a `user_action` doc's tab says it is for the user.
  it("badges an action item's tab and shows it when picked", async () => {
    const eod = {
      id: 4,
      session_id: "s1",
      slug: "eod-draft",
      body: "Today we shipped the thing.",
      phase: null,
      kind: "user_action",
      created_at: "2026-08-18T10:03:00Z",
      updated_at: "2026-08-18T10:03:00Z",
    };
    mockInvoke.mockImplementation(async (cmd, args) => reply([...docs, eod], cmd, args));
    const qc = new QueryClient({ defaultOptions: { queries: { retry: false } } });
    render(
      <QueryClientProvider client={qc}>
        <DocumentPane sessionId="s1" sessionPhase="apply" />
      </QueryClientProvider>,
    );
    const tab = await screen.findByRole("tab", { name: /eod-draft/ });
    expect(tab).toHaveTextContent("FOR YOU");
    expect(screen.getAllByTestId("action-item-badge")).toHaveLength(1);
    expect(screen.getByRole("tab", { name: "tasks.md" })).not.toHaveTextContent("FOR YOU");
    fireEvent.click(tab);
    expect(await screen.findByText("Today we shipped the thing.")).toBeInTheDocument();
    expect(tab).toHaveAttribute("aria-selected", "true");
  });

  // Round 12 — the user's ideas.md: custom documents are the user's to edit,
  // delete and create; the I/P/A/V documents stay the participants'.
  it("lets the user edit a custom document, and offers no editor on a phase doc", async () => {
    renderDocs();
    // Phase doc: no editor.
    expect(await screen.findByText("apply doc")).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Edit" })).toBeNull();
    // Custom doc: Edit → textarea → Save calls session_doc_save with the body.
    fireEvent.click(screen.getByRole("tab", { name: "tasks.md" }));
    fireEvent.click(await screen.findByRole("button", { name: "Edit" }));
    const box = screen.getByRole("textbox", { name: "Edit tasks.md" });
    fireEvent.change(box, { target: { value: "- [x] first task" } });
    fireEvent.click(screen.getByRole("button", { name: "Save" }));
    await waitFor(() =>
      expect(mockInvoke).toHaveBeenCalledWith("session_doc_save", {
        sessionId: "s1",
        slug: "tasks.md",
        body: "- [x] first task", opened,
      }),
    );
  });

  it("keeps Delete enabled in place during a background list refresh", async () => {
    const { qc } = renderDocs();
    fireEvent.click(await screen.findByRole("tab", { name: "tasks.md" }));
    const button = await screen.findByRole("button", { name: "Delete tasks.md" });
    let finish!: (rows: unknown[]) => void;
    const pending = new Promise((resolve) => { finish = resolve; });
    mockInvoke.mockImplementation(async (cmd, args) => cmd === "session_doc_list" ? pending : reply(docs, cmd, args));
    const key = ["session_doc_list", { sessionId: "s1" }];
    const refresh = qc.invalidateQueries({ queryKey: key });
    // Let the query observer publish its fetching state before inspecting the button.
    await act(async () => { await new Promise((resolve) => setTimeout(resolve, 0)); });
    expect(qc.getQueryState(key)?.fetchStatus).toBe("fetching");
    expect(screen.getByRole("button", { name: "Delete tasks.md" })).toBe(button);
    expect(button).toBeEnabled();
    await act(async () => { finish(summaries(docs)); await refresh; });
    expect(button).toBeEnabled();
  });

  it("keeps Delete enabled in place after a failed list refresh with matching cached rows", async () => {
    const { qc } = renderDocs();
    fireEvent.click(await screen.findByRole("tab", { name: "tasks.md" }));
    const button = await screen.findByRole("button", { name: "Delete tasks.md" });
    const key = ["session_doc_list", { sessionId: "s1" }];
    const cached = qc.getQueryData(key);
    expect(cached).toEqual(summaries(docs));
    mockInvoke.mockImplementation(async (cmd, args) => {
      if (cmd === "session_doc_list") throw new Error("List unavailable");
      return reply(docs, cmd, args);
    });
    await act(async () => {
      await qc.invalidateQueries({ queryKey: key });
      // Let the pane observe the failed refresh before checking the control.
      await new Promise((resolve) => setTimeout(resolve, 0));
    });
    expect(qc.getQueryState(key)?.status).toBe("error");
    expect(qc.getQueryData(key)).toBe(cached);
    expect(screen.getByRole("button", { name: "Delete tasks.md" })).toBe(button);
    expect(button).toBeEnabled();
  });

  it("disables Delete in place during a text refresh, on failure and until the list catches up", async () => {
    const { qc } = renderDocs();
    fireEvent.click(await screen.findByRole("tab", { name: "tasks.md" }));
    const button = { name: "Delete tasks.md" };
    const original = await screen.findByRole("button", button);
    const checkDisabled = () => {
      expect(screen.getByRole("button", button)).toBe(original);
      expect(original).toBeDisabled();
      expect(original.title).toMatch(/displayed text/i);
      fireEvent.click(original);
      expect(screen.queryByRole("dialog")).toBeNull();
    };
    const key = ["session_doc_list", { sessionId: "s1" }];
    const listed = { ...docs[1], body: "changed" };
    const ahead = { ...listed, id: 7, body: "current" };
    let fail!: () => void;
    const pending = new Promise((_, reject) => { fail = () => reject(new Error("Read failed")); });
    mockInvoke.mockClear();
    mockInvoke.mockImplementation(async (cmd) => cmd === "session_doc_read" ? pending : []);
    qc.setQueryData(key, summaries([listed]));
    await waitFor(() => expect(mockInvoke).toHaveBeenCalledWith("session_doc_read", expect.anything()));
    expect(screen.getByText("first task")).toBeInTheDocument();
    checkDisabled();
    await act(async () => fail());
    await screen.findByText(/Read failed/);
    checkDisabled();
    mockInvoke.mockResolvedValueOnce(ahead);
    fireEvent.click(screen.getByRole("button", { name: "Try again" }));
    await screen.findByText("current");
    checkDisabled();
    qc.setQueryData(key, summaries([ahead]));
    await waitFor(() => expect(original).toBeEnabled());
    expect(screen.getByRole("button", button)).toBe(original);
  });

  it("sends the snapshot from Delete even if the name is reused before confirmation", async () => {
    const { qc } = renderDocs();
    fireEvent.click(await screen.findByRole("tab", { name: "tasks.md" }));
    fireEvent.click(await screen.findByRole("button", { name: "Delete tasks.md" }));
    const replacement = { ...docs[1], id: 9, body: "replacement" };
    mockInvoke.mockClear();
    mockInvoke.mockImplementation(async (cmd, args) => {
      if (cmd === "session_doc_delete") throw { message: "Written again. Reopen it." };
      return reply([replacement], cmd, args);
    });
    qc.setQueryData(["session_doc_list", { sessionId: "s1" }], summaries([replacement]));
    await screen.findByText("replacement");
    fireEvent.click(screen.getByRole("button", { name: "Delete" }));
    await screen.findByText(/Written again\. Reopen/);
    expect(mockInvoke).toHaveBeenCalledWith("session_doc_delete", { sessionId: "s1", slug: "tasks.md", opened });
    await waitFor(() => expect(mockInvoke).toHaveBeenCalledWith("session_doc_list", { sessionId: "s1" }));
    expect(screen.getByText("replacement")).toBeInTheDocument();
  });

  it("deletes a custom document only after the confirm", async () => {
    renderDocs();
    fireEvent.click(await screen.findByRole("tab", { name: "tasks.md" }));
    fireEvent.click(await screen.findByRole("button", { name: "Delete tasks.md" }));
    // Nothing yet — the dialog asks.
    expect(mockInvoke).not.toHaveBeenCalledWith("session_doc_delete", expect.anything());
    fireEvent.click(screen.getByRole("button", { name: "Delete" }));
    await waitFor(() =>
      expect(mockInvoke).toHaveBeenCalledWith("session_doc_delete", {
        sessionId: "s1",
        slug: "tasks.md",
        opened,
      }),
    );
  });

  it("creates a custom document from the + pill and opens it", async () => {
    renderDocs();
    fireEvent.click(await screen.findByRole("button", { name: "New custom document" }));
    const name = screen.getByRole("textbox", { name: "New document name" });
    fireEvent.change(name, { target: { value: "checklist" } });
    fireEvent.click(screen.getByRole("button", { name: "Create" }));
    await waitFor(() =>
      expect(mockInvoke).toHaveBeenCalledWith("session_doc_save", {
        sessionId: "s1",
        slug: "checklist",
        body: "", opened: null,
      }),
    );
  });

  it("shows the backend's refusal instead of a silent no-op", async () => {
    renderDocs();
    mockInvoke.mockImplementation((cmd, args) => {
      if (cmd === "session_doc_save")
        return Promise.reject(new Error("`plan` is a phase name — the I/P/A/V documents are the participants'"));
      if (cmd.startsWith("session_doc_")) return Promise.resolve(reply(docs, cmd, args));
      return Promise.resolve([]);
    });
    fireEvent.click(await screen.findByRole("button", { name: "New custom document" }));
    fireEvent.change(screen.getByRole("textbox", { name: "New document name" }), {
      target: { value: "plan" },
    });
    fireEvent.click(screen.getByRole("button", { name: "Create" }));
    expect(await screen.findByText(/is a phase name/)).toBeInTheDocument();
  });

  it("wraps the custom tabs instead of scrolling them sideways (DESIGN.md amendment 4)", async () => {
    renderDocs();
    await screen.findByRole("tab", { name: "tasks.md" });
    const strip = screen.getByTestId("custom-doc-strip");
    // The strip draws no box, so its tabs wrap across the whole tab row.
    expect(strip).toHaveClass("contents");
    expect(strip.closest('[role="tablist"]')).toHaveClass("flex-wrap");
    expect(strip.className).not.toContain("overflow-x");
    expect(strip).not.toHaveAttribute("data-overflow-x-ok");
    // The "+" stays at the end of the tabs.
    expect(strip.lastElementChild).toHaveAccessibleName("New custom document");
  });
});

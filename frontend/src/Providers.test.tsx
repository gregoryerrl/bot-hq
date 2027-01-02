import { act, fireEvent, render, waitFor } from "@testing-library/react";
import { useQueryClient } from "@tanstack/react-query";
import { describe, it, expect, vi, beforeEach } from "vitest";
import { invoke } from "@tauri-apps/api/core";
import { listen, type Event, type EventCallback } from "@tauri-apps/api/event";
import { inTurn } from "./lib/staging";
import { MemoryRouter } from "react-router-dom";
import { MessageBox } from "./relay/MessageBox";
import { Providers } from "./Providers";
import { useSessionDocuments } from "./hooks/useSessionDocuments";
import { useTauriQuery } from "./hooks/useInvoke";
import { useSessionComposer } from "./hooks/useSessionComposer";
import { ChatInput } from "./components/ChatInput";
import { DocumentPane } from "./components/DocumentPane";
import { useActivityStore } from "./stores/activity";
import { useHealthStore } from "./stores/health";
import { slotKey } from "./lib/participants";
import { useContextStore } from "./stores/context";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn() }));
vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn() }));
vi.mock("@tauri-apps/plugin-notification", () => ({
  isPermissionGranted: vi.fn(async () => true),
  requestPermission: vi.fn(async () => "granted"),
  sendNotification: vi.fn(),
}));

const mockInvoke = vi.mocked(invoke);
const mockListen = vi.mocked(listen);

// ===========================================================================
// M12 — the SLOT-SHAPED wire, at its call site
//
// `busyBySlot` and `seedRuntimeStores` are both pinned in stores/runtime.test.ts.
// Neither pin reaches THIS file, and this file is the only thing that connects
// them to the backend: re-keying the `session:activity` payload inline here to
// the literals `brian` / `rain` left the whole suite green (verified 2026-08-12,
// 291 passed). `tsc` then flagged only the now-unused import — one line a
// re-keying edit would delete with it.
//
// So these tests do not exercise the unpackers. They fire the EVENT and read the
// STORE, which is the only path that fails when the wire between them is cut.
// ===========================================================================

/** Every `session:*` handler `GlobalEventSync` subscribed, by event name. */
const handlers = new Map<string, (payload: unknown) => void>();

function emit(event: string, payload: unknown) {
  const handler = handlers.get(event);
  if (!handler) throw new Error(`nothing subscribed to "${event}"`);
  handler(payload);
}

function renderProviders() {
  return render(
    <Providers>
      <div />
    </Providers>,
  );
}

/** One `get_session_runtime` row; every field the backfill reads is present. */
function runtimeRow(over: Record<string, unknown> = {}) {
  return {
    session_id: "s1",
    activity: "busy",
    slot0_busy: true,
    slot1_busy: false,
    slot0_health: "stalled",
    slot1_health: "dead",
    attention: null,
    working: null,
    pause_detail: null,
    ...over,
  };
}

describe("Providers — the slot-shaped runtime wire", () => {
  beforeEach(() => {
    handlers.clear();
    mockInvoke.mockReset();
    mockListen.mockReset();
    mockListen.mockImplementation(
      async (event: string, handler: EventCallback<unknown>) => {
        handlers.set(event, (payload) =>
          handler({ event, id: 0, payload } as Event<unknown>),
        );
        return () => {};
      },
    );
    // `get_session_runtime` is the only command Providers itself calls.
    mockInvoke.mockImplementation(async (cmd) => cmd === "get_staged_response" ? null : []);
    useActivityStore.setState({ bySession: {}, busyBySession: {} });
    useHealthStore.setState({
      bySession: {},
      attentionBySession: {},
    });
  });

  it("combines the local Save and its event without refetching another session", async () => {
    let doc = { id: 1, session_id: "sample", slug: "note", phase: null, kind: null, body: "first",
      created_at: "2026-01-01T00:00:00Z", updated_at: "2026-01-01T00:00:00Z" };
    mockInvoke.mockImplementation(async (cmd, args) => {
      if (cmd === "session_doc_save") {
        doc = { ...doc, body: "second" };
        emit("session:doc_changed", { session_id: doc.session_id });
        return null;
      }
      if (cmd === "session_doc_list" && (args as { sessionId: string }).sessionId === doc.session_id) {
        const { body, ...meta } = doc;
        return [{ ...meta, bytes: body.length }];
      }
      return cmd === "session_doc_read" ? doc : [];
    });
    function Other() { useSessionDocuments("other"); return null; }
    const view = render(<Providers><Other /><DocumentPane sessionId="sample" openDoc="note" /></Providers>);
    fireEvent.click(await view.findByRole("button", { name: "Edit" }));
    fireEvent.change(view.getByRole("textbox"), { target: { value: "second" } });
    mockInvoke.mockClear();
    fireEvent.click(view.getByRole("button", { name: "Save" }));
    await view.findByText("second", { selector: "p" });
    expect(mockInvoke.mock.calls.filter(([cmd]) => cmd === "session_doc_list")).toEqual([
      ["session_doc_list", { sessionId: "sample" }],
    ]);
  });

  it("coalesces document changes by session and refreshes both global lists once", async () => {
    function Lists() {
      useSessionDocuments("one");
      useSessionDocuments("two");
      useTauriQuery("list_action_items", { done: true });
      useTauriQuery("list_settled_documents");
      return null;
    }
    const view = render(<Providers><Lists /></Providers>);
    await waitFor(() => expect(handlers.has("session:doc_changed")).toBe(true));
    mockInvoke.mockClear();
    for (let i = 0; i < 4; i++) emit("session:doc_changed", { session_id: "one" });
    await waitFor(() => expect(mockInvoke.mock.calls.filter(([cmd]) =>
      ["session_doc_list", "list_action_items", "list_settled_documents"].includes(cmd))).toHaveLength(3));
    expect(mockInvoke.mock.calls.filter(([cmd]) => cmd === "session_doc_list")).toEqual([
      ["session_doc_list", { sessionId: "one" }],
    ]);
    for (const key of ["list_action_items", "list_settled_documents"]) {
      expect(mockInvoke.mock.calls.filter(([cmd]) => cmd === key)).toHaveLength(1);
    }
    mockInvoke.mockClear();
    emit("session:doc_changed", { session_id: "two" });
    view.unmount();
    await new Promise((r) => setTimeout(r, 100));
    expect(mockInvoke).not.toHaveBeenCalledWith("session_doc_list", expect.anything());
  });

  it.each(["session:doc_changed", "session:resync"])("keeps a lone %s during the first document read", async (event) => {
    let finish!: (rows: unknown[]) => void;
    const earlier = new Promise<unknown[]>((resolve) => { finish = resolve; });
    let calls = 0;
    mockInvoke.mockImplementation(async (cmd) => {
      if (cmd !== "session_doc_list") return [];
      return ++calls === 1 ? earlier : [{ slug: "current" }];
    });
    function List() {
      return <p>{useSessionDocuments("sample").data?.[0]?.slug}</p>;
    }
    const view = render(<Providers><List /></Providers>);
    await waitFor(() => expect(calls).toBe(1));
    emit(event, { session_id: "sample" });
    await waitFor(() => expect(calls).toBe(2), { timeout: 600 });
    await act(async () => finish([{ slug: "stale" }]));
    expect(await view.findByText("current")).toBeInTheDocument();
    expect(calls).toBe(2);
  });

  it.each(["session:doc_changed", "session:closed", "session:created", "session:list_changed", "session:resync"])(
    "reads a project's document list again on %s",
    async (event) => {
      function Inventory() {
        useTauriQuery("list_project_documents", { project: "p" });
        return null;
      }
      render(<Providers><Inventory /></Providers>);
      const reads = () => mockInvoke.mock.calls.filter(([cmd]) => cmd === "list_project_documents").length;
      await waitFor(() => expect(handlers.has(event)).toBe(true));
      await waitFor(() => expect(reads()).toBe(1));
      emit(event, { session_id: "one" });
      await waitFor(() => expect(reads()).toBe(2), { timeout: 600 });
    },
  );

  it.each(["session:closed", "session:created", "session:list_changed", "project:changed"])(
    "reads which Driver each project has again on %s",
    async (event) => {
      let client: import("@tanstack/react-query").QueryClient | undefined;
      function Probe() { client = useQueryClient(); return null; }
      render(<Providers><Probe /></Providers>);
      await waitFor(() => expect(handlers.has(event)).toBe(true));
      client!.setQueryData(["list_projects", {}], []);
      emit(event, { session_id: "one" });
      expect(client!.getQueryState(["list_projects", {}])?.isInvalidated).toBe(true);
    },
  );

  // Registered, unregistered or given another folder: a session open there is another project's.
  it.each(["project:changed", "cl:changed"])("reads whose each session is, and each project's documents, again on %s", async (event) => {
    function Places() {
      useTauriQuery("get_session_project_info", { sessionId: "one" });
      useTauriQuery("list_project_documents", { project: "p" });
      return null;
    }
    render(<Providers><Places /></Providers>);
    const reads = () => ["get_session_project_info", "list_project_documents"].map((c) => mockInvoke.mock.calls.filter(([cmd]) => cmd === c).length);
    await waitFor(() => expect(handlers.has(event)).toBe(true));
    await waitFor(() => expect(reads()).toEqual([1, 1]));
    emit(event, { project: "p" });
    await waitFor(() => expect(reads()).toEqual([2, 2]), { timeout: 600 });
  });

  it("queues one trailing list read when another burst arrives mid-refresh", async () => {
    let finish!: (rows: unknown[]) => void;
    const slow = new Promise<unknown[]>((resolve) => { finish = resolve; });
    let calls = 0;
    mockInvoke.mockImplementation(async (cmd) => {
      if (cmd !== "session_doc_list") return [];
      return ++calls === 2 ? slow : [{ slug: String(calls) }];
    });
    function List() {
      return <p>{useSessionDocuments("sample").data?.[0]?.slug}</p>;
    }
    const view = render(<Providers><List /></Providers>);
    await view.findByText("1");
    const change = () => emit("session:doc_changed", { session_id: "sample" });
    change();
    await waitFor(() => expect(calls).toBe(2));
    change();
    change();
    await act(async () => finish([{ slug: "2" }]));
    await waitFor(() => expect(calls).toBe(3), { timeout: 600 });
    expect(await view.findByText("3")).toBeInTheDocument();
  });

  it("refreshes a changed roster and clears only the replaced agent's meter", async () => {
    let client: import("@tanstack/react-query").QueryClient | undefined;
    function Probe() { client = useQueryClient(); return null; }
    render(<Providers><Probe /></Providers>);
    await waitFor(() => expect(handlers.has("session:participant_changed")).toBe(true));
    const reading = { usedTokens: 900, contextWindow: 1000 };
    useContextStore.setState({ bySession: { s1: { hands: reading, eyes: reading }, s2: { hands: reading } } });
    const key = ["list_session_participants", { sessionId: "s1" }];
    client!.setQueryData(key, []);
    emit("session:participant_changed", { session_id: "s1", agent: "hands" });
    expect(useContextStore.getState().bySession.s1.hands).toBeUndefined();
    expect(useContextStore.getState().bySession.s1.eyes).toEqual(reading);
    expect(useContextStore.getState().bySession.s2.hands).toEqual(reading);
    expect(client!.getQueryState(key)?.isInvalidated).toBe(true);
  });

  it("keeps the point at which a context is compacted with its reading", async () => {
    render(<Providers><span /></Providers>);
    await waitFor(() => expect(handlers.has("session:agent_context")).toBe(true));
    const reading = { session_id: "s1", used_tokens: 300_000, context_window: 1_000_000 };
    emit("session:agent_context", { ...reading, agent: "hands", compacts_at: 367_000 });
    emit("session:agent_context", { ...reading, agent: "eyes", compacts_at: null });
    const { hands, eyes } = useContextStore.getState().bySession.s1;
    expect(hands).toEqual({ usedTokens: 300_000, contextWindow: 1_000_000, compactsAt: 367_000, receivedAt: expect.any(String) });
    expect(eyes?.compactsAt).toBeNull();
  });

  it("refreshes effort metadata without dropping the existing context meter", async () => {
    let client: import("@tanstack/react-query").QueryClient | undefined;
    function Probe() { client = useQueryClient(); return null; }
    render(<Providers><Probe /></Providers>);
    await waitFor(() => expect(handlers.has("session:participant_changed")).toBe(true));
    const reading = { usedTokens: 900, contextWindow: 1000 };
    useContextStore.setState({ bySession: { s1: { hands: reading } } });
    const key = ["list_session_participants", { sessionId: "s1" }];
    client!.setQueryData(key, []);
    emit("session:participant_changed", { session_id: "s1", agent: "hands", context_reset: false });
    expect(useContextStore.getState().bySession.s1.hands).toEqual(reading);
    expect(client!.getQueryState(key)?.isInvalidated).toBe(true);
  });

  it("reads the findings again when a card is withdrawn: one about it blocks no commit any more", async () => {
    let client: import("@tanstack/react-query").QueryClient | undefined;
    function Probe() { client = useQueryClient(); return null; }
    render(<Providers><Probe /></Providers>);
    await waitFor(() => expect(handlers.has("session:choice_resolved")).toBe(true));
    const keys = [["list_session_findings", { sessionId: "s1" }], ["list_session_tray", { sessionId: "s1" }]];
    for (const key of keys) client!.setQueryData(key, []);
    // Two listeners hear it; the map above holds the last.
    for (const [event, handler] of mockListen.mock.calls) {
      if (event === "session:choice_resolved") handler({ event, id: 0, payload: { choice_id: "g1", picked: "(withdrawn)" } });
    }
    for (const key of keys) expect(client!.getQueryState(key)?.isInvalidated).toBe(true);
  });

  it("refreshes the prod_read marker when a library file changes", async () => {
    let client: import("@tanstack/react-query").QueryClient | undefined;
    function Probe() { client = useQueryClient(); return null; }
    render(<Providers><Probe /></Providers>);
    await waitFor(() => expect(handlers.has("cl:changed")).toBe(true));
    const key = ["get_project_prod_read_readiness", { project: "p" }];
    client!.setQueryData(key, { fields: ["database"], path: "/x/policy.yaml", start_line: 1, end_line: 3 });
    emit("cl:changed", { project: "p" });
    expect(client!.getQueryState(key)?.isInvalidated).toBe(true);
  });

  it("refreshes configuration queries after a delegated settings change", async () => {
    let client: import("@tanstack/react-query").QueryClient | undefined;
    function Probe() { client = useQueryClient(); return null; }
    render(<Providers><Probe /></Providers>);
    await waitFor(() => expect(handlers.has("configuration:changed")).toBe(true));
    client!.setQueryData(["list_roles"], [{ id: 1 }]);
    client!.setQueryData(["get_session_policy", "s1"], { push_gate: "ask" });
    emit("configuration:changed", {});
    expect(client!.getQueryState(["list_roles"])?.isInvalidated).toBe(true);
    expect(client!.getQueryState(["get_session_policy", "s1"])?.isInvalidated).toBe(true);
  });

  // issues.md #3: the composer's persisted draft is cleared by SessionView's
  // handler ONLY for the session on screen. A staged message delivered to any
  // other session left `bothq:draft:<sid>` holding the sent text, and the box
  // refilled on return. This is the global half: any session, no view needed.
  it("resyncs the chat history too, not only the event-backed side queries (round 8)", async () => {
    // A lagged burst drops MessagePersisted events; the emitter recovers a
    // skipped row only when a later row in that session arrives, so the tail of
    // the burst stays missing until a remount unless the resync refetches
    // get_session_messages (ChatPane re-seeds the store from it).
    const { RESYNC_KEYS } = await import("./Providers");
    expect(RESYNC_KEYS).toContain("get_session_messages");
    expect(RESYNC_KEYS).toContain("get_staged_response");
    expect(RESYNC_KEYS).toContain("get_session");
    // And the resync handler is subscribed at all.
    renderProviders();
    await waitFor(() => expect(handlers.has("session:resync")).toBe(true));
    // The dropped event may have replaced a model. Query invalidation alone
    // cannot repair an event-only meter; old usage must become unknown.
    useContextStore.setState({ bySession: { s1: { hands: { usedTokens: 900, contextWindow: 1000 } } } });
    emit("session:resync", {});
    expect(useContextStore.getState().bySession.s1?.hands).toBeUndefined();
  });

  it("reconciles a delivered message after a failed read instead of leaving it editable", async () => {
    const sessionId = "retry";
    const key = "bothq:draft:" + sessionId;
    let reads = 0;
    mockInvoke.mockImplementation(async (cmd) => {
      if (cmd !== "get_staged_response") return [];
      if (++reads === 1) return { id: "A", text: "delivered", picks: [] };
      if (reads === 2) throw new Error("offline");
      return null;
    });
    function Box() {
      const { inputProps } = useSessionComposer(sessionId, []);
      return <ChatInput {...inputProps} activity="idle" />;
    }
    const page = render(<Providers><Box /></Providers>);
    await waitFor(() => expect(page.getByRole("textbox")).toHaveValue("delivered"));
    localStorage.setItem(key, "delivered");
    act(() => emit("session:stage_delivered", { session_id: sessionId, choice_ids: [] }));
    await waitFor(() => expect(reads).toBe(3));
    await waitFor(() => expect(page.getByRole("textbox")).toHaveValue(""));
    expect(localStorage.getItem(key)).toBeNull();
    expect(mockInvoke).not.toHaveBeenCalledWith("broadcast_message", expect.anything());
  });

  it.each(["page", "station"])("reconciles on Check again at the %s without a resync", async (where) => {
    const sessionId = "check-again";
    const key = "bothq:draft:" + sessionId;
    let offline = false;
    let reads = 0;
    mockInvoke.mockImplementation(async (cmd) => {
      if (cmd !== "get_staged_response") return [];
      if (offline) {
        if (++reads <= 3) throw new Error("offline");
        return null;
      }
      return { id: "A", text: "already sent", picks: [] };
    });
    function Box() {
      const { inputProps } = useSessionComposer(sessionId, []);
      return <ChatInput {...inputProps} activity="idle" />;
    }
    const page = render(<Providers><MemoryRouter>
      <section aria-label="page"><Box /></section>
      <section aria-label="station"><MessageBox sessionId={sessionId} whose="Driver" label="Message" sendLabel="Send" placeholder="" effect={null} /></section>
    </MemoryRouter></Providers>);
    const box = page.getByLabelText("page").querySelector("textarea")!;
    await waitFor(() => expect(box).toHaveValue("already sent"));
    localStorage.setItem(key, "already sent");
    offline = true;
    await act(async () => {
      emit("session:stage_delivered", { session_id: sessionId, choice_ids: [] });
      await inTurn(sessionId, async () => {});
    });
    expect(reads).toBe(3);
    expect(box).toHaveAttribute("readonly");
    const buttons = page.getAllByRole("button", { name: "Check again" });
    expect(buttons).toHaveLength(2);
    fireEvent.click(buttons.find((b) => page.getByLabelText(where).contains(b))!);
    await waitFor(() => expect(box).not.toHaveAttribute("readonly"));
    expect(box).toHaveValue("");
    expect(localStorage.getItem(key)).toBeNull();
    expect(reads).toBe(4);
    expect(page.queryByRole("button", { name: "Check again" })).toBeNull();
    expect(mockInvoke).not.toHaveBeenCalledWith("broadcast_message", expect.anything());
  });

  it.each([true, false])("retries on resync with the original delivery guards (edited %s)", async (edited) => {
    const { useTrayStaging } = await import("./stores/trayStaging");
    const sessionId = "resync";
    const key = "bothq:draft:" + sessionId;
    let reads = 0;
    mockInvoke.mockImplementation(async (cmd) => {
      if (cmd !== "get_staged_response") return [];
      if (++reads <= 3) throw new Error("offline");
      return null;
    });
    renderProviders();
    localStorage.setItem(key, "first");
    useTrayStaging.getState().stage(sessionId, "answered", "first");
    emit("session:stage_delivered", { session_id: sessionId, choice_ids: ["answered"] });
    await inTurn(sessionId, async () => {});
    expect(reads).toBe(3);
    expect(localStorage.getItem(key)).toBe("first");
    expect(useTrayStaging.getState().checking.has(sessionId)).toBe(true);
    if (edited) localStorage.setItem(key, "second");
    emit("session:resync", {});
    await waitFor(() => expect(useTrayStaging.getState().checking.has(sessionId)).toBe(false));
    expect(reads).toBe(4);
    expect(localStorage.getItem(key)).toBe(edited ? "second" : null);
    expect(useTrayStaging.getState().staged[sessionId]).toBeUndefined();
    localStorage.removeItem(key);
  });

  it.each(["newer", "failed", "taken back", "already editing"])("decides once after the pending change (%s)", async (caseName) => {
    const { useTrayStaging } = await import("./stores/trayStaging");
    let client!: import("@tanstack/react-query").QueryClient;
    function Probe() { client = useQueryClient(); return null; }
    render(<Providers><Probe /></Providers>);
    await waitFor(() => expect(handlers.has("session:stage_delivered")).toBe(true));
    const key = ["get_staged_response", { sessionId: "s2" }];
    const newer = { id: "B", text: "same words", picks: [] };
    // Before A's event the user may already have taken B back or typed
    // after a failed take-back of A. The local draft is theirs either way.
    client.setQueryData(key, caseName === "already editing" ? null : { ...newer, id: "A" });
    const tick = useTrayStaging.getState().delivered.s2;
    localStorage.setItem("bothq:draft:s2", newer.text);
    localStorage.setItem("bothq:draft:s2:files", "attached");
    useTrayStaging.getState().stage("s2", "pick", "Yes");
    useTrayStaging.getState().stage("s2", "answered", "No");
    let release!: () => void;
    const pending = new Promise<void>((done) => { release = done; });
    let reads = 0;
    mockInvoke.mockImplementation(async (cmd) => {
      if (cmd !== "get_staged_response") return [];
      reads++;
      if (caseName === "failed") throw new Error("read failed");
      return caseName === "newer" ? newer : null;
    });
    const change = inTurn("s2", async () => {
      await pending;
      if (caseName === "taken back") localStorage.setItem("bothq:draft:s2", "now mine");
    });
    emit("session:stage_delivered", { session_id: "s2", id: "A", choice_ids: ["answered"] });
    await Promise.resolve();
    expect(reads).toBe(0);
    release();
    await change;
    await inTurn("s2", async () => {});
    expect(reads).toBe(caseName === "failed" ? 3 : 1);
    if (caseName === "newer") expect(client.getQueryData(key)).toEqual(newer);
    expect(localStorage.getItem("bothq:draft:s2")).toBe(caseName === "taken back" ? "now mine" : newer.text);
    expect(localStorage.getItem("bothq:draft:s2:files")).toBe("attached");
    expect(useTrayStaging.getState().staged.s2).toEqual(
      caseName === "failed" ? { pick: "Yes", answered: "No" } : { pick: "Yes" },
    );
    expect(useTrayStaging.getState().delivered.s2).toBe(tick);
    localStorage.removeItem("bothq:draft:s2");
    localStorage.removeItem("bothq:draft:s2:files");
    useTrayStaging.getState().clear("s2");
  });

  it.each(["restaged", "draft", "taken back"])(
    "clears only words delivered after cached answers (%s)", async (scenario) => {
      const sessionId = "beside-" + scenario;
      let client!: import("@tanstack/react-query").QueryClient;
      const draft = "bothq:draft:" + sessionId;
      const picks = [{ choice_id: "q", picked: "Yes" }];
      const answers = { id: "answers", text: "", picks };
      let slot: typeof answers | null = scenario === "draft" ? answers : { id: "first", text: "later", picks };
      if (scenario === "draft") localStorage.setItem(draft, "later");
      const deliver = () => {
        slot = null;
        emit("session:stage_delivered", { session_id: sessionId, choice_ids: ["q"] });
      };
      mockInvoke.mockImplementation(async (cmd, args) => {
        if (cmd === "get_staged_response") return slot;
        if (cmd === "stage_user_response") {
          const { text, read } = args as { text: string; read: { held: unknown } };
          expect(read.held).toEqual(slot);
          if (text) deliver(); // Before Stage returns or the slot is read again.
          else slot = answers;
        }
        return [];
      });
      function Box() {
        client = useQueryClient();
        const { inputProps } = useSessionComposer(sessionId, []);
        return <ChatInput {...inputProps} activity="busy" />;
      }
      const page = render(<Providers><Box /></Providers>);
      const box = page.getByRole("textbox");
      try {
        if (scenario !== "draft") {
          await waitFor(() => expect(box).toHaveValue("later"));
          fireEvent.click(page.getByRole("button", { name: "Staged" }));
          await waitFor(() => expect(localStorage.getItem(draft)).toBe("later"));
        }
        await waitFor(() => expect(page.getByRole("button", { name: "Stage" })).toBeEnabled());
        await waitFor(() => expect(client.getQueryData(["get_staged_response", { sessionId }])).toEqual(answers));
        expect(slot).toEqual(answers);
        await act(async () => {
          if (scenario === "restaged") fireEvent.click(page.getByRole("button", { name: "Stage" }));
          else deliver();
          await inTurn(sessionId, async () => {});
        });
        await waitFor(() => expect(slot).toBeNull());
        await waitFor(() => expect(box).not.toHaveAttribute("readonly"));
        expect(box).toHaveValue(scenario === "restaged" ? "" : "later");
        expect(localStorage.getItem(draft)).toBe(scenario === "restaged" ? null : "later");
      } finally {
        localStorage.removeItem(draft);
      }
    },
  );

  it.each(["sent", "before reply", "refused", "too late", "took back", "typed since"])(
    "distinguishes a locally staged box from an editable one with an empty cache (%s)", async (scenario) => {
      const { useTrayStaging } = await import("./stores/trayStaging");
      const sessionId = "fast";
      const key = ["get_staged_response", { sessionId }];
      const draft = "bothq:draft:fast";
      const files = draft + ":files";
      const sent = scenario === "sent" || scenario === "before reply";
      const fire = () => emit("session:stage_delivered", { session_id: sessionId, id: "A", choice_ids: sent ? ["q"] : [] });
      const held = { id: "A", text: "queued", picks: [] };
      let slot: typeof held | null = null;
      let client!: import("@tanstack/react-query").QueryClient;
      let input!: ReturnType<typeof useSessionComposer>["inputProps"];
      function Probe() {
        client = useQueryClient();
        input = useSessionComposer(sessionId, []).inputProps;
        return scenario === "typed since" ? <ChatInput {...input} activity="busy" /> : null;
      }
      mockInvoke.mockImplementation(async (cmd) => {
        if (cmd === "get_staged_response") return slot;
        if (cmd === "stage_user_response") {
          if (scenario === "refused") throw new Error("refused");
          if (scenario === "too late" || scenario === "took back") slot = held;
          if (scenario === "before reply") {
            fire();
            // ChatInput drops the draft key as staging completes.
            localStorage.removeItem(draft);
          }
        }
        if (cmd === "unstage_user_response") {
          slot = null;
          if (scenario === "too late") throw new Error("gone");
        }
        return [];
      });
      const page = render(<Providers><Probe /></Providers>);
      await waitFor(() => expect(client.getQueryData(key)).toBeNull());
      const state = useTrayStaging.getState;
      const tick = () => state().delivered[sessionId] ?? 0;
      const before = tick();
      localStorage.setItem(draft, held.text);
      localStorage.setItem(files, "attached");
      act(() => state().stage(sessionId, "q", "Yes"));
      try {
        await act(async () => {
          const press = input.onStage(held.text);
          if (scenario === "refused") await expect(press).rejects.toThrow("refused");
          else await press;
        });
        if (scenario === "too late" || scenario === "took back") {
          await waitFor(() => expect(input.staged).toBe(true));
          await act(async () => {
            const undo = input.onUnstage();
            if (scenario === "too late") await expect(undo).rejects.toThrow("nothing is staged");
            else await undo;
          });
          localStorage.setItem(draft, "typing again");
        }
        expect(client.getQueryData(key)).toBeNull();
        if (scenario === "typed since") {
          fireEvent.change(page.getByRole("textbox"), { target: { value: "typing again" } });
        }
        await act(async () => {
          if (scenario !== "before reply") fire();
          await inTurn(sessionId, async () => {});
        });
        expect(localStorage.getItem(draft)).toBe(sent ? null : scenario === "refused" ? held.text : "typing again");
        expect(localStorage.getItem(files)).toBe(sent ? null : "attached");
        expect(state().staged[sessionId]).toEqual(sent ? undefined : { q: "Yes" });
        expect(tick()).toBe(before + Number(sent));
        expect(state().stagedBox[sessionId]).toBeFalsy();
      } finally {
        localStorage.removeItem(draft);
        localStorage.removeItem(files);
        act(() => state().clear(sessionId));
      }
    },
  );

  it("unlocks a successor whose only card the first delivery answered", async () => {
    const { useTrayStaging } = await import("./stores/trayStaging");
    const sessionId = "successor";
    const second = { id: "second", text: "", picks: [{ choice_id: "A", picked: "No" }] };
    let slot: typeof second | null = second;
    mockInvoke.mockImplementation(async (cmd) => cmd === "get_staged_response" ? slot : []);
    useTrayStaging.getState().stage(sessionId, "A", "No");
    function Box() {
      const { inputProps } = useSessionComposer(sessionId, []);
      return <ChatInput {...inputProps} activity="busy" busy={{ hands: true }} />;
    }
    const page = render(<Providers><Box /></Providers>);
    await page.findByRole("button", { name: "Staged" });
    slot = null;
    await act(async () => {
      emit("session:stage_delivered", { session_id: sessionId, id: "first", choice_ids: ["A"] });
      await inTurn(sessionId, async () => {});
    });
    await waitFor(() => expect(page.getByRole("textbox")).not.toHaveAttribute("readonly"));
    expect(page.getByRole("button", { name: "Stage" })).toBeDisabled();
    expect(useTrayStaging.getState().staged[sessionId]).toBeUndefined();
    expect(mockInvoke).not.toHaveBeenCalledWith("stage_user_response", expect.anything());
  });

  it("clears a delivered session's persisted draft even when no view for it is mounted", async () => {
    localStorage.setItem("bothq:draft:s2", "queued while they work");
    localStorage.setItem("bothq:draft:s1", "still being typed");
    renderProviders();
    await waitFor(() => expect(handlers.has("session:stage_delivered")).toBe(true));
    emit("session:stage_delivered", { session_id: "s2" });
    await waitFor(() => expect(localStorage.getItem("bothq:draft:s2")).toBeNull());
    // Keyed on the payload: another session's draft is untouched.
    expect(localStorage.getItem("bothq:draft:s1")).toBe("still being typed");
    localStorage.removeItem("bothq:draft:s1");
  });

  // Round 13, issues.md "still happening": the draft key was only ONE of four
  // stale artifacts a delivery-to-an-unmounted-view leaves. The cached
  // `get_staged_response` re-marked the box staged on return (rehydrating the
  // DELIVERED text), and the surviving trayStaging picks beside answered rows
  // made SessionView's re-stage effect RESEND the message. This handler is the
  // only one that always hears the delivery, so it clears all of it.
  it.each([true, false])("drops only picks delivered with the stage, no view mounted (answers: %s)", async (answers) => {
    const { useTrayStaging } = await import("./stores/trayStaging");
    useTrayStaging.setState({
      staged: { s2: {}, s1: { "choice-b": "No" } },
    });
    let client: import("@tanstack/react-query").QueryClient | null = null;
    function Probe() {
      client = useQueryClient();
      return null;
    }
    render(
      <Providers>
        <Probe />
      </Providers>,
    );
    await waitFor(() => expect(handlers.has("session:stage_delivered")).toBe(true));
    client!.setQueryData(["get_staged_response", { sessionId: "s2" }], {
      text: "already sent",
      picks: answers ? [{ choice_id: "choice-a", picked: "Yes" }] : [],
    });

    const store = useTrayStaging.getState();
    const tick = store.delivered.s2 ?? 0;
    store.stage("s2", "during", "Yes");
    if (answers) store.stage("s2", "choice-a", "No");
    emit("session:stage_delivered", { session_id: "s2", id: "A", choice_ids: answers ? ["choice-a"] : [] });
    store.stage("s2", "after", "No");

    await inTurn("s2", async () => {});
    // The stale response is nulled — nothing left to re-mark the box staged…
    expect(
      client!.getQueryData(["get_staged_response", { sessionId: "s2" }]),
    ).toBeNull();
    // Even a changed pick for an answered card goes. Other cards still wait.
    expect(useTrayStaging.getState().staged.s2).toEqual({ during: "Yes", after: "No" });
    expect(useTrayStaging.getState().delivered.s2).toBe(tick + 1);
    // Another session's staging is untouched.
    expect(useTrayStaging.getState().staged["s1"]).toEqual({ "choice-b": "No" });
    useTrayStaging.setState({ staged: {} });
  });

  // #199 (EYES on C7): the window hears the session become paused before the
  // Pause's row is written, so the bar's first read finds none. The backend's
  // `session:pause_stored` re-reads it; without it the bar stays unattributed.
  it("re-reads a stored Pause that was written after the paused event", async () => {
    const { useStoredPause } = await import("./hooks/useStoredPause");
    const row = {
      session_id: "s1",
      paused_at: "2026-12-20T00:00:00Z",
      paused_by: "user",
      turn_participant_id: null,
      state: "at_rest",
      carried: false,
    };
    let stored = false;
    mockInvoke.mockImplementation(async (cmd: string) => {
      if (cmd === "get_session_pause") return stored ? row : null;
      if (cmd === "get_session_runtime") return [];
      return null;
    });
    function Bar() {
      const activity = useActivityStore((s) => s.bySession.s1);
      const pause = useStoredPause("s1", activity);
      return <span data-testid="by">{pause ? pause.paused_by : "unattributed"}</span>;
    }
    const view = render(
      <Providers>
        <Bar />
      </Providers>,
    );
    await waitFor(() => expect(handlers.has("session:pause_stored")).toBe(true));
    emit("session:activity", { session_id: "s1", state: "paused", slot0_busy: false, slot1_busy: false });
    await waitFor(() =>
      expect(mockInvoke).toHaveBeenCalledWith("get_session_pause", { sessionId: "s1" }),
    );
    expect(view.getByTestId("by").textContent).toBe("unattributed");

    stored = true;
    // Another session's row: nothing re-read here.
    emit("session:pause_stored", { session_id: "s2" });
    await new Promise((r) => setTimeout(r, 20));
    expect(view.getByTestId("by").textContent).toBe("unattributed");
    emit("session:pause_stored", { session_id: "s1" });
    await waitFor(() => expect(view.getByTestId("by").textContent).toBe("user"));
    useActivityStore.getState().clearSession("s1");
  });

  it("subscribes the plugin registry events once, for the tab row and the manager alike (round 8)", async () => {
    // Shell and PluginManager each carried their own copies of these three
    // listeners; the global map is the one place, invalidating the one query
    // key both read.
    const { RESYNC_KEYS } = await import("./Providers");
    renderProviders();
    for (const ev of ["plugin:state-changed", "plugin:uninstalled", "plugin:crashed"]) {
      await waitFor(() => expect(handlers.has(ev)).toBe(true));
    }
    expect(RESYNC_KEYS).toContain("list_installed_plugins");
  });

  it("purges a closed session's chat store and draft for ANY session (round 8)", async () => {
    const { useChatStore } = await import("./stores/chat");
    const msg = (id: number, session_id: string) =>
      ({ id, session_id, author: "hands", kind: "text", content: "x", created_at: "2026-08-17T00:00:00Z" }) as never;
    useChatStore.getState().setMessages("s-closed", [msg(1, "s-closed")]);
    useChatStore.getState().setMessages("s-open", [msg(2, "s-open")]);
    localStorage.setItem("bothq:draft:s-closed", "never sent");
    localStorage.setItem("bothq:draft:s-open", "still typing");
    renderProviders();
    await waitFor(() => expect(handlers.has("session:closed")).toBe(true));
    emit("session:closed", { session_id: "s-closed" });
    // Only the mounted SessionView used to do this — a session closed while
    // the user was elsewhere kept its messages resident and its draft key forever.
    expect(useChatStore.getState().messages["s-closed"]).toBeUndefined();
    expect(localStorage.getItem("bothq:draft:s-closed")).toBeNull();
    // Keyed on the payload: the other session is untouched.
    expect(useChatStore.getState().messages["s-open"]).toHaveLength(1);
    expect(localStorage.getItem("bothq:draft:s-open")).toBe("still typing");
    localStorage.removeItem("bothq:draft:s-open");
    useChatStore.getState().clear("s-open");
  });

  it("lands a live session:activity busy pair under SLOT keys, not agent names", async () => {
    renderProviders();
    await waitFor(() => expect(handlers.has("session:activity")).toBe(true));

    emit("session:activity", {
      session_id: "s1",
      state: "busy",
      slot0_busy: true,
      slot1_busy: false,
      busy_turns: [{ slot: 0, started_at: "2026-12-24T10:00:00.000Z" }],
    });

    const { bySession, busyBySession, startedBySession } = useActivityStore.getState();
    expect(bySession.s1).toBe("busy");
    expect(startedBySession.s1).toEqual({ [slotKey(0)]: Date.UTC(2026, 11, 24, 10) });
    // The keys the session view resolves a participant through
    // (`participantRuntime`). A literal `brian` / `rain` key here is what made
    // the turn-status line print an agent name no rc3 roster has.
    expect(busyBySession.s1).toEqual({
      [slotKey(0)]: true,
      [slotKey(1)]: false,
    });
  });

  it("keeps the second slot's flag distinct from the first", async () => {
    // A pair keyed by one slot, or by a constant, still passes an equality check
    // that only ever sees `true, false`.
    renderProviders();
    await waitFor(() => expect(handlers.has("session:activity")).toBe(true));

    emit("session:activity", {
      session_id: "s1",
      state: "busy",
      slot0_busy: false,
      slot1_busy: true,
    });

    expect(useActivityStore.getState().busyBySession.s1).toEqual({
      [slotKey(0)]: false,
      [slotKey(1)]: true,
    });
  });

  it("seeds the stores from get_session_runtime on mount, under the same slot keys", async () => {
    // Bug C's backfill. The live event and the mount snapshot have to key one
    // session the same way, or a restart leaves every health dot blank until the
    // next transition.
    mockInvoke.mockResolvedValue([runtimeRow()]);
    renderProviders();

    await waitFor(() =>
      expect(useHealthStore.getState().bySession.s1).toEqual({
        [slotKey(0)]: "stalled",
        [slotKey(1)]: "dead",
      }),
    );
    expect(useActivityStore.getState().busyBySession.s1).toEqual({
      [slotKey(0)]: true,
      [slotKey(1)]: false,
    });
    expect(mockInvoke).toHaveBeenCalledWith("get_session_runtime");
  });

  it("seeds a Pause's detail from get_session_runtime, as the live event does (#216 A4)", async () => {
    // EYES 9fb38dcc: the backfill used to drop it, so a mount or a refetch
    // read an unconfirmed exit as "agents halted".
    mockInvoke.mockResolvedValue([
      runtimeRow({
        activity: "paused",
        slot0_busy: false,
        pause_detail: "exit_unconfirmed",
      }),
    ]);
    renderProviders();
    await waitFor(() =>
      expect(useActivityStore.getState().pauseDetailBySession.s1).toBe(
        "exit_unconfirmed",
      ),
    );
    expect(useActivityStore.getState().bySession.s1).toBe("paused");
  });

  it("keys live agent_health by the slug the backend emits", async () => {
    // The OTHER key space: `session:agent_health` carries a participant slug, so
    // it must land untouched — `participantRuntime` reads both spaces and the
    // slug wins.
    renderProviders();
    await waitFor(() => expect(handlers.has("session:agent_health")).toBe(true));

    emit("session:agent_health", {
      session_id: "s1",
      agent: "eyes-2",
      health: "retrying",
    });

    expect(useHealthStore.getState().bySession.s1).toEqual({
      "eyes-2": "retrying",
    });
  });
});

// ===========================================================================
// The OS-notification wire, at its call site (EYES b96ab2cd)
//
// Deleting `useOsNotifications()` from Providers left 528 tests green — the
// definition, the import and the call were the only three hits in the tree.
// These tests render <Providers> and fire the real EVENTS, so they fail if
// the import, the call, the subscription, the queue, the flush or the send is
// cut. planFlush's policy has its own suite; this is only the wire.
// ===========================================================================

import { sendNotification } from "@tauri-apps/plugin-notification";

const mockSend = vi.mocked(sendNotification);

describe("Providers — the OS-notification wire", () => {
  beforeEach(() => {
    handlers.clear();
    mockInvoke.mockReset();
    mockListen.mockReset();
    mockListen.mockImplementation(
      async (event: string, handler: EventCallback<unknown>) => {
        handlers.set(event, (payload) =>
          handler({ event, id: 0, payload } as Event<unknown>),
        );
        return () => {};
      },
    );
    mockInvoke.mockResolvedValue([]);
    mockSend.mockClear();
    localStorage.removeItem("bot-hq:os-notifications");
    vi.useFakeTimers();
  });

  afterEach(() => {
    vi.useRealTimers();
    vi.restoreAllMocks();
  });

  it("a pending_choice event while unfocused reaches sendNotification", async () => {
    vi.spyOn(document, "hasFocus").mockReturnValue(false);
    renderProviders();
    emit("session:pending_choice", {
      choice_id: "c1",
      session_id: "s1",
      agent: "hands",
      question: "merge or park?",
      options: ["merge", "park"],
    });
    await vi.advanceTimersByTimeAsync(2_000);
    expect(mockSend).toHaveBeenCalledTimes(1);
    expect(mockSend.mock.calls[0][0]).toMatchObject({
      body: "merge or park?",
    });
  });

  it("an awaiting_user event while unfocused reaches sendNotification", async () => {
    vi.spyOn(document, "hasFocus").mockReturnValue(false);
    renderProviders();
    emit("session:awaiting_user", {
      session_id: "s1",
      agent: "hands",
      reason: "waiting on the deploy window",
    });
    await vi.advanceTimersByTimeAsync(2_000);
    expect(mockSend).toHaveBeenCalledTimes(1);
    expect(mockSend.mock.calls[0][0]).toMatchObject({
      title: expect.stringContaining("waiting"),
    });
  });

  it("the Off toggle really silences escalation", async () => {
    const { setOsNotificationsEnabled } = await import("./lib/osNotifications");
    setOsNotificationsEnabled(false);
    vi.spyOn(document, "hasFocus").mockReturnValue(false);
    renderProviders();
    emit("session:pending_choice", {
      choice_id: "c1",
      session_id: "s1",
      agent: "hands",
      question: "should not toast",
      options: ["ok"],
    });
    await vi.advanceTimersByTimeAsync(2_000);
    expect(mockSend).not.toHaveBeenCalled();
  });

  it("returning to the app during the burst window drops the queue", async () => {
    const focus = vi.spyOn(document, "hasFocus").mockReturnValue(false);
    renderProviders();
    emit("session:pending_choice", {
      choice_id: "c1",
      session_id: "s1",
      agent: "hands",
      question: "still there?",
      options: ["yes"],
    });
    focus.mockReturnValue(true); // user came back before the flush
    await vi.advanceTimersByTimeAsync(2_000);
    expect(mockSend).not.toHaveBeenCalled();
  });

  // Feedback #52 (the user's desktop tier): an URGENT gate notifies at once
  // even while focused, repeats every ten minutes until answered, and stops
  // at six repeats.
  it("an urgent gate notifies at once while focused and repeats until answered", async () => {
    vi.spyOn(document, "hasFocus").mockReturnValue(true);
    renderProviders();
    emit("session:gate_urgent", {
      session_id: "s1",
      choice_id: "g1",
      agent: "hands",
      reason: "the nightly job is burning the shared budget",
      command: "gcloud run jobs executions cancel nightly",
    });
    await vi.advanceTimersByTimeAsync(10);
    expect(mockSend).toHaveBeenCalledTimes(1);
    expect(mockSend.mock.calls[0][0]).toMatchObject({
      title: "bot-hq — URGENT approval",
      body: "the nightly job is burning the shared budget — gcloud run jobs executions cancel nightly",
    });
    await vi.advanceTimersByTimeAsync(10 * 60_000);
    expect(mockSend).toHaveBeenCalledTimes(2);
    expect(mockSend.mock.calls[1][0]).toMatchObject({
      title: "bot-hq — URGENT approval (still waiting, 1/6)",
    });
    // Answered: the repeats stop.
    emit("session:choice_resolved", { choice_id: "g1", picked: "Approve" });
    await vi.advanceTimersByTimeAsync(60 * 60_000);
    expect(mockSend).toHaveBeenCalledTimes(2);
  });

  // Feedback #127: a forced approval marked urgent notifies while it is still
  // queued for the reviewer's read; a veto withdraws it (choice_resolved with
  // "(withdrawn)") and the repeats stop, and its promotion re-fires as the
  // user's approval.
  it("an urgent gate under review stops repeating when the reviewer withdraws it", async () => {
    vi.spyOn(document, "hasFocus").mockReturnValue(true);
    renderProviders();
    emit("session:gate_urgent", {
      session_id: "s1",
      choice_id: "g3",
      agent: "hands",
      reason: "incident read",
      command: "python3 read_incident.py",
      under_review: true,
    });
    await vi.advanceTimersByTimeAsync(10);
    expect(mockSend).toHaveBeenCalledTimes(1);
    expect(mockSend.mock.calls[0][0]).toMatchObject({
      title: "bot-hq — URGENT, under review",
      body: "reviewer reads it first — incident read — python3 read_incident.py",
    });
    emit("session:choice_resolved", { choice_id: "g3", picked: "(withdrawn)" });
    await vi.advanceTimersByTimeAsync(60 * 60_000);
    expect(mockSend).toHaveBeenCalledTimes(1);
    // The same gate promoted after the read: the approval toast, fresh repeats.
    emit("session:gate_urgent", {
      session_id: "s1",
      choice_id: "g3",
      agent: "hands",
      reason: "incident read",
      command: "python3 read_incident.py",
      under_review: false,
    });
    await vi.advanceTimersByTimeAsync(10);
    expect(mockSend).toHaveBeenCalledTimes(2);
    expect(mockSend.mock.calls[1][0]).toMatchObject({ title: "bot-hq — URGENT approval" });
    emit("session:choice_resolved", { choice_id: "g3", picked: "Approve" });
    await vi.advanceTimersByTimeAsync(60 * 60_000);
    expect(mockSend).toHaveBeenCalledTimes(2);
  });

  it("an unanswered urgent gate stops repeating after six repeats", async () => {
    vi.spyOn(document, "hasFocus").mockReturnValue(true);
    renderProviders();
    emit("session:gate_urgent", {
      session_id: "s1",
      choice_id: "g2",
      agent: "hands",
      reason: "rollback",
      command: "gcloud run deploy --image previous",
    });
    await vi.advanceTimersByTimeAsync(10);
    await vi.advanceTimersByTimeAsync(3 * 60 * 60_000);
    expect(mockSend).toHaveBeenCalledTimes(7);
    expect(mockSend.mock.calls[6][0]).toMatchObject({
      title: "bot-hq — URGENT approval (still waiting, 6/6)",
    });
  });

  it("a relaunch with an urgent gate still parked notifies again", async () => {
    vi.spyOn(document, "hasFocus").mockReturnValue(true);
    mockInvoke.mockImplementation(async (cmd: string) => {
      if (cmd === "list_pending_tray") {
        return [
          {
            id: 1,
            session_id: "s1",
            choice_id: "g3",
            agent: "hands",
            kind: "approval",
            prompt: "run?",
            options: ["Approve", "Reject"],
            status: "pending",
            picked_option: null,
            command_text: "gcloud run jobs executions cancel nightly",
            asked_at: "2026-10-13T00:00:00.000Z",
            answered_at: null,
            urgent_reason: "budget overrun",
            stale: false,
          },
        ];
      }
      return [];
    });
    renderProviders();
    await vi.advanceTimersByTimeAsync(10);
    expect(mockSend).toHaveBeenCalledTimes(1);
    expect(mockSend.mock.calls[0][0]).toMatchObject({
      body: "budget overrun — gcloud run jobs executions cancel nightly",
    });
  });

  it("the Off toggle silences an urgent gate too", async () => {
    const { setOsNotificationsEnabled } = await import("./lib/osNotifications");
    setOsNotificationsEnabled(false);
    renderProviders();
    emit("session:gate_urgent", {
      session_id: "s1",
      choice_id: "g4",
      agent: "hands",
      reason: "r",
      command: "c",
    });
    await vi.advanceTimersByTimeAsync(10);
    expect(mockSend).not.toHaveBeenCalled();
  });
});

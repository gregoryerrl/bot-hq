import { cardDraft, useRelayDrafts } from "../stores/relayDrafts";
import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { createMemoryRouter, RouterProvider } from "react-router-dom";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { invoke } from "@tauri-apps/api/core";
import { listen, type Event, type EventCallback } from "@tauri-apps/api/event";
import { Providers } from "../Providers";
import type { WatchView } from "../lib/bindings";
import { formatShort } from "../lib/time";
import { useContextStore } from "../stores/context";
import { useActivityStore } from "../stores/activity";
import { CriticalStrip } from "./CriticalStrip";
import { watchSentence } from "./RadioWatches";
import RelayApp from "./RelayApp";
import { forgetChatPlaces } from "./chatPlaces";
import { useRadio } from "./Radio";
import { haltsSeen } from "./useStations";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn() }));
vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn() }));
vi.mock("@tauri-apps/plugin-notification", () => ({
  isPermissionGranted: vi.fn(async () => true),
  requestPermission: vi.fn(async () => "granted"),
  sendNotification: vi.fn(),
}));

const mockInvoke = vi.mocked(invoke);
const mockListen = vi.mocked(listen);
const handlers = new Map<string, ((payload: unknown) => void)[]>();
const fire = (event: string, payload: unknown) => handlers.get(event)?.forEach((h) => h(payload));

const session = (id: string, title: string, last: string) => ({
  id,
  title,
  archived: false,
  closed_at: null,
  created_at: "2026-12-21T10:00:00Z",
  last_message: last,
  last_author: "driver",
  last_message_at: new Date(Date.now() - 20 * 60_000).toISOString(),
});
const tray = (session_id: string, kind: string, prompt: string) => ({
  id: 1,
  session_id,
  choice_id: `c-${session_id}`,
  agent: "hands",
  kind,
  prompt,
  options: kind === "approval" ? ["Approve", "Reject"] : ["Yes", "No"],
  status: "pending",
  asked_at: "2026-12-21T10:00:00Z",
  review_state: "not_applicable",
});
const msg = (id: number, author: string, kind: string, content: string) => ({
  id,
  session_id: "s-drv",
  author,
  kind,
  content,
  created_at: "2026-12-21T10:00:00Z",
});

/** A session whose turn runs since so many minutes. */
const turnOf = (session_id: string, minutes: number) => ({
  session_id,
  activity: "busy",
  slot0_busy: true,
  slot1_busy: false,
  busy_slots: [0],
  busy_turns: [{ slot: 0, started_at: new Date(Date.now() - minutes * 60_000).toISOString() }],
  slot0_health: null,
  slot1_health: null,
  attention: null,
});

const LIMIT =
  'Provider limit: "You\'ve hit your 5-hour limit" — the limit names a reset; bot-hq resumes the Driver by itself.\nA message from you releases it sooner.';

let controllers: unknown[];
let drivers: unknown[];
let halts: unknown[];
let runtime: unknown[];
let runtimeFails = false;
let words: unknown[];
/** The Driver's own lines, as the backend picks them, and whether older ones were left out. */
let messages: unknown[];
let older: boolean;
/** Those older ones, which only the longest read gives. */
let earlier: unknown[];
let earlierFail: boolean;
let controllersFail = false;
let noProject = false;
let cardless = false;
/** Sessions made while the test runs, and the read of `s-new`'s project. */
let created: unknown[] = [];
let projectOfNew: Promise<unknown>;
let pending: unknown[];
/** What is staged, as the backend holds it. */
let slot: unknown;
let tasks: unknown[] = [];
let docs: ReturnType<typeof doc>[] = [];
let takenDocs: unknown[] = [];
/** The documents of every session that is no Driver's, and its last words. */
let workerDocs: ReturnType<typeof doc>[] = [];
let lastWords: unknown;
/** What the read of a FOR YOU document waits for. */
let docRead: Promise<void> | null;
/** A halt as the Driver's own call of it is stored. */
const haltCall = (id: number, reason: string, { at }: { at: string }) => ({
  ...msg(id, "driver", "tool_use", JSON.stringify({ input: { reason }, name: "mcp__bot-hq-signaling__mark_awaiting_user", tool_use_id: `t${id}` })),
  created_at: at,
});

/** The FOR YOU documents, as the backend holds them. */
const forYouDoc = (id: number, session_id: string, slug: string) => ({
  id,
  session_id,
  title: "a session",
  slug,
  updated_at: "2026-12-21T12:00:00Z",
  done: false,
  first_line: `the first line of ${slug}`,
  body: `the whole of ${slug}`,
});
let forYou: ReturnType<typeof forYouDoc>[];
let forYouFail: boolean;
/** The Drivers bot-hq cannot give a turn. */
let stuck: unknown[];
let stuckFail: boolean;
let driversFail: boolean;
let dirty = 0;
let worktree: unknown = null;
/** What a close answers when the files changed since they were shown. */
let changed: unknown = null;
/** The approved gates that wait for their window. */
let scheduled: unknown[] = [];
let watches: unknown[] = [];
let watchesFail = false;
let readings: unknown[] = [];
const watch = (over: Record<string, unknown>) => ({
  request_id: "w",
  slug: "driver",
  targets: null,
  kinds: null,
  wake: true,
  cursor: 10,
  pending_since: null,
  pending_kind: null,
  woke_at: null,
  created_at: "2026-12-21T10:00:00Z",
  updated_at: "2026-12-21T10:00:00Z",
  condition: null,
  condition_base: null,
  every_secs: null,
  deadline: null,
  next_check_at: null,
  probe_errors: 0,
  blind_since: null,
  blind_error: null,
  ended: null,
  ended_at: null,
  ended_detail: null,
  ...over,
});

beforeEach(() => {
  useRelayDrafts.setState(useRelayDrafts.getInitialState());
  useRadio.setState(useRadio.getInitialState());
  localStorage.clear();
  handlers.clear();
  useContextStore.setState(useContextStore.getInitialState());
  useActivityStore.setState({ bySession: {}, busyBySession: {}, pauseDetailBySession: {}, startedBySession: {} });
  const last = { ...msg(1, "driver", "text", "watching the queue"), created_at: new Date(Date.now() - 20 * 60_000).toISOString() };
  controllers = [{ session_id: "s-drv", slugs: ["driver"], last: [last] }];
  drivers = [];
  halts = [];
  runtime = [];
  runtimeFails = false;
  words = [];
  messages = [];
  older = false;
  earlier = [];
  earlierFail = false;
  controllersFail = false;
  noProject = false;
  cardless = false;
  created = [];
  slot = null;
  tasks = [];
  pending = [tray("s-1", "approval", "Push the branch?"), tray("s-drv", "choice", "Which slice next?")];
  docs = [];
  takenDocs = [];
  workerDocs = [];
  lastWords = { own: [], driver: null };
  docRead = null;
  haltsSeen.clear();
  forgetChatPlaces();
  forYou = [];
  forYouFail = false;
  stuck = [];
  stuckFail = false;
  driversFail = false;
  dirty = 0;
  worktree = null;
  changed = null;
  scheduled = [];
  watches = [];
  watchesFail = false;
  readings = [];
  mockInvoke.mockReset();
  mockInvoke.mockImplementation(async (command: string, args?: unknown) => {
    const a = (args ?? {}) as Record<string, unknown>;
    switch (command) {
      case "list_sessions":
        return [
          // The session's last message is the user's own answer: no Driver's line.
          session("s-drv", "alpha driver", "Tray answer c-1 — Q: Which slice next?"),
          session("s-1", "fix the parser #7", "working"),
          session("s-b", "beta chore", "working"),
          ...created,
        ];
      case "list_controller_sessions":
        if (controllersFail) throw { kind: "DbError", message: "unreadable" };
        return controllers;
      case "list_session_drivers":
        if (driversFail) throw { kind: "DbError", message: "unreadable" };
        return drivers;
      case "get_session_project_info":
        if (a["sessionId"] === "s-new") return projectOfNew;
        if (noProject && a["sessionId"] === "s-drv") return { project: null, provenance: "none" };
        return { project: a["sessionId"] === "s-b" ? "beta" : "alpha", provenance: "explicit" };
      case "list_projects":
        return [{ name: "alpha" }, { name: "beta" }];
      case "list_pending_tray":
        return cardless ? [] : pending;
      case "resolve_choice":
        return { kind: "resolved" };
      case "get_staged_response":
        return slot;
      case "stage_user_response":
        slot = { text: a["text"], picks: a["picks"] };
        return null;
      case "unstage_user_response":
        slot = null;
        return null;
      case "list_session_halts":
        return halts;
      case "get_session_runtime":
        if (runtimeFails) throw { kind: "DbError", message: "unreadable" };
        return runtime;
      case "get_session_pause":
        return {
          session_id: "s-drv",
          paused_at: "2026-12-21T09:00:00Z",
          paused_by: "user",
          controller_session: null,
          controller_slug: null,
          state: "at_rest",
          state_at: "2026-12-21T09:00:00Z",
          turn_participant_id: null,
          carried: false,
        };
      case "get_session_user_words":
        return words;
      case "get_driver_lines":
        if (a["limit"] !== 1000) return { rows: messages, more: older };
        if (earlierFail) throw { kind: "DbError", message: "unreadable" };
        return { rows: [...earlier, ...messages], more: false };
      case "native_projects":
        return tasks.length > 0 ? [{ project: "alpha" }] : [];
      case "native_tasks":
        return { project: { project: "alpha" }, tasks };
      case "session_doc_list":
        return (a["sessionId"] === "s-drv" ? docs : workerDocs)
          .filter((d) => !/@\d+$/.test(d.slug))
          .map(({ body, ...d }) => ({ ...d, bytes: new TextEncoder().encode(body).length }));
      case "session_doc_read":
        return (a["sessionId"] === "s-drv" ? docs : workerDocs).find((d) => d.slug === a["slug"]) ?? null;
      case "read_session_last_words":
        return lastWords;
      case "list_session_participants":
        return a["sessionId"] === "s-drv"
          ? [
              { id: 1, slug: "driver", role_display_name: "DRIVER", model_display_name: "Model A", turn_position: 0, participation_mode: "active", enabled: true, color: null, label: null },
              { id: 2, slug: "eyes", role_display_name: "EYES", model_display_name: "Model B", turn_position: 1, participation_mode: "active", enabled: true, color: null, label: null },
            ]
          : a["sessionId"] === "s-b"
            ? [{ id: 3, slug: "hands", role_display_name: "HANDS", model_display_name: "Model C", turn_position: 0, participation_mode: "active", enabled: true, color: null, label: null }]
            : [];
      case "list_stuck_drivers":
        if (stuckFail) throw { kind: "DbError", message: "unreadable" };
        return stuck;
      case "list_settled_documents":
        return takenDocs;
      case "list_action_items":
        if (forYouFail) throw { kind: "DbError", message: "unreadable" };
        return { items: forYou.filter((d) => !d.done), next: null, open_count: 0, done_count: 0 };
      case "read_action_item": {
        await docRead;
        const d = forYou.find((x) => x.id === a["id"]);
        return d ? { updated_at: d.updated_at, body: d.body } : null;
      }
      case "set_action_item_done":
        // Done is of the revision that was read; the way back asks for none.
        if (a["done"] && forYou.find((d) => d.id === a["id"])?.updated_at !== a["read"]) {
          throw { kind: "Validation", message: "it was written again since you read it" };
        }
        forYou = forYou.map((d) => (d.id === a["id"] ? { ...d, done: a["done"] as boolean } : d));
        return null;
      case "get_app_setting":
        return a["key"] === "promptcodes" ? JSON.stringify([{ code: "where", prompt: "Where are we?\nShort." }]) : null;
      case "list_participant_context_readings":
        return readings;
      case "list_scheduled_gates":
        return scheduled;
      case "check_session_dirty":
        return { dirty_count: dirty, worktree };
      case "close_session":
        return changed;
      case "list_session_watches":
        if (watchesFail) throw { kind: "DbError", message: "unreadable" };
        return a["sessionId"] === "s-drv" ? watches : [];
    }
    if (command.startsWith("list_")) return [];
    return null;
  });
  mockListen.mockReset();
  mockListen.mockImplementation(async (event: string, cb: EventCallback<unknown>) => {
    const list = handlers.get(event) ?? [];
    list.push((payload) => cb({ event, id: 0, payload } as Event<unknown>));
    handlers.set(event, list);
    return () => {};
  });
});

function renderRelay(at = "/relay") {
  const router = createMemoryRouter(
    [{ path: "relay/*", element: <RelayApp classicPages={[{ path: "sessions/:id", element: <p>a hosted session</p> }]} /> }],
    { initialEntries: [at] },
  );
  render(
    <Providers>
      <RouterProvider router={router} />
    </Providers>,
  );
  return router;
}

/** A layout where jsdom has none: the panes begin the lower, the more is written
 *  above them (as if every character took a pixel), and `grow` is what grows by
 *  itself, as a font that arrives does. */
function laidOut() {
  let more = 0;
  const seen = new Set<() => void>();
  vi.stubGlobal(
    "ResizeObserver",
    class {
      constructor(private run: () => void) {}
      observe(el: Element) {
        if (el.matches(".rl-tuned")) seen.add(this.run);
      }
      unobserve() {}
      disconnect() {
        seen.delete(this.run);
      }
    },
  );
  const box = vi.spyOn(HTMLElement.prototype, "getBoundingClientRect").mockImplementation(function (this: HTMLElement) {
    if (!this.matches(".rl-rtabs")) return { top: 0, bottom: 0, height: 0 } as DOMRect;
    const above = [...this.closest(".rl-radio")!.children].filter((el) => !el.contains(this));
    const top = more + above.reduce((n, el) => n + (el.textContent?.length ?? 0), 0);
    return { top, bottom: top + 30, height: 30 } as DOMRect;
  });
  layout = () => {
    box.mockRestore();
    vi.unstubAllGlobals();
  };
  return {
    grow: (px: number) => {
      more += px;
      seen.forEach((run) => run());
    },
  };
}
let layout: (() => void) | null = null;
afterEach(() => {
  layout?.();
  layout = null;
});

const radio = () => within(screen.getByRole("complementary", { name: "Project Drivers" }));
const calls = (command: string) => mockInvoke.mock.calls.filter(([c]) => c === command);

describe("the Driver radio", () => {
  describe("expanded Desk chat", () => {
    const resize = (width: number) => {
      vi.stubGlobal("innerWidth", width);
      act(() => window.dispatchEvent(new Event("resize")));
    };
    beforeEach(() => resize(1280));
    afterEach(() => vi.unstubAllGlobals());
    const expand = async () => fireEvent.click(await screen.findByRole("button", { name: "Expand chat" }));
    const back = () => screen.getByRole("button", { name: "Back to Desk" });
    const field = () => screen.getByLabelText("Message this Driver");

    it("keeps one chat, one draft and the Desk position through layout changes and navigation", async () => {
      const router = renderRelay();
      await radio().findByLabelText("Message this Driver");
      const desk = document.querySelector<HTMLElement>(".rl-center > .rl-scroll")!;
      fireEvent.click(within(desk).getByRole("button", { name: "Your move" }));
      desk.scrollTop = 128;
      const original = field();
      fireEvent.change(original, { target: { value: "only here" } });
      original.focus();
      await expand();
      expect(back()).toBeInTheDocument();
      expect(field()).toBe(original);
      expect(field()).toHaveFocus();
      expect(screen.getAllByLabelText("Chat with this Driver")).toHaveLength(1);
      expect(radio().getByRole("tab", { name: "Standing", selected: true })).toBeInTheDocument();
      expect(desk).toHaveAttribute("aria-hidden", "true");
      resize(1000);
      expect(screen.queryByRole("button", { name: "Back to Desk" })).toBeNull();
      expect(field()).toBe(original);
      expect(field()).toHaveValue("only here");
      resize(1400);
      expect(back()).toBeInTheDocument();
      await act(() => router.navigate("/relay/queue"));
      expect(screen.queryByRole("button", { name: "Back to Desk" })).toBeNull();
      expect(field()).toHaveValue("only here");
      await act(() => router.navigate("/relay"));
      fireEvent.click(back());
      expect(desk).not.toHaveAttribute("aria-hidden");
      expect(desk.scrollTop).toBe(128);
      expect(within(desk).getByRole("button", { name: "Your move", pressed: true })).toBeInTheDocument();
      expect(calls("broadcast_message")).toHaveLength(0);
    });

    it("keeps card and document destinations, follows the station and cannot send to a missing Driver", async () => {
      controllers.push({ session_id: "s-b", slugs: ["driver"], last: [] });
      forYou = [forYouDoc(7, "s-b", "read-first")];
      const router = renderRelay("/relay?open=c-s-1");
      const reason = await radio().findByLabelText("Rejection reason");
      fireEvent.change(reason, { target: { value: "check first" } });
      await expand();
      expect(radio().getByLabelText("Rejection reason")).toBe(reason);
      expect(field()).toHaveAttribute("placeholder", "Message alpha's Driver…");
      fireEvent.change(field(), { target: { value: "for alpha" } });
      await act(() => router.navigate("/relay?doc=7"));
      await radio().findByText("the whole of read-first");
      expect(field()).toHaveAttribute("placeholder", "Message beta's Driver…");
      expect(field()).toHaveValue("");
      fireEvent.change(field(), { target: { value: "for beta" } });
      fireEvent.click(screen.getByRole("button", { name: "Send to Driver" }));
      await waitFor(() => expect(calls("broadcast_message").map(([, a]) => a)).toEqual([{ sessionId: "s-b", text: "for beta" }]));
      fireEvent.click(radio().getByRole("button", { name: /^alpha/, pressed: false }));
      expect(field()).toHaveValue("for alpha");
      fireEvent.keyDown(field(), { key: "Enter" });
      await waitFor(() => expect(calls("broadcast_message").map(([, a]) => a)).toEqual([
        { sessionId: "s-b", text: "for beta" },
        { sessionId: "s-drv", text: "for alpha" },
      ]));
      controllers = controllers.slice(1);
      act(() => fire("session:participant_changed", { session_id: "s-drv", agent: "driver" }));
      await waitFor(() => expect(screen.queryByLabelText("Message this Driver")).toBeNull());
      expect(document.querySelectorAll(".rl-outbox")).toHaveLength(0);
      expect(calls("broadcast_message")).toHaveLength(2);
      expect(calls("resolve_choice")).toHaveLength(0);
    });

    it("keeps exactly one message composer with a halted worker beside the Driver", async () => {
      cardless = true;
      drivers = [{ session_id: "s-1", driver: "s-drv" }];
      halts = [{ session_id: "s-1", declared_by: "hands", reason: "Pick a format.",
        declared_at: "2026-12-21T10:00:00Z", wake_at: null, at_rest: false, driver: null }];
      renderRelay();
      await expand();
      fireEvent.click(await radio().findByRole("button", { name: /^fix the parser #7/ }));
      await radio().findByRole("region", { name: "Its halt" });
      expect(document.querySelectorAll(".rl-outbox")).toHaveLength(1);
      expect(screen.queryByLabelText("Message fix the parser #7")).toBeNull();
      expect(field()).toHaveAttribute("placeholder", "Message alpha's Driver…");
      expect(radio().getByRole("link", { name: "Open the session" })).toHaveAttribute("href", "/relay/sessions/s-1");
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
      messages = [msg(8, "driver", "text", "A long reading.")];
      renderRelay();
      await radio().findByText("A long reading.");
      const pane = radio().getByLabelText("Chat with this Driver");
      const row = pane.querySelector<HTMLElement>(".rl-msg")!;
      Object.defineProperties(pane, { clientHeight: { value: 200 }, scrollHeight: { value: 2400 } });
      vi.spyOn(row, "getBoundingClientRect").mockImplementation(() => {
        const height = row.closest(".rl-expanded") ? 1200 : 2400;
        return { top: -pane.scrollTop, bottom: height - pane.scrollTop, height } as DOMRect;
      });
      pane.scrollTop = 800;
      fireEvent.scroll(pane);
      await expand();
      act(() => resized.forEach((run) => run()));
      expect(pane.scrollTop).toBe(400);
      fireEvent.click(back());
      act(() => resized.forEach((run) => run()));
      expect(pane.scrollTop).toBe(800);
    });

    it.each(["Cards", "Docs"])("restores a scrolled chat after narrow fallback beside %s", async (tab) => {
      messages = [msg(8, "driver", "text", "A long reading.")];
      forYou = [forYouDoc(7, "s-drv", "read-first")];
      const router = renderRelay();
      await expand();
      await act(() => router.navigate(tab === "Cards" ? "/relay?open=c-s-1" : "/relay?doc=7"));
      const evidence = tab === "Cards" ? await radio().findByLabelText("Rejection reason") : await radio().findByText("the whole of read-first");
      const pane = () => radio().getByLabelText("Chat with this Driver");
      const box = vi.spyOn(HTMLElement.prototype, "getBoundingClientRect").mockImplementation(function (this: HTMLElement) {
        const top = this.matches(".rl-msg") ? -pane().scrollTop : 0;
        return { top, height: 2400, bottom: top + 2400 } as DOMRect;
      });
      try {
        Object.defineProperties(pane(), { clientHeight: { value: 200 }, scrollHeight: { value: 2400 } });
        pane().scrollTop = 800;
        fireEvent.scroll(pane());
        resize(1040);
        expect(evidence).toBeInTheDocument();
        expect(screen.queryByLabelText("Message this Driver")).toBeNull();
        resize(1400);
        expect(evidence).toBeInTheDocument();
        expect(document.querySelectorAll(".rl-outbox")).toHaveLength(1);
        await waitFor(() => expect(pane().scrollTop).toBe(800));
        expect(calls("broadcast_message")).toHaveLength(0);
      } finally {
        box.mockRestore();
      }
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
      words = [1, 7].map((message_id) => ({ message_id, created_at: line(message_id).created_at, text: "User " + message_id }));
      messages = [2, 3, 4, 5].map(line);
      renderRelay();
      await radio().findByText("Entry 3");
      const pane = radio().getByLabelText("Chat with this Driver");
      const box = chatLayout(pane);
      try {
        pane.scrollTop = 240;
        fireEvent.scroll(pane);
        messages = [3, 4, 5, 6].map(line);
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
      messages = [1, 2, 4, 6].map((id) => ({ ...msg(id, "driver", "text", "Entry " + id), created_at: `2026-12-21T10:0${id}:00Z` }));
      halts = [halt("First stop", 3)];
      renderRelay();
      const pane = await radio().findByLabelText("Chat with this Driver");
      await within(pane).findByText("First stop");
      const box = chatLayout(pane);
      try {
        pane.scrollTop = 240;
        fireEvent.scroll(pane);
        halts = [halt("Next stop", 5)];
        act(() => fire("session:awaiting_user", { session_id: "s-drv" }));
        await within(pane).findByText("Next stop");
        expect(within(pane).getByText("First stop").closest(".rl-msg")?.getBoundingClientRect().top).toBe(-40);
      } finally {
        box.mockRestore();
      }
    });

    it.each([false, true])("holds the middle message when the first leaves the chat (expanded %s)", async (wide) => {
      const line = (id: number) => msg(id, "driver", "text", "Entry " + id);
      messages = [1, 2, 3, 4, 5, 6].map(line);
      renderRelay();
      await radio().findByText("Entry 3");
      if (wide) await expand();
      const pane = radio().getByLabelText("Chat with this Driver");
      const box = chatLayout(pane);
      try {
        pane.scrollTop = 240;
        fireEvent.scroll(pane);
        messages = [2, 3, 4, 5, 6, 7].map(line);
        act(() => fire("session:resync", {}));
        await radio().findByText("Entry 7");
        expect(pane.scrollTop).toBe(140);
        // A change of the first row alone also moves what is being read.
        messages = [3, 4, 5, 6, 7].map(line);
        act(() => fire("session:resync", {}));
        await waitFor(() => expect(radio().queryByText("Entry 2")).toBeNull());
        expect(pane.scrollTop).toBe(40);
        expect(radio().getByText("Entry 3").closest(".rl-msg")?.getBoundingClientRect().top).toBe(-40);
      } finally {
        box.mockRestore();
      }
    });

    it("remains escapable if a link asks for a missing station", async () => {
      const router = renderRelay();
      await expand();
      await act(() => router.navigate("/relay?radio=missing"));
      expect(await radio().findByRole("alert")).toHaveTextContent("missing");
      expect(screen.queryByLabelText("Message this Driver")).toBeNull();
      fireEvent.click(back());
      expect(screen.getByRole("button", { name: "Your move" })).toBeInTheDocument();
    });

    it("does not repeat a pending send on expand or collapse", async () => {
      renderRelay();
      const original = await radio().findByLabelText("Message this Driver");
      let finish = () => {};
      const sent = new Promise<void>((resolve) => (finish = resolve));
      const invokeBefore = mockInvoke.getMockImplementation()!;
      mockInvoke.mockImplementation((cmd, args) => cmd === "broadcast_message" ? sent : invokeBefore(cmd, args));
      fireEvent.change(original, { target: { value: "send once" } });
      fireEvent.submit(original.closest("form")!);
      await expand();
      fireEvent.submit(field().closest("form")!);
      fireEvent.click(back());
      fireEvent.submit(field().closest("form")!);
      expect(calls("broadcast_message")).toHaveLength(1);
      await act(async () => finish());
      await waitFor(() => expect(field()).toHaveValue(""));
    });
  });

  it("opens one card at another station in a click, and never substitutes its replacement", async () => {
    controllers.push({ session_id: "s-b", slugs: ["driver"], last: [] });
    const first = { ...tray("s-b", "choice", "Proceed?"), user_only_reason: "Choose here" };
    pending.push(first);
    const original = mockInvoke.getMockImplementation()!;
    mockInvoke.mockImplementation(async (cmd, args) =>
      cmd === "list_session_tray" && (args as { sessionId: string }).sessionId === "s-b"
        ? [{ ...first, status: "superseded" }] : original(cmd, args));
    renderRelay();
    const beta = within(await radio().findByRole("region", { name: "Driver of beta" }));
    const count = beta.getByRole("button", { name: "1 open card" });
    expect(beta.getByRole("button", { pressed: false })).not.toContainElement(count);
    fireEvent.click(count);
    const row = await radio().findByRole("button", { expanded: true, name: /Proceed/ });
    expect(row).toHaveTextContent("only you");
    expect(row).toHaveTextContent("beta chore");
    expect(row.querySelector("time")).toHaveAttribute("dateTime", first.asked_at);
    expect(row.querySelector(".rl-cardmeta")).toHaveTextContent(/only you.*ago.*beta chore/);
    const field = radio().getByLabelText("Your own answer");
    field.focus();
    fireEvent.change(field, { target: { value: "first only" } });
    pending = [{ ...first, choice_id: "different", prompt: "Try again?" }];
    act(() => fire("session:choice_resolved", { choice_id: first.choice_id }));
    expect(await radio().findByText(/Replaced by a newer card/)).toBeInTheDocument();
    expect(radio().getByText(/Find in record/)).toHaveTextContent(/closed/i);
    expect(radio().getByRole("button", { expanded: false, name: /Try again/ })).not.toHaveFocus();
    expect(radio().queryByLabelText("Your own answer")).toBeNull();
    expect(calls("send_user_response")).toHaveLength(0);
    expect(calls("resolve_choice")).toHaveLength(0);
  });

  it("opens the list without choosing among several cards", async () => {
    renderRelay();
    fireEvent.click(await radio().findByRole("button", { name: "2 open cards" }));
    expect(radio().getByRole("tab", { name: "Cards 2", selected: true })).toBeInTheDocument();
    expect(radio().queryByRole("region", { name: /from/ })).toBeNull();
    const row = radio().getByRole("button", { name: /Push the branch/, expanded: false });
    expect(row).toHaveTextContent("fix the parser #7");
    expect(row.querySelector("time")).toBeInTheDocument();
  });

  it("keeps the second station, open card and station list across remounts until another link tunes it", async () => {
    controllers.push({ session_id: "s-b", slugs: ["driver"], last: [] });
    pending.push(tray("s-b", "approval", "Stop the job?"));
    renderRelay();
    const beta = await radio().findByRole("region", { name: "Driver of beta" });
    fireEvent.click(within(beta).getByRole("button", { name: /^beta/ }));
    fireEvent.click(radio().getByRole("tab", { name: "Cards 1" }));
    fireEvent.click(await radio().findByRole("button", { name: /Stop the job\?/ }));
    await radio().findByLabelText("Rejection reason");
    cleanup();
    renderRelay();
    fireEvent.click(await radio().findByRole("button", { name: /^Show the .* stations$/ }));
    cleanup();
    const router = renderRelay();
    expect(await radio().findByLabelText("Rejection reason")).toBeInTheDocument();
    expect(radio().getByRole("button", { name: /^beta/, pressed: true })).toBeInTheDocument();
    await act(() => router.navigate("/relay?radio=s-drv&pane=log"));
    expect(radio().getByRole("tab", { name: "Log", selected: true })).toBeInTheDocument();
    expect(radio().getByRole("button", { name: /^alpha/, pressed: true })).toBeInTheDocument();
    expect(calls("resolve_choice")).toHaveLength(0);
    expect(calls("broadcast_message")).toHaveLength(0);
  });

  it("tunes a station per Driver session with its project's counts, and names a project with no Driver", async () => {
    renderRelay();
    const station = await radio().findByRole("region", { name: "Driver of alpha" });
    // s-1's approval and the Driver's own question, named before its latest line.
    // The cards' part is one of its own: they wait on the user, the rest may not.
    expect(within(station).getByRole("button", { name: "2 open cards" })).toHaveClass("rl-linecards");
    expect(within(station).getByRole("button", { pressed: true })).toHaveAttribute("title", expect.stringContaining("watching the queue"));
    expect(within(station).getByRole("button", { name: "Yours 2" })).toBeInTheDocument();
    expect(within(station).getByRole("button", { name: "Watching 0" })).toBeInTheDocument();
    expect(radio().getByTitle("No Driver session open for beta")).toBeInTheDocument();
    // Standing lists what the count stands for.
    fireEvent.click(within(station).getByRole("button", { name: "Yours 2" }));
    const mine = within(await radio().findByRole("region", { name: "Your move" }));
    expect(mine.getByRole("heading", { name: "Your move · 2" })).toBeInTheDocument();
    expect(mine.getAllByRole("button")).toHaveLength(2);
    expect(mine.getByRole("button", { name: /Which slice next\?/ })).toBeInTheDocument();
    expect(radio().getByRole("tab", { name: "Cards 2" })).toBeInTheDocument();
  });

  it("keeps of a station that is not tuned in its name, how it stands and what waits there; tuned in, it says the rest", async () => {
    drivers = [{ session_id: "s-b", driver: "s-new" }];
    created = [session("s-new", "gamma driver", "x")];
    controllers = [...controllers, { session_id: "s-new", slugs: ["driver"], last: [{ ...msg(5, "driver", "text", "Two builds are green."), session_id: "s-new" }] }];
    projectOfNew = Promise.resolve({ project: "gamma", provenance: "explicit" });
    const halt = { declared_by: "driver", reason: "Pick one.", declared_at: "2026-12-21T10:00:00Z", wake_at: null };
    halts = [{ ...halt, session_id: "s-new" }, { ...halt, session_id: "s-drv" }];
    runtime = [{ session_id: "s-drv", activity: "awaiting_user", slot0_busy: true, slot1_busy: false, busy_slots: ["driver"], slot0_health: null, slot1_health: null, attention: null }];
    renderRelay();
    const gamma = await radio().findByRole("region", { name: "Driver of gamma" });
    const tune = () => within(gamma).getByRole("button", { name: /^gamma/ });
    const words = () => [...gamma.querySelectorAll("button")].map((b) => b.textContent);
    expect(words()).toEqual(["gammahalted — your move", "Yours 1"]);
    expect(within(gamma).getByRole("button", { name: "Yours 1" })).toHaveClass("rl-due");
    expect(within(gamma).getByTitle("gamma driver — Halted — Pick one.")).toBe(tune());
    const alpha = within(radio().getByRole("region", { name: "Driver of alpha" }));
    expect(alpha.getByRole("button", { name: "Watching 0" })).toBeInTheDocument();
    // Its button stays the one that has the focus.
    const button = tune();
    fireEvent.click(button);
    expect(tune()).toBe(button);
    expect(button).toHaveTextContent(/^gamma\s*gamma driver\s*halted — your move\s*tuned in · last said/);
    expect(words().slice(1)).toEqual(["Yours 1", "Watching 1", "Parked 0"]);
    expect(alpha.queryByRole("button", { name: "Watching 0" })).toBeNull();
    // A turn that runs is said before the halt that is still on record.
    await waitFor(() => expect(alpha.getByRole("button", { name: /^alpha/ })).toHaveTextContent(/^alpha\s*working now$/));
    // That a card waits there is said apart from "Yours", which counts documents too.
    expect(alpha.getByText("2 open cards")).toHaveClass("rl-linecards");
    expect(within(gamma).queryByText(/open card/)).toBeNull();
  });

  it("tells two stations of one project apart by their titles", async () => {
    created = [session("s-new", "alpha at night", "x")];
    controllers = [...controllers, { session_id: "s-new", slugs: ["driver"], last: [] }];
    projectOfNew = Promise.resolve({ project: "alpha", provenance: "explicit" });
    renderRelay();
    expect(await radio().findByRole("button", { name: /^alpha driver\s*last said/ })).toHaveAttribute("aria-pressed", "false");
    expect(radio().getByRole("button", { name: /^alpha\s*alpha at night/ })).toHaveAttribute("aria-pressed", "true");
  });

  it.each(["working", "timed", "halted", "resting", "paused", "failing", "refused"])(
    "keeps the tuned header and tab position across every pane while %s",
    async (state) => {
      laidOut();
      const id = "s-drv";
      const reason = "Review the summary and check the weekly totals before opening the report. ".repeat(4).trim();
      const at = "2026-12-21T10:00:00Z";
      messages = [msg(8, "driver", "text", "The summary is ready for review.")];
      controllers = [{ session_id: id, slugs: ["driver"], last: messages }];
      forYou = [forYouDoc(7, id, "report")];
      const failure = state === "failing" || state === "refused";
      runtime = [state === "working" ? turnOf(id, 1) : {
        ...turnOf(id, 1), activity: state === "paused" ? "paused" : "idle", slot0_busy: false,
        busy_slots: [], busy_turns: [], failing: failure ? [{
          agent: "driver", since: at, on: state === "refused" ? "refused" : "other",
          line: "Could not finish.", account: "gateway example", row: null,
        }] : [],
      }];
      if (["timed", "halted", "resting"].includes(state)) {
        halts = [{ session_id: id, declared_by: state === "resting" ? "system" : "driver",
          reason: state === "resting" ? "Every participant passed a full lap." : reason,
          declared_at: at, wake_at: state === "timed" ? new Date(Date.now() + 3600000).toISOString() : null,
          at_rest: state === "resting" }];
      }
      renderRelay();
      const station = await radio().findByRole("region", { name: "Driver of alpha" });
      await radio().findByRole("tab", { name: "Docs 1" });
      const chat = within(radio().getByLabelText("Chat with this Driver"));
      await chat.findByText("The summary is ready for review.");
      if (state === "timed" || state === "halted") expect(chat.getByText(reason)).toBeInTheDocument();
      const critical = radio().getByRole("region", { name: "Critical" });
      const warning = state === "refused" ? /is refused by its provider/ : /its turns fail/;
      if (failure) await waitFor(() => expect(critical).toHaveTextContent(warning));
      const tabs = radio().getByRole("tablist", { name: "Driver panes" });
      const buttons = within(tabs).getAllByRole("tab");
      expect(buttons).toHaveLength(7);
      const top = tabs.getBoundingClientRect().top;
      const header = station.textContent;
      for (const tab of [...buttons.slice(1), buttons[0]]) {
        fireEvent.click(tab);
        expect(tab).toHaveAttribute("aria-selected", "true");
        expect(station.textContent).toBe(header);
        expect(tabs.getBoundingClientRect().top).toBe(top);
        if (failure) expect(critical).toHaveTextContent(warning);
        if (tab.textContent === "Standing" && (state === "timed" || state === "halted")) {
          expect(radio().getByText(reason)).toBeInTheDocument();
        }
      }
    },
  );

  it("shares the quiet heading and keeps the preview off the station in every pane", async () => {
    messages = [msg(7, "driver", "text", "Check the weekly totals.")];
    controllers = [{ session_id: "s-drv", slugs: ["driver"], last: messages }];
    renderRelay();
    const station = await radio().findByRole("region", { name: "Driver of alpha" });
    const chat = within(await radio().findByLabelText("Chat with this Driver"));
    await chat.findByText("Check the weekly totals.");
    await waitFor(() => expect(station).not.toHaveTextContent("Check the weekly totals."));
    expect(station).toHaveTextContent("2 open cards");
    expect(station).toHaveTextContent("last said");
    const quiet = radio().getByRole("button", { name: "Nothing critical" }).closest(".rl-radiohead");
    expect(quiet).toHaveClass("rl-quiet");
    expect(quiet).toHaveTextContent("Driver radio");
    fireEvent.click(radio().getByRole("tab", { name: "Standing" }));
    expect(station).not.toHaveTextContent("Check the weekly totals.");
    expect(within(station).getByTitle(/Check the weekly totals/)).toBeInTheDocument();
  });

  it("says in words what the rings mean, and how old its line is", async () => {
    runtime = [
      { session_id: "s-drv", activity: "busy", slot0_busy: true, slot1_busy: false, busy_slots: ["driver"], slot0_health: null, slot1_health: null, attention: null },
    ];
    renderRelay();
    const station = await radio().findByRole("region", { name: "Driver of alpha" });
    await waitFor(() => expect(within(station).getByRole("button", { pressed: true })).toHaveTextContent("working now · tuned in · last said 20m ago"));
  });

  it("says of an ended halt's words that they are from before the turn that runs", async () => {
    cardless = true;
    runtime = [
      { session_id: "s-drv", activity: "busy", slot0_busy: true, slot1_busy: false, busy_slots: [0], busy_turns: [{ slot: 0, started_at: "2026-12-21T10:40:00Z" }], slot0_health: null, slot1_health: null, attention: null },
    ];
    controllers = [{ session_id: "s-drv", slugs: ["driver"], last: [haltCall(11, "The install is asked for.", { at: "2026-12-21T10:00:00Z" })] }];
    renderRelay();
    const station = await radio().findByRole("region", { name: "Driver of alpha" });
    expect(await within(station).findByTitle(/before this turn: The install is asked for/)).toBeInTheDocument();
    expect(station).toHaveTextContent("working now");
  });

  it("says at the station and in Control that a Driver works while its box does, though its halt is on record", async () => {
    // One word for the session ranks the halt over the turn that still ends.
    runtime = [
      { session_id: "s-drv", activity: "awaiting_user", slot0_busy: true, slot1_busy: false, busy_slots: ["driver"], slot0_health: null, slot1_health: null, attention: null },
    ];
    renderRelay();
    const station = await radio().findByRole("region", { name: "Driver of alpha" });
    await waitFor(() => expect(station).toHaveTextContent("working now · tuned in"));
    expect(station).toHaveClass("rl-busy");
    expect(await radio().findByText(/^This Driver is working/)).toBeInTheDocument();
    fireEvent.click(radio().getByRole("tab", { name: "Control" }));
    expect(await radio().findByRole("heading", { name: /A turn is running\.$/ })).toBeInTheDocument();
  });

  it("reads its line again when the Driver halts, and not at its other tool calls", async () => {
    renderRelay();
    const station = await radio().findByRole("region", { name: "Driver of alpha" });
    const before = calls("list_controller_sessions").length;
    const halt = haltCall(11, "Install is in; watching.", { at: new Date().toISOString() });
    controllers = [{ session_id: "s-drv", slugs: ["driver"], last: [halt] }];
    act(() => fire("agent:messages:batch", [msg(10, "driver", "tool_use", '{"name":"Bash"}')]));
    expect(calls("list_controller_sessions")).toHaveLength(before);
    act(() => fire("agent:messages:batch", [halt]));
    expect(await within(station).findByTitle(/Install is in; watching/)).toBeInTheDocument();
    expect(within(station).getByRole("button", { name: "2 open cards" })).toBeInTheDocument();
    expect(station).toHaveTextContent("last said just now");
  });

  it("shows the card of a row in Standing also beside a Queue that lists the answered ones", async () => {
    const router = renderRelay("/relay/queue");
    fireEvent.click(await screen.findByRole("button", { name: "Answered" }));
    const station = await radio().findByRole("region", { name: "Driver of alpha" });
    fireEvent.click(within(station).getByRole("button", { name: "Yours 2" }));
    fireEvent.click(await radio().findByRole("button", { name: /Which slice next\?/ }));
    // Whole and answerable at its station; the page stays as the user left it.
    expect(within(await radio().findByRole("region", { name: /^Question from/ })).getByRole("button", { name: /Yes/ })).toBeInTheDocument();
    expect(router.state.location.pathname).toBe("/relay/queue");
    expect(screen.getByRole("button", { name: "Answered" })).toHaveAttribute("aria-pressed", "true");
  });

  it("stands another project's session under the Driver that instructed it, and says which project", async () => {
    drivers = [{ session_id: "s-b", driver: "s-drv" }];
    renderRelay();
    const station = await radio().findByRole("region", { name: "Driver of alpha" });
    expect(radio().queryByText(/^No Driver session open for/)).toBeNull();
    fireEvent.click(within(station).getByRole("button", { name: "Watching 1" }));
    const watching = within(await radio().findByRole("region", { name: "Watching" }));
    expect(watching.getByRole("button", { name: /^beta ?beta chore/ })).toBeInTheDocument();
  });

  it("counts a Driver's own card with no project too, and says so before that it rests", async () => {
    noProject = true;
    halts = [
      { session_id: "s-drv", declared_by: "system", reason: "a full lap", declared_at: "2026-12-21T10:00:00Z", wake_at: null, at_rest: true },
    ];
    renderRelay();
    // By its own name: "No project" beside "No Driver" read as two of a kind.
    const station = await radio().findByRole("region", { name: "alpha driver, a Driver without a project" });
    expect(within(station).getByRole("button", { pressed: true })).toHaveTextContent(/^alpha driver.*no project/);
    expect(within(station).getByRole("button", { name: "1 open card" })).toBeInTheDocument();
    expect(within(station).getByRole("button", { pressed: true })).toHaveTextContent(/At rest since /);
    fireEvent.click(within(station).getByRole("button", { name: "Yours 1" }));
    expect(await radio().findByRole("button", { name: /Which slice next\?/ })).toBeInTheDocument();
    expect(radio().queryByRole("region", { name: "Watching" })).toBeNull();
    // Control's state line says the same two things.
    fireEvent.click(radio().getByRole("tab", { name: "Control" }));
    expect(await radio().findByRole("heading", { name: "1 open card waits for you. At rest." })).toBeInTheDocument();
  });

  it("shows a provider-limit halt as recorded, with its wake time, on the station and in Standing", async () => {
    cardless = true;
    const wake = new Date(Date.now() + 2 * 3600_000).toISOString();
    halts = [{ session_id: "s-drv", declared_by: "driver", reason: LIMIT, declared_at: "2026-12-21T10:00:00Z", wake_at: wake }];
    const run = (activity: string) => [{ session_id: "s-drv", activity, slot0_busy: false, slot1_busy: false, busy_slots: [], pause_detail: null, slot0_health: null, slot1_health: null, attention: null }];
    runtime = run("idle");
    renderRelay();
    const station = await radio().findByRole("region", { name: "Driver of alpha" });
    expect(
      await within(station).findByText(/^halted, wakes by itself /),
    ).toBeInTheDocument();
    fireEvent.click(radio().getByRole("tab", { name: "Standing" }));
    expect(await radio().findByRole("heading", { name: /^Halted, wakes by itself / })).toBeInTheDocument();
    // Under a Pause, and once its runtime is gone, nothing wakes it.
    for (const now of [run("paused"), run("idle"), []]) {
      runtime = now;
      act(() => useActivityStore.setState((s) => ({ bySession: { ...s.bySession } })));
      const words = now.some((r) => r.activity === "idle") ? /^Halted, wakes by itself / : /^Halted, its wake set for /;
      expect(await radio().findByRole("heading", { name: words })).toBeInTheDocument();
    }
    // The reason as declared, whole.
    expect(radio().getByText((_, el) => el?.tagName === "P" && el.textContent === LIMIT)).toBeInTheDocument();
    expect(radio().getByText(/^Declared by /)).toBeInTheDocument();
  });

  it("lists an open card above the Driver's halt, whose reason stays whole below", async () => {
    const reason = Array.from({ length: 40 }, (_, i) => `Part ${i} of what it says.`).join("\n");
    halts = [{ session_id: "s-drv", declared_by: "driver", reason, declared_at: "2026-12-21T10:00:00Z", wake_at: null }];
    pending = [tray("s-1", "approval", "Push the branch?")];
    renderRelay();
    await radio().findByRole("region", { name: "Driver of alpha" });
    fireEvent.click(radio().getByRole("tab", { name: "Standing" }));
    const whole = () => radio().getByText((_, el) => el?.tagName === "P" && el.textContent === reason);
    const above = (a: Element, b: Element) => !!(a.compareDocumentPosition(b) & Node.DOCUMENT_POSITION_FOLLOWING);
    const mine = await radio().findByRole("region", { name: "Your move" });
    const row = within(mine).getByRole("button", { name: /Push the branch\?/ });
    expect(above(row, whole())).toBe(true);
    // The Driver's own row comes after the cards, and the halt before what is watched.
    expect(above(row, within(mine).getByRole("button", { name: /^alpha driver/ }))).toBe(true);
    expect(mine).not.toContainElement(whole());
    expect(above(whole(), radio().getByRole("region", { name: "Watching" }))).toBe(true);
    // Without a card the halt stands on top.
    cardless = true;
    act(() => fire("session:pending_choice", { session_id: "s-drv" }));
    await waitFor(() => expect(above(whole(), radio().getByRole("region", { name: "Your move" }))).toBe(true));
  });

  it("says an ordinary halt is the user's move once its wake has passed, and counts it", async () => {
    cardless = true;
    halts = [
      {
        session_id: "s-drv",
        declared_by: "driver",
        reason: "Waiting on your card.",
        declared_at: "2026-12-21T10:00:00Z",
        wake_at: "2026-12-21T10:05:00Z",
      },
    ];
    renderRelay();
    const station = await radio().findByRole("region", { name: "Driver of alpha" });
    expect(within(station).getByText("halted — your move (its wake time has passed)")).toBeInTheDocument();
    fireEvent.click(radio().getByRole("tab", { name: "Standing" }));
    expect(
      await radio().findByRole("heading", { name: "Halted — your move (its wake time has passed)" }),
    ).toBeInTheDocument();
    expect(radio().getByText(/^Declared by /)).toHaveTextContent(/· its wake time \S.* has passed$/);
    expect(within(station).getByRole("button", { name: "Yours 1" })).toBeInTheDocument();
    expect(radio().getByRole("heading", { name: "Your move · 1" })).toBeInTheDocument();
  });

  it("says a Driver whose ring stopped by itself is at rest, on the station and in Standing", async () => {
    cardless = true;
    const reason = "Every participant passed a full lap — nothing to add without you.";
    halts = [
      { session_id: "s-drv", declared_by: "system", reason, declared_at: "2026-12-21T10:00:00Z", wake_at: null, at_rest: true },
    ];
    renderRelay();
    const station = await radio().findByRole("region", { name: "Driver of alpha" });
    expect(within(station).getByText(/^At rest since /)).toBeInTheDocument();
    expect(within(station).getByRole("button", { name: "Yours 0" })).toBeInTheDocument();
    fireEvent.click(radio().getByRole("tab", { name: "Standing" }));
    expect(await radio().findByRole("heading", { name: "At rest" })).toBeInTheDocument();
    expect(radio().queryByRole("heading", { name: /your move/ })).toBeNull();
  });

  describe("a Driver at rest that a watch of its own wakes", () => {
    const inHours = (h: number) => new Date(Date.now() + h * 3_600_000).toISOString();
    const timed = (id: string, hours: number, over: Record<string, unknown> = {}) =>
      watch({ request_id: id, condition: JSON.stringify({ kind: "time", at: inHours(hours) }), ...over });
    const resting = { session_id: "s-drv", declared_by: "system", reason: "a full lap", declared_at: "2026-12-21T10:00:00Z", wake_at: null, at_rest: true };
    const line = async () => within(await radio().findByRole("region", { name: "Driver of alpha" })).getByRole("button", { pressed: true });
    const today = /At rest since/;
    beforeEach(() => {
      cardless = true;
      halts = [resting];
      runtime = [{ ...turnOf("s-drv", 1), activity: "idle", slot0_busy: false, busy_slots: [], busy_turns: [] }];
      watches = [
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
      runtime = none ?? runtime;
      renderRelay();
      const at = formatShort(JSON.parse(String((watches[1] as { condition: string }).condition)).at, Date.now());
      await waitFor(async () => expect(await line()).toHaveTextContent(`, wakes at ${at}`));
      fireEvent.click(radio().getByRole("tab", { name: "Standing" }));
      expect(await radio().findByRole("heading", { name: `At rest, wakes at ${at}` })).toBeInTheDocument();
      expect(radio().getByText("Message to resume sooner.")).toBeInTheDocument();
      const original = radio().getByText(resting.reason).closest("details");
      expect(original).not.toHaveAttribute("open");
      expect(original).toHaveTextContent("Original record");
    });

    it("keeps the rest time and the wake when Chat shows the latest message", async () => {
      messages = [msg(8, "driver", "text", "The tables are ready.")];
      controllers = [{ session_id: "s-drv", slugs: ["driver"], last: messages }];
      renderRelay();
      await radio().findByText("The tables are ready.", { selector: ".rl-bubble p" });
      const station = await radio().findByRole("region", { name: "Driver of alpha" });
      await waitFor(() => expect(station).not.toHaveTextContent("The tables are ready."));
      expect(station).toHaveTextContent(`At rest since ${formatShort(resting.declared_at)}, wakes at`);
    });

    it("says it in the one line of a station that is not tuned in, and in Agents", async () => {
      created = [session("s-new", "beta driver", "x")];
      projectOfNew = Promise.resolve({ project: "beta", provenance: "explicit" });
      controllers = [...controllers, { session_id: "s-new", slugs: ["driver"], last: [] }];
      const router = renderRelay();
      const at = formatShort(JSON.parse(String((watches[1] as { condition: string }).condition)).at, Date.now());
      fireEvent.click(within(await radio().findByRole("region", { name: "Driver of beta" })).getByRole("button", { pressed: false }));
      const alpha = within(radio().getByRole("region", { name: "Driver of alpha" }));
      expect(await alpha.findByText(`at rest, wakes at ${at}`)).toBeInTheDocument();
      await act(() => router.navigate("/relay/agents"));
      const rests = within(await screen.findByRole("region", { name: "At rest" }));
      const row = () => rests.getByRole("link", { name: /alpha driver/ }).querySelector(".rl-anote");
      await waitFor(() => expect(row()).toHaveTextContent(`wakes at ${at} · 20m ago · watching the queue`));
    });

    it.each([
      ["paused", () => void (runtime = [{ ...(runtime[0] as object), activity: "paused", pause_detail: "at_rest" }])],
      ["its runtime not read", () => void (runtimeFails = true)],
      ["held by its own Driver", () => void (halts = [{ ...resting, driver: { held: true, session_id: "s-b", slug: "driver", cannot_be_woken: null } }])],
      [
        "behind an open approval card",
        () => {
          cardless = false;
          pending = [tray("s-drv", "approval", "Push the branch?")];
        },
      ],
    ])("promises no wake that cannot come: %s", async (why, block) => {
      block();
      renderRelay();
      const status = why === "held by its own Driver" ? /held at rest by its Driver/ : today;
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
      watchesFail = true;
      fireEvent.click(radio().getByRole("tab", { name: "Watches" }));
      expect(await radio().findByRole("alert")).toHaveTextContent(/Could not read its watches/);
      expect(await line()).toHaveTextContent(today);
      expect(await line()).not.toHaveTextContent(/wakes at/);
    });
  });

  it("shows a paused Driver as paused, by whom, and says a message releases the Pause", async () => {
    cardless = true;
    runtime = [
      { session_id: "s-drv", activity: "paused", pause_detail: "at_rest", slot0_busy: false, slot1_busy: false, busy_slots: [], slot0_health: null, slot1_health: null, attention: null },
    ];
    renderRelay();
    const station = await radio().findByRole("region", { name: "Driver of alpha" });
    await waitFor(() => expect(within(station).getByText("Paused")).toBeInTheDocument());
    expect(radio().getByText(/a message releases the Pause/)).toBeInTheDocument();
    fireEvent.click(radio().getByRole("tab", { name: "Standing" }));
    expect(await radio().findByRole("heading", { name: /^Paused by you at / })).toBeInTheDocument();
  });

  it("shows the user's recorded words and the Driver's prose, and nothing else of the channel", async () => {
    words = [{ message_id: 5, created_at: "2026-12-21T10:00:00Z", text: "Approve" }];
    messages = [
      // A gate answer's channel row can carry the command's output under the words.
      msg(5, "user", "text", "Approve\n\nexit 0 — the command's output"),
      msg(6, "user", "system_notice", "a host notice"),
      msg(7, "user", "text", "a plugin's message"),
      msg(8, "driver", "text", "On it."),
      msg(9, "hands", "text", "a peer's line"),
      msg(10, "driver", "tool_use", '{"name":"Bash"}'),
    ];
    renderRelay();
    const chat = await radio().findByLabelText("Chat with this Driver");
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
    older = true;
    renderRelay();
    const chat = within(await radio().findByLabelText("Chat with this Driver"));
    expect(await chat.findByRole("button", { name: "Show earlier lines" })).toBeInTheDocument();
    expect(chat.queryByText(/^Nothing said/)).toBeNull();
    // The user's words from before the Driver's window stand above it, and
    // where that starts is said there.
    words = [{ message_id: 5, created_at: "2026-12-21T07:47:00Z", text: "Yes, delete it." }];
    messages = [msg(900, "driver", "text", "Installed.")];
    act(() => fire("session:resync", {}));
    const gap = await chat.findByRole("button", { name: "Show the Driver's lines before this" });
    expect(chat.queryByRole("button", { name: "Show earlier lines" })).toBeNull();
    const text = gap.closest(".rl-airchat")!.textContent!;
    const at = ["Yes, delete it.", "lines before this", "Installed."].map((t) => text.indexOf(t));
    expect(at).toEqual([...at].sort((a, b) => a - b));
    expect(at[0]).toBeGreaterThan(-1);
    // With everything read and nothing in it, it says so.
    [words, messages, older] = [[], [], false];
    act(() => fire("session:resync", {}));
    expect(await chat.findByText("Nothing said between you and this Driver yet.")).toBeInTheDocument();
  });

  it("reads earlier lines in place, and leaves the line the user reads where it stands", async () => {
    older = true;
    messages = [msg(900, "driver", "text", "Installed."), msg(901, "driver", "text", "Checked.")];
    earlier = [msg(8, "driver", "text", "The plan."), msg(9, "driver", "text", "The build.")];
    earlierFail = true;
    renderRelay();
    const pane = await radio().findByLabelText("Chat with this Driver");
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
      earlierFail = false;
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
    words = Array.from({ length: 1000 }, (_, i) => ({ message_id: i + 10, created_at: "2026-12-21T07:47:00Z", text: "yes" }));
    act(() => fire("session:resync", {}));
    expect(await chat.findByText(/^Earlier lines are in/)).toHaveTextContent("Earlier lines are in Everything.");
  });

  it("lets go of a halt when its refusal comes", async () => {
    const halt = haltCall(9, "Waiting for a peer.", { at: "2026-12-21T10:00:00Z" });
    messages = [halt];
    renderRelay();
    expect(await radio().findByText("Waiting for a peer.")).toBeInTheDocument();
    const refusal = msg(10, "driver", "tool_result", '{"content":"refused","is_error":true,"tool_use_id":"t9"}');
    messages = [halt, refusal];
    act(() => fire("agent:messages:batch", [refusal]));
    await waitFor(() => expect(radio().queryByText("Waiting for a peer.")).toBeNull());
  });

  it("keeps a draft per station across panes and remounts, separate from the session composer", async () => {
    controllers.push({ session_id: "s-b", slugs: ["driver"], last: [] });
    localStorage.setItem("bothq:draft:s-drv", "session only");
    renderRelay();
    const box = () => radio().getByLabelText("Message this Driver");
    await radio().findByLabelText("Message this Driver");
    expect(box()).toHaveValue("");
    fireEvent.change(box(), { target: { value: "  alpha draft" } });
    fireEvent.click(radio().getByRole("tab", { name: "Standing" }));
    fireEvent.click(radio().getByRole("tab", { name: "Chat" }));
    expect(box()).toHaveValue("  alpha draft");
    fireEvent.click(radio().getByRole("button", { name: /^beta/ }));
    expect(box()).toHaveValue("");
    fireEvent.change(box(), { target: { value: "beta draft" } });
    cleanup();
    renderRelay();
    expect(await radio().findByLabelText("Message this Driver")).toHaveValue("beta draft");
    expect(localStorage.length).toBe(1);
    expect(sessionStorage.length).toBe(0);
    fireEvent.change(box(), { target: { value: "" } });
    expect(localStorage.length).toBe(1);
    fireEvent.click(radio().getByRole("button", { name: /^alpha/ }));
    expect(box()).toHaveValue("  alpha draft");
    expect(localStorage.getItem("bothq:draft:s-drv")).toBe("session only");
    expect(calls("broadcast_message")).toHaveLength(0);
  });

  it("keeps a failed draft and locks a pending send across remounts", async () => {
    renderRelay();
    const box = await radio().findByLabelText("Message this Driver");
    const original = mockInvoke.getMockImplementation()!;
    let finish = () => {};
    const sent = new Promise<void>((resolve) => (finish = resolve));
    mockInvoke.mockImplementation((cmd, args) =>
      cmd === "broadcast_message" ? calls(cmd).length === 1 ? Promise.reject("offline") : sent : original(cmd, args));
    fireEvent.change(box, { target: { value: "one copy" } });
    fireEvent.submit(box.closest("form")!);
    await radio().findByText(/Not sent: .*offline/);
    expect(box).toHaveValue("one copy");
    expect(localStorage.length).toBe(0);
    fireEvent.submit(box.closest("form")!);
    fireEvent.click(radio().getByRole("tab", { name: "Standing" }));
    fireEvent.click(radio().getByRole("tab", { name: "Chat" }));
    const reopened = radio().getByLabelText("Message this Driver");
    expect(reopened).toHaveAttribute("readonly");
    fireEvent.submit(reopened.closest("form")!);
    expect(calls("broadcast_message")).toHaveLength(2);
    await act(async () => finish());
    await waitFor(() => expect(reopened).toHaveValue(""));
    expect(localStorage.length).toBe(0);
  });

  it("returns a message to its station draft even when its box closes during take-back", async () => {
    runtime = [turnOf("s-drv", 1)];
    slot = { text: "first", picks: [] };
    renderRelay();
    const back = await radio().findByRole("button", { name: "Take it back" });
    fireEvent.change(radio().getByLabelText("Message this Driver"), { target: { value: "second" } });
    fireEvent.click(back);
    fireEvent.click(radio().getByRole("tab", { name: "Standing" }));
    await waitFor(() => expect(slot).toBeNull());
    expect(localStorage.getItem("bothq:draft:s-drv")).toBeNull();
    fireEvent.click(radio().getByRole("tab", { name: "Chat" }));
    await waitFor(() => expect(radio().getByLabelText("Message this Driver")).toHaveValue("first\n\nsecond"));
    expect(calls("unstage_user_response")).toHaveLength(1);
  });

  it("keeps answer and rejection drafts apart and clears an offscreen settlement", async () => {
    renderRelay("/relay?open=c-s-drv");
    fireEvent.change(await radio().findByLabelText("Your own answer"), { target: { value: "tomorrow" } });
    fireEvent.click(radio().getByRole("tab", { name: "Standing" }));
    fireEvent.click(radio().getByRole("tab", { name: "Cards 2" }));
    fireEvent.click(radio().getByRole("button", { name: /Push the branch/ }));
    const reason = await radio().findByLabelText("Rejection reason");
    expect(reason).toHaveValue("");
    fireEvent.change(reason, { target: { value: "needs tests" } });
    cleanup();
    renderRelay("/relay?open=c-s-drv");
    expect(await radio().findByLabelText("Your own answer")).toHaveValue("tomorrow");
    expect(localStorage.length).toBe(0);
    expect(sessionStorage.length).toBe(0);
    pending = pending.slice(1);
    act(() => fire("session:choice_resolved", { choice_id: "c-s-1", picked: "(withdrawn)" }));
    expect(radio().getByLabelText("Your own answer")).toHaveValue("tomorrow");
    expect(calls("send_user_response")).toHaveLength(0);
    expect(calls("resolve_choice")).toHaveLength(0);
    // Replay an old tray snapshot to check that the offscreen draft is gone.
    cleanup();
    pending.push(tray("s-1", "approval", "Push the branch?"));
    renderRelay("/relay?open=c-s-1");
    expect(await radio().findByLabelText("Rejection reason")).toHaveValue("");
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

  it("sends one message with broadcast_message and never answers a card with it", async () => {
    renderRelay();
    const box = await radio().findByRole("textbox", { name: "Message this Driver" });
    fireEvent.change(box, { target: { value: "Where are we?" } });
    const send = radio().getByRole("button", { name: "Send to Driver" });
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
    const box = await radio().findByRole("textbox", { name: "Message this Driver" });
    await waitFor(() => expect(calls("get_app_setting").some(([, a]) => (a as { key: string }).key === "promptcodes")).toBe(true));
    expect(radio().queryByText(/Enter sends/)).toBeNull();
    fireEvent.focus(box);
    expect(radio().getByText(/Enter sends, Shift\+Enter starts a new line/)).toBeInTheDocument();
    fireEvent.change(box, { target: { value: "/where" } });
    fireEvent.keyDown(box, { key: "Enter", shiftKey: true });
    fireEvent.keyDown(box, { key: "Enter", isComposing: true });
    expect(calls("broadcast_message")).toHaveLength(0);
    fireEvent.keyDown(box, { key: "Enter" });
    await waitFor(() => expect(calls("broadcast_message")).toHaveLength(1));
    expect(calls("broadcast_message")[0][1]).toEqual({ sessionId: "s-drv", text: "\n> Where are we?\n> Short.\n\n" });
    fireEvent.blur(box);
    expect(radio().queryByText(/Enter sends/)).toBeNull();
  });

  it("keeps the help until a press that took the focus is over, so the chat does not move under its click", async () => {
    renderRelay();
    const box = await radio().findByRole("textbox", { name: "Message this Driver" });
    fireEvent.focus(box);
    fireEvent.pointerDown(document.body);
    fireEvent.blur(box);
    expect(radio().getByText(/Enter sends/)).toBeInTheDocument();
    fireEvent.pointerUp(document.body);
    // The click comes in this same task, with the chat still in place.
    expect(radio().getByText(/Enter sends/)).toBeInTheDocument();
    await waitFor(() => expect(radio().queryByText(/Enter sends/)).toBeNull());
  });

  it("stages a message while the Driver is working, shows it until it is delivered, and gives it back", async () => {
    runtime = [
      { session_id: "s-drv", activity: "busy", pause_detail: null, slot0_busy: true, slot1_busy: false, busy_slots: [0], slot0_health: null, slot1_health: null, attention: null },
    ];
    renderRelay();
    const box = await radio().findByRole("textbox", { name: "Message this Driver" });
    await waitFor(() => expect(radio().getByRole("status")).toHaveTextContent("This Driver is working. If you stage a message now, it waits until the turn ends, so it cuts nothing."));
    // The help beside the field uses the button's word.
    fireEvent.focus(box);
    expect(radio().getByText(/^Enter stages, Shift\+Enter starts a new line/)).toBeInTheDocument();
    fireEvent.change(box, { target: { value: "Stop that." } });
    fireEvent.click(await radio().findByRole("button", { name: "Stage" }));
    expect(await radio().findByText("Staged: delivered when its turn ends.")).toBeInTheDocument();
    expect(slot).toEqual({ text: "Stop that.", picks: [] });
    expect(box).toHaveValue("");
    // The slot is full: the next words wait in the field, and nothing replaces it.
    fireEvent.change(box, { target: { value: "And then the docs." } });
    expect(radio().getByRole("button", { name: "Stage" })).toBeDisabled();
    fireEvent.submit(box.closest("form")!);
    // Taken back, it stands before them.
    fireEvent.click(radio().getByRole("button", { name: "Take it back" }));
    await waitFor(() => expect(box).toHaveValue("Stop that.\n\nAnd then the docs."));
    expect(slot).toBeNull();
    fireEvent.submit(box.closest("form")!);
    await radio().findByText("Staged: delivered when its turn ends.");
    expect(calls("stage_user_response")).toHaveLength(2);
    // A failed send can merge the newer stage into a fresh slot.
    slot = { id: "merged", text: "first and second", picks: [] };
    act(() => fire("session:stage_merged", { session_id: "s-drv" }));
    await radio().findByText("first and second");
    const reads = calls("get_staged_response").length;
    act(() => fire("session:stage_delivered", { session_id: "s-drv", id: "older" }));
    await waitFor(() => expect(calls("get_staged_response").length).toBe(reads + 1));
    expect(radio().getByText("first and second")).toBeInTheDocument();
    // Delivered: the note goes, and what was typed since stays.
    fireEvent.change(box, { target: { value: "One more." } });
    slot = null;
    act(() => fire("session:stage_delivered", { session_id: "s-drv" }));
    await waitFor(() => expect(radio().queryByText(/^Staged/)).toBeNull());
    expect(box).toHaveValue("One more.");
    expect(calls("broadcast_message")).toHaveLength(0);
  });

  it("stages a message beside an answer, and nothing over words unsent in the session's own box", async () => {
    runtime = [
      { session_id: "s-drv", activity: "busy", pause_detail: null, slot0_busy: true, slot1_busy: false, busy_slots: [0], slot0_health: null, slot1_health: null, attention: null },
    ];
    const answer = { choice_id: "c-s-drv", picked: "Yes" };
    slot = { text: "", picks: [answer] };
    const draft = "bothq:draft:s-drv";
    localStorage.setItem(draft, "half a thought");
    try {
      renderRelay();
      const box = await radio().findByRole("textbox", { name: "Message this Driver" });
      expect(await radio().findByText("Answer: “Yes” (take it back on its card)")).toBeInTheDocument();
      expect(radio().queryByRole("button", { name: "Take it back" })).toBeNull();
      fireEvent.change(box, { target: { value: "And the docs." } });
      fireEvent.click(radio().getByRole("button", { name: "Stage" }));
      expect(await radio().findByText(/^Not staged: an unsent message stands in the session's own box/)).toBeInTheDocument();
      expect([box, localStorage.getItem(draft)]).toEqual([expect.objectContaining({ value: "And the docs." }), "half a thought"]);
      expect(calls("stage_user_response")).toHaveLength(0);
      localStorage.removeItem(draft);
      fireEvent.click(radio().getByRole("button", { name: "Stage" }));
      fireEvent.click(await radio().findByRole("button", { name: "Take it back" }));
      expect(calls("stage_user_response")[0]![1]).toEqual({
        sessionId: "s-drv",
        text: "And the docs.",
        picks: [answer],
        read: { held: { text: "", picks: [answer] } },
      });
      // The message comes back; the answer stays staged.
      await waitFor(() => expect(box).toHaveValue("And the docs."));
      expect(slot).toEqual({ text: "", picks: [answer] });
    } finally {
      localStorage.removeItem(draft);
    }
  });

  it("shows every question of a planner task whole, and leads to its page", async () => {
    const asking = JSON.stringify({ asked: [{ question: "Which branch?", options: ["main", "next"] }, { question: "Keep the copy?", options: [] }] });
    tasks = [{ id: 30, number: 3, title: "sort the shelf", status: "running", hold: false, archived_at: null, run: { sight: "waiting", asking, last_line: null } }];
    cardless = true;
    renderRelay();
    const station = await radio().findByRole("region", { name: "Driver of alpha" });
    fireEvent.click(await within(station).findByRole("button", { name: "Yours 1" }));
    const row = await radio().findByRole("button", { name: /^sort the shelf/ });
    expect(row).toHaveTextContent("asks: Which branch?main · nextasks: Keep the copy?");
  });

  it("does not hand back a message that was delivered before the click", async () => {
    runtime = [
      { session_id: "s-drv", activity: "busy", pause_detail: null, slot0_busy: true, slot1_busy: false, busy_slots: [0], slot0_health: null, slot1_health: null, attention: null },
    ];
    slot = { text: "Stop that.", picks: [] };
    renderRelay();
    const back = await radio().findByRole("button", { name: "Take it back" });
    slot = null;
    fireEvent.click(back);
    expect(await radio().findByText("Not taken back: it was delivered already")).toBeInTheDocument();
    expect(radio().getByRole("textbox", { name: "Message this Driver" })).toHaveValue("");
    expect(calls("unstage_user_response")).toHaveLength(0);
  });

  it("answers a halted session in place, with its halt whole, and sends the Driver's own halt to the chat", async () => {
    cardless = true;
    drivers = [{ session_id: "s-1", driver: "s-drv" }];
    const halt = (session_id: string, reason: string) => ({ session_id, declared_by: "hands", reason, declared_at: "2026-12-21T10:00:00Z", wake_at: null, at_rest: false, driver: null });
    halts = [halt("s-1", "Two ways to split it.\nWhich one?"), halt("s-drv", "Pick the slice.")];
    const router = renderRelay();
    const station = await radio().findByRole("region", { name: "Driver of alpha" });
    fireEvent.click(await within(station).findByRole("button", { name: "Yours 2" }));
    const row = await radio().findByRole("button", { name: /^fix the parser #7/ });
    fireEvent.click(row);
    expect(await radio().findByRole("region", { name: "Its halt" })).toHaveTextContent("Two ways to split it. Which one?");
    expect(radio().getByText(/A message ends the halt\. It goes past the Driver/)).toBeInTheDocument();
    const box = radio().getByRole("textbox", { name: "Message fix the parser #7" });
    fireEvent.change(box, { target: { value: "By module." } });
    // Its Driver answers first: the box stays with what is typed in it.
    halts = halts.slice(1);
    act(() => fire("session:halt_cleared", { session_id: "s-1" }));
    expect(await radio().findByText(/^It is not halted any more/)).toBeInTheDocument();
    expect(box).toHaveValue("By module.");
    fireEvent.click(radio().getByRole("button", { name: "Send" }));
    expect(await radio().findByText("Sent to “fix the parser #7”.")).toBeInTheDocument();
    expect(calls("broadcast_message").map(([, a]) => a)).toEqual([{ sessionId: "s-1", text: "By module." }]);
    expect(radio().queryByRole("textbox")).toBeNull();
    fireEvent.click(radio().getByRole("button", { name: /^alpha driver/ }));
    expect(await radio().findByRole("textbox", { name: "Message this Driver" })).toBeInTheDocument();
    expect(router.state.location.pathname).toBe("/relay");
  });

  it("shows a Driver's halt in its chat as its closing words, and keeps them above the answer", async () => {
    const said = () => [...radio().getByLabelText("Chat with this Driver").querySelectorAll(".rl-bubble")].map((e) => e.textContent);
    messages = [{ ...msg(9, "driver", "text", "Reading the plan."), created_at: "2026-12-21T09:55:00Z" }];
    halts = [{ session_id: "s-drv", declared_by: "driver", reason: "Two ways: **A** or B. Which?", declared_at: "2026-12-21T10:00:00Z", wake_at: null, at_rest: false, driver: null }];
    renderRelay();
    // Its call is not read yet: the halt stands where it was declared.
    expect(await radio().findByText(/halted — your move ·/)).toBeInTheDocument();
    expect(said()).toEqual(["Reading the plan.", "Two ways: A or B. Which?"]);
    // Read, it is the same halt, once.
    messages = [
      ...messages,
      haltCall(10, "Not this one yet.", { at: "2026-12-21T09:59:00Z" }),
      haltCall(11, "Two ways: **A** or B. Which?", { at: "2026-12-21T10:00:00Z" }),
    ];
    act(() => fire("agent:messages:batch", messages.slice(1)));
    expect(await radio().findByText(/· and 1 earlier halt$/)).toHaveTextContent(/halted — your move ·/);
    expect(said()).toEqual(["Reading the plan.", "Two ways: A or B. Which?"]);
    // The user answers: the halt ends, and what was answered stays readable.
    halts = [];
    words = [{ message_id: 12, created_at: "2026-12-21T10:03:00Z", text: "A." }];
    act(() => fire("session:halt_cleared", { session_id: "s-drv" }));
    act(() => fire("session:resync", {}));
    await waitFor(() => expect(said()).toEqual(["Reading the plan.", "Two ways: A or B. Which?", "A."]));
    expect(radio().queryByText(/your move ·/)).toBeNull();
    // Its ring stops by itself: that asks nothing, and says nothing here.
    halts = [{ session_id: "s-drv", declared_by: "system", reason: "Everyone passed.", declared_at: "2026-12-21T10:05:00Z", wake_at: null, at_rest: true, driver: null }];
    act(() => fire("session:awaiting_user", { session_id: "s-drv" }));
    await radio().findByText(/^This Driver is at rest/);
    expect(said()).toHaveLength(3);
  });

  it("keeps the reason of a halt another declared above the answer to it, and wherever the user has been since", async () => {
    const chat = () => radio().getByLabelText("Chat with this Driver");
    const said = () => [...chat().querySelectorAll(".rl-bubble")].map((e) => e.textContent);
    messages = [{ ...msg(9, "driver", "text", "Reading the plan."), created_at: "2026-12-21T09:55:00Z" }];
    halts = [{ session_id: "s-drv", declared_by: "eyes", reason: "Which **branch**?", declared_at: "2026-12-21T10:00:00Z", wake_at: null, at_rest: false, driver: null }];
    renderRelay();
    expect(await radio().findByText(/halted — your move ·/)).toBeInTheDocument();
    expect(said()).toEqual(["Reading the plan.", "Which branch?"]);
    halts = [];
    words = [{ message_id: 12, created_at: "2026-12-21T10:03:00Z", text: "This one." }];
    messages = [...messages, { ...msg(13, "driver", "text", "Taken."), created_at: "2026-12-21T10:04:00Z" }];
    act(() => fire("session:halt_cleared", { session_id: "s-drv" }));
    act(() => fire("session:resync", {}));
    const all = ["Reading the plan.", "Which branch?", "This one.", "Taken."];
    await waitFor(() => expect(said()).toEqual(all));
    expect(within(chat()).getByText(/EYES/).closest("small")).toHaveTextContent(/halted ·/);
    fireEvent.click(radio().getByRole("tab", { name: "Standing" }));
    fireEvent.click(radio().getByRole("tab", { name: "Chat" }));
    await waitFor(() => expect(said()).toEqual(all));
  });

  it("re-reads the chat when the Driver's session posts", async () => {
    renderRelay();
    await radio().findByLabelText("Chat with this Driver");
    await waitFor(() => expect(calls("get_session_user_words").length).toBeGreaterThan(0));
    messages = [msg(11, "driver", "text", "CI is green.")];
    const reads = calls("get_driver_lines").length;
    // Neither another session's line nor this one's tool traffic changes it.
    act(() => fire("agent:messages:batch", [{ ...msg(9, "hands", "text", "theirs"), session_id: "s-other" }]));
    act(() => fire("agent:messages:batch", [msg(10, "driver", "tool_use", '{"name":"Bash"}')]));
    expect(calls("get_driver_lines")).toHaveLength(reads);
    act(() => fire("agent:messages:batch", messages));
    expect(await radio().findByText("CI is green.")).toBeInTheDocument();
  });

  it("catches the user's own words up on a resync, with no message batch after it", async () => {
    renderRelay();
    await radio().findByLabelText("Chat with this Driver");
    await waitFor(() => expect(handlers.has("session:resync")).toBe(true));
    // The batch carrying the user's message was lost; only the resync arrives.
    words = [{ message_id: 12, created_at: "2026-12-21T10:00:00Z", text: "Hold the push." }];
    messages = [msg(12, "user", "text", "Hold the push.")];
    act(() => fire("session:resync", {}));
    expect(await radio().findByText("Hold the push.")).toBeInTheDocument();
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
      messages = [msg(8, "driver", "text", "An hours-old line."), msg(9, "driver", "text", "The newest line.")];
      renderRelay();
      expect(await radio().findByText("The newest line.")).toBeInTheDocument();
      const chat = radio().getByLabelText("Chat with this Driver");
      expect(chat.scrollTop).toBe(5000);

      // At the end, a new line is followed.
      height = 5200;
      messages = [...messages, msg(10, "driver", "text", "One more.")];
      act(() => fire("session:resync", {}));
      expect(await radio().findByText("One more.")).toBeInTheDocument();
      expect(chat.scrollTop).toBe(5200);

      // Reading earlier lines, the user is not pulled back down, and has a way
      // back that stands there only as long.
      const back = () => radio().queryByRole("button", { name: "↓ Jump to latest" });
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
      messages = [...messages, msg(11, "driver", "text", "And another.")];
      act(() => fire("session:resync", {}));
      expect(await radio().findByText("And another.")).toBeInTheDocument();
      expect(chat.scrollTop).toBe(120);
      expect(back()).toBeInTheDocument();

      // Back at the end, it follows again.
      chat.scrollTop = 5000;
      fireEvent.scroll(chat);
      expect(back()).toBeNull();
      height = 5600;
      messages = [...messages, msg(12, "driver", "text", "The last one.")];
      act(() => fire("session:resync", {}));
      expect(await radio().findByText("The last one.")).toBeInTheDocument();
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

  it("opens a card in place under its row, one at a time, and answers it there", async () => {
    const router = renderRelay();
    const station = await radio().findByRole("region", { name: "Driver of alpha" });
    // From Standing, a card's row leads to the Cards pane with it open.
    fireEvent.click(within(station).getByRole("button", { name: "Yours 2" }));
    const inStanding = await radio().findByRole("button", { name: /Push the branch\?/ });
    fireEvent.keyDown(inStanding, { key: "a" });
    fireEvent.click(inStanding);
    const gate = await radio().findByRole("region", { name: /^Approval from/ });
    expect(gate).toHaveFocus();
    expect(radio().getByRole("tab", { name: "Cards 2" })).toHaveAttribute("aria-selected", "true");
    // A key on the row answers nothing; on the focused card it does.
    const row = radio().getByRole("button", { name: /Push the branch\?/, expanded: true });
    fireEvent.keyDown(row, { key: "a" });
    expect(calls("resolve_choice")).toHaveLength(0);
    // Another row opens its card instead; its second click of two does nothing.
    const question = radio().getByRole("button", { name: /Which slice next\?/, expanded: false });
    fireEvent.click(question, { detail: 1 });
    fireEvent.click(question, { detail: 2 });
    expect(radio().getByRole("region", { name: /^Question from/ })).toHaveFocus();
    expect(radio().queryByRole("region", { name: /^Approval from/ })).toBeNull();
    fireEvent.click(radio().getByRole("button", { name: /Push the branch\?/ }));
    // Its station's tab again leaves it, and what is typed on it, alone.
    fireEvent.change(radio().getByLabelText("Rejection reason"), { target: { value: "not yet" } });
    fireEvent.click(radio().getByRole("tab", { name: "Cards 2" }));
    fireEvent.click(radio().getByRole("button", { name: /^Reject/ }));
    await waitFor(() => expect(calls("resolve_choice").map(([, a]) => a)).toEqual([{ choiceId: "c-s-1", picked: "Reject — not yet", confirmStale: false }]));
    expect(router.state.location.pathname).toBe("/relay");
  });

  it("marks staged answers in Standing and Cards until delivery, ignoring a draft", async () => {
    pending = [tray("s-drv", "choice", "Which slice next?")];
    renderRelay("/relay?open=c-s-drv");
    fireEvent.change(await radio().findByLabelText("Your own answer"), { target: { value: "later" } });
    const mark = /Staged · delivered when the turn ends/;
    expect(radio().queryByText(mark)).toBeNull();
    slot = { text: "", picks: [{ choice_id: "c-s-drv", picked: "Yes" }] };
    act(() => fire("session:stage_merged", { session_id: "s-drv" }));
    expect(await radio().findByText(mark)).toBeInTheDocument();
    fireEvent.click(radio().getByRole("tab", { name: "Standing" }));
    expect(await radio().findByText(mark)).toBeInTheDocument();
    let release = () => {};
    slot = new Promise<null>((done) => (release = () => done(null)));
    act(() => fire("session:stage_delivered", { session_id: "s-drv", choice_ids: ["c-s-drv"] }));
    expect(radio().queryByText(mark)).toBeNull();
    await act(async () => release());
    expect(radio().queryByText(mark)).toBeNull();
    expect(calls("stage_user_response")).toHaveLength(0);
    expect(calls("send_user_response")).toHaveLength(0);
  });

  it("says in Standing and in Cards which card only the user may answer", async () => {
    pending = [tray("s-1", "approval", "Push the branch?"), { ...tray("s-drv", "choice", "Which slice next?"), user_only_reason: "it spends money" }];
    renderRelay();
    const station = await radio().findByRole("region", { name: "Driver of alpha" });
    for (const open of [within(station).getByRole("button", { name: "Yours 2" }), radio().getByRole("tab", { name: "Cards 2" })]) {
      fireEvent.click(open);
      expect(await radio().findByRole("button", { name: /Which slice next\?/ })).toHaveTextContent(/ · only you/);
      expect(radio().getByRole("button", { name: /Push the branch\?/ })).not.toHaveTextContent("only you");
    }
    // Control's state line, a session page's own, counts its own session's cards.
    fireEvent.click(radio().getByRole("tab", { name: "Control" }));
    expect(await radio().findByRole("heading", { name: /^1 open card \(only you\) waits for you\./ })).toBeInTheDocument();
    pending = [...pending, { ...tray("s-drv", "choice", "Which day?"), choice_id: "c-day" }];
    act(() => fire("session:pending_choice", { session_id: "s-drv" }));
    expect(await radio().findByRole("heading", { name: /^2 open cards \(1 only you\) wait for you\./ })).toBeInTheDocument();
    // So does the row of a session under it.
    const under = within(radio().getByRole("region", { name: "Sessions here" }));
    expect(under.getByRole("button", { name: /fix the parser #7/ })).not.toHaveTextContent("only you");
    pending = [{ ...tray("s-1", "choice", "Which colour?"), user_only_reason: "it spends money" }];
    act(() => fire("session:pending_choice", { session_id: "s-1" }));
    await waitFor(() => expect(under.getByRole("button", { name: /fix the parser #7/ })).toHaveTextContent(/only you · 1 question/));
  });

  it("says Sent after an answer and opens nothing by itself, and keeps the open card through a refetch", async () => {
    pending = [tray("s-1", "approval", "Push the branch?")];
    renderRelay();
    await radio().findByRole("region", { name: "Driver of alpha" });
    fireEvent.click(radio().getByRole("tab", { name: "Cards 1" }));
    fireEvent.click(await radio().findByRole("button", { name: /Push the branch\?/ }));
    fireEvent.change(await radio().findByLabelText("Rejection reason"), { target: { value: "not yet" } });
    // An urgent one arrives ahead of it.
    pending = [{ ...tray("s-drv", "approval", "Stop the job?"), urgent_reason: "it overruns" }, ...pending];
    act(() => fire("session:pending_choice",{ session_id: "s-drv" }));
    expect(await radio().findByRole("tab", { name: "Cards 2" })).toBeInTheDocument();
    expect(radio().getByLabelText("Rejection reason")).toHaveValue("not yet");
    expect(radio().getByRole("region", { name: /^Approval from/ })).toBeInTheDocument();
    pending = pending.slice(0, 1);
    fireEvent.click(radio().getByRole("button", { name: /^Reject/ }));
    const sent = await radio().findByText("Sent.");
    await waitFor(() => expect(sent.parentElement).toHaveFocus());
    expect(radio().queryByRole("region", { name: /approval from/i })).toBeNull();
    expect(radio().getByRole("button", { name: /Stop the job\?/, expanded: false })).toBeInTheDocument();
  });

  it("keeps the open card and what is typed while a new session's read is pending, and takes no focus from another field", async () => {
    const router = renderRelay();
    await radio().findByRole("region", { name: "Driver of alpha" });
    fireEvent.click(radio().getByRole("tab", { name: "Cards 2" }));
    fireEvent.click(await radio().findByRole("button", { name: /Push the branch\?/ }));
    const reason = await radio().findByLabelText("Rejection reason");
    fireEvent.change(reason, { target: { value: "not yet" } });
    const elsewhere = document.body.appendChild(document.createElement("input"));
    try {
      elsewhere.focus();
      // A session is made; the answer about its project is slow.
      let answer = () => {};
      projectOfNew = new Promise((done) => (answer = () => done({ project: "gamma", provenance: "explicit" })));
      created = [session("s-new", "a new one", "starting")];
      act(() => fire("session:created", { session_id: "s-new" }));
      await waitFor(() => expect(calls("get_session_project_info").some(([, a]) => (a as { sessionId: string }).sessionId === "s-new")).toBe(true));
      expect(radio().queryByText("Tuning in…")).toBeNull();
      expect(radio().getByLabelText("Rejection reason")).toBe(reason);
      await act(async () => answer());
      fireEvent.click(radio().getByRole("button", { name: /^Show the .* stations$/ }));
      expect(await radio().findByTitle("No Driver session open for beta, gamma")).toBeInTheDocument();
      expect(radio().getByLabelText("Rejection reason")).toBe(reason);
      expect(reason).toHaveValue("not yet");
      expect(elsewhere).toHaveFocus();
      // A link opens a card, and leaves the field its keys too.
      await act(() => router.navigate("/relay?open=c-s-drv"));
      expect(await radio().findByRole("region", { name: /^Question from/ })).toBeInTheDocument();
      expect(elsewhere).toHaveFocus();
    } finally {
      elsewhere.remove();
    }
  });

  it("stays where the last link tuned it, when a card's link before it waits for a slow read", async () => {
    let answer = () => {};
    halts = new Promise((done) => (answer = () => done([]))) as unknown as unknown[];
    const router = renderRelay();
    await waitFor(() => expect(calls("list_session_halts").length).toBeGreaterThan(0));
    await act(() => router.navigate("/relay?open=c-s-drv"));
    await act(() => router.navigate("/relay?radio=s-drv&pane=log"));
    await act(async () => answer());
    await radio().findByRole("region", { name: "Driver of alpha" });
    expect(await radio().findByRole("tab", { name: "Log" })).toHaveAttribute("aria-selected", "true");
    expect(radio().queryByRole("region", { name: /^Question from/ })).toBeNull();
  });

  it("gives an open card the stations' room, until it is closed or they are asked for", async () => {
    renderRelay();
    const stationsShown = () => radio().queryAllByRole("region", { name: /^Driver of/ }).length;
    await radio().findByRole("region", { name: "Driver of alpha" });
    fireEvent.click(radio().getByRole("tab", { name: "Cards 2" }));
    expect(stationsShown()).toBe(1);
    const row = await radio().findByRole("button", { name: /Push the branch\?/ });
    fireEvent.click(row, { detail: 1 });
    expect(stationsShown()).toBe(0);
    expect(radio().getByText("alpha driver", { selector: ".rl-tunedtitle small" })).toBeInTheDocument();
    // Asked for, they come back and the card stays, with what is typed on it.
    fireEvent.change(radio().getByLabelText("Rejection reason"), { target: { value: "not yet" } });
    fireEvent.click(radio().getByRole("button", { name: /^Show the / }));
    expect(stationsShown()).toBe(1);
    expect(radio().getByLabelText("Rejection reason")).toHaveValue("not yet");
    // The next card has the room again; closed, the stations are back, and
    // the second click of a double click on its row tunes none of them.
    const other = radio().getByRole("button", { name: /Which slice next\?/ });
    fireEvent.click(other, { detail: 1 });
    expect(stationsShown()).toBe(0);
    fireEvent.click(other, { detail: 1 });
    expect(stationsShown()).toBe(1);
    fireEvent.click(within(radio().getByRole("region", { name: "Driver of alpha" })).getByRole("button", { pressed: true }), { detail: 2 });
    expect(radio().getByRole("tab", { name: "Cards 2" })).toHaveAttribute("aria-selected", "true");
    // With no card left there is nothing to make room for.
    fireEvent.click(other, { detail: 1 });
    expect(stationsShown()).toBe(0);
    pending = [];
    act(() => fire("session:choice_resolved", { session_id: "s-1" }));
    await waitFor(() => expect(stationsShown()).toBe(1));
    // The next card that comes takes them away only once it is opened.
    pending = [tray("s-1", "approval", "And push the tag?")];
    act(() => fire("session:pending_choice", { session_id: "s-1" }));
    const next = await radio().findByRole("button", { name: /And push the tag\?/ });
    expect(stationsShown()).toBe(1);
    fireEvent.click(next, { detail: 1 });
    expect(stationsShown()).toBe(0);
  });

  it("takes no answer by the mouse from a card that has just opened, until the mouse has moved", async () => {
    pending = [tray("s-1", "choice", "Which slice next?")];
    renderRelay();
    await radio().findByRole("region", { name: "Driver of alpha" });
    fireEvent.click(radio().getByRole("tab", { name: "Cards 1" }));
    fireEvent.click(await radio().findByRole("button", { name: /Which slice next\?/ }), { detail: 1, clientX: 300, clientY: 400 });
    const yes = () => within(radio().getByRole("region", { name: /^Question from/ })).getByRole("button", { name: /Yes/ });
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
    pending = [question];
    renderRelay();
    await radio().findByRole("region", { name: "Driver of alpha" });
    fireEvent.click(radio().getByRole("tab", { name: "Cards 1" }));
    fireEvent.click(await radio().findByRole("button", { name: /Which slice next\?/ }), { detail: 1 });
    const card = () => within(radio().getByRole("region", { name: /^Question from/ }));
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
    pending = [question, approval];
    act(() => fire("session:pending_choice", { session_id: "s-drv" }));
    await radio().findByRole("tab", { name: "Cards 2" });
    refused();
    pending = [question];
    act(() => fire("session:pending_choice", { session_id: "s-drv" }));
    await radio().findByRole("tab", { name: "Cards 1" });
    refused();
    // The stations' read gives no answer, and says so above the panes.
    controllersFail = true;
    act(() => fire("session:created", { session_id: "s-1" }));
    await radio().findByText(/shown as they last stood/, undefined, { timeout: 4000 });
    refused();
    controllersFail = false;
    act(() => fire("session:created", { session_id: "s-1" }));
    await waitFor(() => expect(radio().queryByText(/shown as they last stood/)).toBeNull());
    refused();
    // What comes below the card moves nothing: the click is taken.
    pending = [question, { ...tray("s-drv", "choice", "And after that?"), asked_at: "2026-12-21T11:00:00Z" }];
    act(() => fire("session:pending_choice", { session_id: "s-drv" }));
    await radio().findByRole("tab", { name: "Cards 2" });
    fireEvent.click(card().getByRole("button", { name: /Yes/ }), { detail: 1 });
    await waitFor(() => expect(calls("send_user_response")).toHaveLength(1));
  });

  it("does not ask for the mouse at the second click of the double click that opened the card", async () => {
    pending = [tray("s-1", "choice", "Which slice next?")];
    renderRelay();
    await radio().findByRole("region", { name: "Driver of alpha" });
    fireEvent.click(radio().getByRole("tab", { name: "Cards 1" }));
    fireEvent.click(await radio().findByRole("button", { name: /Which slice next\?/ }), { detail: 1 });
    const card = within(radio().getByRole("region", { name: /^Question from/ }));
    fireEvent.click(card.getByRole("button", { name: /Yes/ }), { detail: 2 });
    expect(card.queryByText("Move the mouse first")).toBeNull();
    expect(calls("send_user_response")).toHaveLength(0);
  });

  it("takes an answer after the wheel has turned, but not after the run-out of an earlier turn", async () => {
    pending = [tray("s-1", "choice", "Which slice next?")];
    // The test's own time: on a busy machine more than a turn's 200 ms can pass
    // between two of its lines.
    const began = performance.now();
    let later = 0;
    const clock = vi.spyOn(performance, "now").mockImplementation(() => began + later);
    try {
      renderRelay();
      await radio().findByRole("region", { name: "Driver of alpha" });
      fireEvent.click(radio().getByRole("tab", { name: "Cards 1" }));
      fireEvent.click(await radio().findByRole("button", { name: /Which slice next\?/ }), { detail: 1 });
      const yes = within(radio().getByRole("region", { name: /^Question from/ })).getByRole("button", { name: /Yes/ });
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
      await radio().findByRole("region", { name: "Driver of alpha" });
      fireEvent.click(radio().getByRole("tab", { name: "Cards 2" }));
      const rows = (await radio().findAllByRole("button", { expanded: false })).filter((b) => b.matches(".rl-rcard"));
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
    pending = [tray("s-1", "approval", "Push the branch?")];
    // The open card's row stands 50 px down for each row above it.
    const seen = vi.spyOn(HTMLElement.prototype, "offsetTop", "get").mockImplementation(function (this: HTMLElement) {
      return 50 * [...(this.parentElement?.querySelectorAll(".rl-rcard") ?? [])].indexOf(this);
    });
    try {
      renderRelay();
      await radio().findByRole("region", { name: "Driver of alpha" });
      fireEvent.click(radio().getByRole("tab", { name: "Cards 1" }));
      const row = await radio().findByRole("button", { name: /Push the branch\?/ });
      fireEvent.click(row);
      const pane = row.parentElement!;
      pane.scrollTop = 7;
      pending = [{ ...tray("s-drv", "approval", "Stop the job?"), urgent_reason: "it overruns" }, ...pending];
      act(() => fire("session:pending_choice",{ session_id: "s-drv" }));
      await radio().findByRole("tab", { name: "Cards 2" });
      expect(pane.scrollTop).toBe(57);
    } finally {
      seen.mockRestore();
    }
  });

  it("has a last entry for what no open Driver directs, while there is any, and answers its cards there", async () => {
    pending = [tray("s-b", "choice", "Which colour?")];
    renderRelay();
    const none = within(await radio().findByRole("region", { name: "No Driver" }));
    expect(none.getByRole("button", { pressed: false })).toHaveTextContent(/^No Driver\s*what no open Driver directs$/);
    fireEvent.click(none.getByRole("button", { name: "Yours 1" }));
    expect(none.getByRole("button", { name: "1 open card" })).toBeInTheDocument();
    expect(none.getByRole("button", { pressed: true })).toHaveTextContent("No Driver session open for beta");
    // Standing says what the entry is, and its line not once more.
    expect(radio().getByText(/^Here stands what no Driver directed yet/)).toBeInTheDocument();
    expect(radio().getAllByText(/No Driver session open for beta/)).toHaveLength(1);
    expect(radio().getAllByRole("tab").map((t) => t.textContent)).toEqual(["Standing", "Cards 1", "Control"]);
    fireEvent.click(await radio().findByRole("button", { name: /Which colour\?/ }));
    fireEvent.click(within(await radio().findByRole("region", { name: /^Question from/ })).getByRole("button", { name: /Yes/ }));
    await waitFor(() => expect(calls("send_user_response").map(([, a]) => a)).toEqual([{ sessionId: "s-b", text: "", picks: [{ choice_id: "c-s-b", picked: "Yes" }] }]));
    fireEvent.click(radio().getByRole("button", { name: "Show the 2 stations" }));
    expect(radio().getByRole("region", { name: "No Driver" })).toBeInTheDocument();
    // A Driver instructs it. The entry goes and the radio waits for a selection.
    drivers = [{ session_id: "s-b", driver: "s-drv" }];
    act(() => fire("agent:messages:batch", [msg(1, "driver", "text", "x")]));
    await waitFor(() => expect(radio().queryByRole("region", { name: "No Driver" })).toBeNull(), { timeout: 4000 });
    expect(radio().queryByRole("alert")).toBeNull();
    expect(radio().getByText("Nothing is left without a Driver. Pick a station above.")).toBeInTheDocument();
    expect(radio().queryByRole("tab")).toBeNull();
    const alpha = within(radio().getByRole("region", { name: "Driver of alpha" }));
    fireEvent.click(alpha.getByRole("button", { pressed: false }));
    expect(alpha.getByRole("button", { pressed: true })).toBeInTheDocument();
  });

  it("keeps Docs reachable with only a settlement and leaves Yours at zero", async () => {
    cardless = true;
    takenDocs = ["s-1", "s-b"].map((session_id, id) => ({
      id, session_id, audit_id: id + 1, slug: session_id + "-draft", source_slug: "lead",
      source_session: "alpha", why: "sent", at: new Date().toISOString(), expires_at: new Date(Date.now() + 60000).toISOString(),
    }));
    renderRelay();
    const alpha = within(await radio().findByRole("region", { name: "Driver of alpha" }));
    fireEvent.click(await alpha.findByRole("button", { name: "Yours 0" }));
    fireEvent.click(await radio().findByRole("tab", { name: "Docs 0" }));
    fireEvent.click(await radio().findByRole("button", { name: "Taken off · 1" }));
    expect(radio().getByRole("button", { name: "Put it back: s-1-draft" })).toBeInTheDocument();
    expect(radio().queryByText("s-b-draft")).toBeNull();
  });

  it("says once how many documents wait where nothing else does", async () => {
    cardless = true;
    forYou = [forYouDoc(9, "s-1", "deploy-command"), forYouDoc(8, "s-drv", "a-draft")];
    renderRelay();
    const alpha = within(await radio().findByRole("region", { name: "Driver of alpha" }));
    fireEvent.click(await alpha.findByRole("button", { name: "Yours 2" }));
    const mine = within(radio().getByRole("region", { name: "Your move" }));
    expect(mine.getAllByText(/2 documents for you/)).toHaveLength(1);
    expect(mine.getByRole("button", { name: /^2 documents for you/ })).toBeInTheDocument();
    // With nothing there the line stays: it says so.
    forYou = [];
    act(() => fire("session:doc_changed", { session_id: "s-1", slug: "deploy-command" }));
    expect(await mine.findByText("Nothing here.")).toBeInTheDocument();
  });

  it("counts the documents for the user in Yours, says how many they are, and reads them in place", async () => {
    forYou = [forYouDoc(9, "s-1", "deploy-command"), forYouDoc(8, "s-drv", "a-draft"), forYouDoc(7, "s-b", "a-note")];
    renderRelay();
    const alpha = within(await radio().findByRole("region", { name: "Driver of alpha" }));
    fireEvent.click(await alpha.findByRole("button", { name: "Docs 2" }));
    expect(alpha.getByRole("button", { name: "Yours 4" })).toBeInTheDocument();
    expect(radio().getByRole("tab", { name: "Docs 2" })).toHaveAttribute("aria-selected", "true");
    expect(radio().queryByText("a-note")).toBeNull();
    // Standing says the parts of its count, and has one row that leads here.
    fireEvent.click(radio().getByRole("tab", { name: "Standing" }));
    const mine = within(radio().getByRole("region", { name: "Your move" }));
    expect(mine.getByRole("heading", { name: "Your move · 4" })).toBeInTheDocument();
    expect(mine.getByText("2 open cards · 2 documents for you")).toBeInTheDocument();
    expect(mine.queryByRole("button", { name: /a-draft/ })).toBeNull();
    fireEvent.click(mine.getByRole("button", { name: /^2 documents for you\s*Listed in Docs; the newest is deploy-command\.$/ }));
    expect(radio().getByRole("tab", { name: "Docs 2" })).toHaveAttribute("aria-selected", "true");
    fireEvent.click(await radio().findByRole("button", { name: /^deploy-command/ }));
    const open = () => within(radio().getByRole("region", { name: "deploy-command" }));
    expect(await open().findByText("the whole of deploy-command")).toBeInTheDocument();
    // Written again while it is read: said, and put in its place on a click.
    forYou = forYou.map((d) => (d.id === 9 ? { ...d, updated_at: "2026-12-21T13:00:00Z", body: "another text" } : d));
    act(() => fire("session:doc_changed", { session_id: "s-1", slug: "deploy-command" }));
    const again = await radio().findByRole("button", { name: "Read it again" });
    expect(open().getByText("the whole of deploy-command")).toBeInTheDocument();
    // Nobody has seen the new one here: Done is of what the page shows.
    const done = (slug: string) => radio().getByRole("button", { name: `Done: ${slug}` });
    expect(done("deploy-command")).toBeDisabled();
    expect(done("a-draft")).toBeEnabled();
    expect(open().getByRole("status")).toHaveTextContent("Done waits until you have read it again.");
    fireEvent.click(again);
    expect(await open().findByText("another text")).toBeInTheDocument();
    expect(radio().queryByRole("button", { name: "Read it again" })).toBeNull();
    expect(done("deploy-command")).toBeEnabled();
    // Done takes it off the list and the count, and is taken back there.
    fireEvent.click(radio().getByRole("button", { name: "Done: deploy-command" }));
    expect(await radio().findByRole("tab", { name: "Docs 1" })).toBeInTheDocument();
    expect(radio().getByText(/is marked done\./)).toBeInTheDocument();
    fireEvent.click(radio().getByRole("button", { name: "Not done" }));
    expect(await radio().findByRole("tab", { name: "Docs 2" })).toBeInTheDocument();
    expect(calls("set_action_item_done").map(([, a]) => a)).toEqual([
      { id: 9, done: true, read: "2026-12-21T13:00:00Z" },
      { id: 9, done: false },
    ]);
    // One of a session under no open Driver stands in the last entry.
    fireEvent.click(within(radio().getByRole("region", { name: "No Driver" })).getByRole("button", { name: "Yours 1" }));
    fireEvent.click(radio().getByRole("tab", { name: "Docs 1" }));
    expect(await radio().findByRole("button", { name: /^a-note/ })).toBeInTheDocument();
    expect(radio().queryByRole("button", { name: /^deploy-command/ })).toBeNull();
  });

  it("says with Done which revision was read: the open text's, or the row's", async () => {
    forYou = [forYouDoc(9, "s-1", "deploy-command"), forYouDoc(8, "s-1", "a-draft")];
    renderRelay();
    const alpha = within(await radio().findByRole("region", { name: "Driver of alpha" }));
    fireEvent.click(await alpha.findByRole("button", { name: "Docs 2" }));
    const done = (slug: string) => radio().getByRole("button", { name: `Done: ${slug}` });
    const asked = () => calls("set_action_item_done").map(([, a]) => a);
    // Both are written again, and the list has not heard of it.
    forYou = forYou.map((d) => ({ ...d, updated_at: "2026-12-21T13:00:00Z", body: `the new text of ${d.slug}` }));
    fireEvent.click(done("a-draft"));
    expect(await radio().findByText("Could not mark a-draft: it was written again since you read it")).toBeInTheDocument();
    expect(asked()).toEqual([{ id: 8, done: true, read: "2026-12-21T12:00:00Z" }]);
    // A text newer than the list that stands beside it.
    await waitFor(() => expect(done("deploy-command")).toBeEnabled());
    forYou = forYou.map((d) => (d.id === 9 ? { ...d, updated_at: "2026-12-21T14:00:00Z", body: "the newest" } : d));
    fireEvent.click(radio().getByRole("button", { name: /^deploy-command/ }));
    expect(await radio().findByText("the newest")).toBeInTheDocument();
    fireEvent.click(done("deploy-command"));
    expect(await radio().findByRole("tab", { name: "Docs 1" })).toBeInTheDocument();
    expect(asked()[1]).toEqual({ id: 9, done: true, read: "2026-12-21T14:00:00Z" });
  });

  /** Moves the mouse further than a hand that only clicks. */
  let mouseAt = 100;
  const moveMouse = () => {
    fireEvent.mouseMove(window, { clientX: 300, clientY: (mouseAt += 50) });
    fireEvent.mouseMove(window, { clientX: 300, clientY: (mouseAt += 50) });
  };
  const click = (el: HTMLElement, detail = 1) => fireEvent.click(el, { detail, clientX: 300, clientY: mouseAt });
  /** What a click of the mouse sets off after itself has run. */
  const settled = () => act(() => new Promise((r) => setTimeout(r)));

  it("marks no document done by a mouse that stood still while a row opened, closed or went", async () => {
    forYou = [forYouDoc(9, "s-1", "deploy-command"), forYouDoc(8, "s-1", "a-draft"), forYouDoc(7, "s-1", "a-note")];
    renderRelay();
    const alpha = within(await radio().findByRole("region", { name: "Driver of alpha" }));
    click(await alpha.findByRole("button", { name: "Docs 3" }));
    const doneOf = (slug: string) => radio().getByRole("button", { name: `Done: ${slug}` });
    const marked = () => calls("set_action_item_done").map(([, a]) => (a as { id: number }).id);
    moveMouse();
    // Opening one closes the other, and the rows go up under the mouse.
    click(radio().getByRole("button", { name: /^deploy-command/ }));
    await settled();
    // It looks as if it waits, before it is clicked.
    expect(doneOf("a-draft")).toHaveClass("rl-unaimed");
    click(doneOf("a-draft"));
    expect(radio().getByText("Move the mouse first")).toBeInTheDocument();
    expect(marked()).toEqual([]);
    // A row itself opens at any click.
    click(radio().getByRole("button", { name: /^a-draft/ }));
    expect(await radio().findByText("the whole of a-draft")).toBeInTheDocument();
    moveMouse();
    expect(radio().queryByText("Move the mouse first")).toBeNull();
    expect(doneOf("a-draft")).not.toHaveClass("rl-unaimed");
    click(doneOf("a-draft"));
    await waitFor(() => expect(marked()).toEqual([8]));
    // Its row is gone, and the next one's Done stands in its place.
    await radio().findByRole("tab", { name: "Docs 2" });
    await waitFor(() => expect(doneOf("a-note")).toBeEnabled());
    click(doneOf("a-note"));
    expect(marked()).toEqual([8]);
    // The keyboard's click is on what holds the focus.
    click(doneOf("a-note"), 0);
    await waitFor(() => expect(marked()).toEqual([8, 7]));
  });

  it("marks no document done by a mouse that stood still while another one's text came, or its rewrite was told", async () => {
    let come = () => {};
    docRead = new Promise((done) => (come = done));
    forYou = [forYouDoc(9, "s-1", "deploy-command"), forYouDoc(8, "s-1", "a-draft")];
    renderRelay();
    const alpha = within(await radio().findByRole("region", { name: "Driver of alpha" }));
    click(await alpha.findByRole("button", { name: "Docs 2" }));
    const done = () => radio().getByRole("button", { name: "Done: a-draft" });
    click(radio().getByRole("button", { name: /^deploy-command/ }));
    await settled();
    moveMouse();
    expect(done()).not.toHaveClass("rl-unaimed");
    // Open, with no text yet: nobody can have read it.
    const its = () => radio().getByRole("button", { name: "Done: deploy-command" });
    expect(its()).toBeDisabled();
    come();
    expect(await radio().findByText("the whole of deploy-command")).toBeInTheDocument();
    expect(its()).toBeEnabled();
    click(done());
    expect(calls("set_action_item_done")).toEqual([]);
    moveMouse();
    forYou = [{ ...forYouDoc(9, "s-1", "deploy-command"), updated_at: "2026-12-21T23:00:00Z" }, forYou[1]!];
    act(() => fire("session:doc_changed", { session_id: "s-1", slug: "deploy-command" }));
    await radio().findByRole("button", { name: "Read it again" });
    click(done());
    expect(calls("set_action_item_done")).toEqual([]);
    moveMouse();
    click(done());
    await waitFor(() => expect(calls("set_action_item_done")).toHaveLength(1));
  });

  it("pauses no session by the click that opened its row", async () => {
    renderRelay();
    await radio().findByRole("region", { name: "Driver of alpha" });
    click(radio().getByRole("tab", { name: "Control" }));
    const under = within(await radio().findByRole("region", { name: "Sessions here" }));
    moveMouse();
    const row = under.getByRole("button", { name: /fix the parser #7/ });
    click(row);
    const pause = () => under.getByRole("button", { name: "Pause" });
    click(pause());
    expect(under.getByText("Move the mouse first")).toBeInTheDocument();
    // Closing it moves what stands above, the Driver's own Pause with it.
    click(row);
    await settled();
    click(radio().getByRole("button", { name: "Pause" }));
    expect(calls("cancel_session_turn")).toHaveLength(0);
    click(row);
    moveMouse();
    click(pause());
    await waitFor(() => expect(calls("cancel_session_turn")).toEqual([["cancel_session_turn", { sessionId: "s-1" }]]));
  });

  it("takes no still click on Done or Pause once what stands above the panes has changed", async () => {
    laidOut();
    forYou = [forYouDoc(9, "s-1", "deploy-command")];
    renderRelay();
    const alpha = within(await radio().findByRole("region", { name: "Driver of alpha" }));
    const headChanges = async (fails: boolean) => {
      controllersFail = fails;
      act(() => fire("session:created", { session_id: "s-1" }));
      await waitFor(() => expect(radio().queryAllByText(/shown as they last stood/)).toHaveLength(fails ? 1 : 0), { timeout: 4000 });
    };
    click(await alpha.findByRole("button", { name: "Docs 1" }));
    await settled();
    moveMouse();
    const done = () => radio().getByRole("button", { name: "Done: deploy-command" });
    expect(done()).not.toHaveClass("rl-unaimed");
    await headChanges(true);
    click(done());
    await settled();
    expect(calls("set_action_item_done")).toHaveLength(0);
    click(radio().getByRole("tab", { name: "Control" }));
    await settled();
    moveMouse();
    await headChanges(false);
    click(radio().getByRole("button", { name: "Pause" }));
    expect(calls("cancel_session_turn")).toHaveLength(0);
  }, 10_000);

  it("takes no still click on Pause once another station's words have changed, which wrap", async () => {
    laidOut();
    created = [session("s-new", "gamma driver", "x")];
    controllers = [...controllers, { session_id: "s-new", slugs: ["driver"], last: [] }];
    projectOfNew = Promise.resolve({ project: "gamma", provenance: "explicit" });
    renderRelay();
    const gamma = await radio().findByRole("region", { name: "Driver of gamma" });
    click(radio().getByRole("tab", { name: "Control" }));
    await settled();
    moveMouse();
    const pause = () => radio().getByRole("button", { name: "Pause" });
    expect(pause()).not.toHaveClass("rl-unaimed");
    halts = [{ session_id: "s-new", declared_by: "driver", reason: "Pick one.", declared_at: "2026-12-21T10:00:00Z", wake_at: null }];
    act(() => fire("session:awaiting_user", { session_id: "s-new", agent: "driver", reason: "Pick one." }));
    await waitFor(() => expect(gamma).toHaveTextContent(/halted — your move/));
    click(pause());
    expect(calls("cancel_session_turn")).toHaveLength(0);
  });

  it.each<[string, (grow: (px: number) => void) => void, RegExp]>([
    [
      // Two of one project are named by their titles.
      "another station has another name",
      () => {
        created = [session("s-new", "gamma driver with a name that wraps", "x")];
        fire("session:created", { session_id: "s-new" });
      },
      /a name that wraps/,
    ],
    [
      "the tuned station halts",
      () => {
        halts = [{ session_id: "s-drv", declared_by: "driver", reason: "Pick one.", declared_at: "2026-12-21T10:00:00Z", wake_at: null }];
        fire("session:awaiting_user", { session_id: "s-drv" });
      },
      /halted — your move/,
    ],
    [
      "another station's line is older",
      () => {
        controllers = [controllers[0], { session_id: "s-new", slugs: ["driver"], last: [{ ...msg(5, "driver", "text", "Two builds are green."), session_id: "s-new", created_at: "2026-12-20T10:00:00Z" }] }];
        fire("session:created", { session_id: "s-new" });
      },
      /last said Dec 20|last said \d+[dh] ago/,
    ],
    ["it grew by itself", (grow) => grow(17), /gamma/],
  ])("takes no still click on Pause once %s, above the panes", async (_, change, says) => {
    const { grow } = laidOut();
    created = [session("s-new", "gamma driver", "x")];
    controllers = [...controllers, { session_id: "s-new", slugs: ["driver"], last: [{ ...msg(5, "driver", "text", "Two builds are green."), session_id: "s-new", created_at: new Date().toISOString() }] }];
    projectOfNew = Promise.resolve({ project: "alpha", provenance: "explicit" });
    renderRelay();
    await waitFor(() => expect(radio().getAllByRole("region", { name: "Driver of alpha" })).toHaveLength(2));
    click(radio().getByRole("tab", { name: "Control" }));
    await settled();
    moveMouse();
    const pause = () => radio().getByRole("button", { name: "Pause" });
    expect(pause()).not.toHaveClass("rl-unaimed");
    if (says.source !== "gamma") expect(radio().getByLabelText("Standing lines")).not.toHaveTextContent(says);
    act(() => {
      change(grow);
    });
    await waitFor(() => expect(radio().getByLabelText("Standing lines")).toHaveTextContent(says));
    click(pause());
    expect(calls("cancel_session_turn")).toHaveLength(0);
    // The mouse that has moved is taken at its word again.
    moveMouse();
    click(pause());
    await waitFor(() => expect(calls("cancel_session_turn")).toHaveLength(1));
  });

  /** The stations' pane is `room` px high; each station 100, or 150 with
   *  "tall" in its title. */
  const stationsIn = (room: number) =>
    vi.spyOn(HTMLElement.prototype, "getBoundingClientRect").mockImplementation(function (this: HTMLElement) {
      const pane = this.closest(".rl-standing");
      const all = [...(pane?.querySelectorAll(".rl-station") ?? [])];
      const high = (el: Element) => (/tall/.test(el.textContent!) ? 150 : 100);
      const nth = all.indexOf(this);
      const top = nth < 0 ? 0 : all.slice(0, nth).reduce((sum, el) => sum + high(el), 0) - pane!.scrollTop;
      const height = nth < 0 ? room : high(this);
      return { top, bottom: top + height, height } as DOMRect;
    });

  it("keeps the tuned station in view when a taller one takes the place above it", async () => {
    const box = stationsIn(200);
    try {
      created = [session("s-new", "a driver", "x"), session("s-c", "tall driver", "x")];
      controllers = [...controllers, ...["s-new", "s-c"].map((session_id) => ({ session_id, slugs: ["driver"], last: [] }))];
      projectOfNew = Promise.resolve({ project: "alpha", provenance: "explicit" });
      renderRelay();
      const stations = () => radio().getAllByRole("region", { name: "Driver of alpha" });
      await waitFor(() => expect(stations()).toHaveLength(3));
      const pane = radio().getByLabelText("Standing lines");
      fireEvent.click(within(stations()[1]!).getByRole("button", { name: /alpha driver/ }));
      expect(stations()[1]).toHaveClass("rl-tunedst");
      expect(pane.scrollTop).toBe(0);
      // The two others change places: the tuned one is the second still.
      created = [session("s-new", "z driver", "x"), session("s-c", "a tall driver", "x")];
      act(() => fire("session:created", { session_id: "s-new" }));
      await waitFor(() => expect(stations()[0]).toHaveTextContent(/a tall driver/));
      expect(stations()[1]).toHaveClass("rl-tunedst");
      expect(pane.scrollTop).toBe(50);
    } finally {
      box.mockRestore();
    }
  });

  it("keeps the tuned station in view when the stations change places, their number the same", async () => {
    const box = stationsIn(150);
    try {
      created = [session("s-new", "night driver", "x")];
      controllers = [...controllers, { session_id: "s-new", slugs: ["driver"], last: [] }];
      projectOfNew = Promise.resolve({ project: "alpha", provenance: "explicit" });
      renderRelay();
      const stations = () => radio().getAllByRole("region", { name: "Driver of alpha" });
      await waitFor(() => expect(stations()).toHaveLength(2));
      const pane = radio().getByLabelText("Standing lines");
      fireEvent.click(within(stations()[0]!).getByRole("button", { name: /alpha driver/ }));
      expect(stations()[0]).toHaveClass("rl-tunedst");
      expect(pane.scrollTop).toBe(0);
      // Its new title stands before the tuned one's.
      created = [session("s-new", "a night driver", "x")];
      act(() => fire("session:created", { session_id: "s-new" }));
      await waitFor(() => expect(stations()[1]).toHaveClass("rl-tunedst"));
      expect(pane.scrollTop).toBe(50);
    } finally {
      box.mockRestore();
    }
  });

  it("shows a session whose controls open from its name on", async () => {
    // Its row stands 900 px down the pane.
    const box = vi.spyOn(HTMLElement.prototype, "getBoundingClientRect").mockImplementation(function (this: HTMLElement) {
      const pane = this.closest(".rl-rscroll");
      return { top: this.matches(".rl-rcard") ? 1000 - (pane?.scrollTop ?? 0) : 100 } as DOMRect;
    });
    try {
      renderRelay();
      await radio().findByRole("region", { name: "Driver of alpha" });
      fireEvent.click(radio().getByRole("tab", { name: "Control" }));
      const row = await radio().findByRole("button", { name: /fix the parser #7/, expanded: false });
      fireEvent.click(row);
      expect(row.closest(".rl-rscroll")!.scrollTop).toBe(900);
    } finally {
      box.mockRestore();
    }
  });

  describe("a session that is not the user's move, read in place", () => {
    const wordsIn = (own: string, driver: string) => ({
      own: [{ ...msg(20, "hands", "text", own), session_id: "s-b" }],
      driver: { text: driver, at: "2026-12-21T10:30:00Z" },
    });
    const doc = (slug: string, updated_at: string) => ({ id: slug.length, session_id: "s-b", slug, phase: null, kind: null, body: `the text of ${slug}`, created_at: updated_at, updated_at });
    const openRow = async () => {
      drivers = [{ session_id: "s-b", driver: "s-drv" }];
      const router = renderRelay();
      const alpha = within(await radio().findByRole("region", { name: "Driver of alpha" }));
      fireEvent.click(alpha.getByRole("button", { name: "Watching 1" }));
      fireEvent.click(await radio().findByRole("button", { name: /beta chore/, expanded: false }));
      return router;
    };

    it("shows what it does, its last words, its Driver's to it and its documents, whole", async () => {
      runtime = [{ session_id: "s-b", activity: "busy", slot0_busy: true, slot1_busy: false, busy_slots: [], pause_detail: null, slot0_health: null, slot1_health: null, attention: null }];
      lastWords = wordsIn("First line.\n\nAnd **all** of the rest.", "Do the chore.\n\nThen report.");
      // The version its last rewrite put away is newer than the plan, and no document of its own.
      workerDocs = [doc("plan", "2026-12-21T09:00:00Z"), doc("apply@1", "2026-12-21T10:00:00Z"), doc("apply", "2026-12-21T11:00:00Z")];
      const router = await openRow();
      const own = within(await radio().findByRole("region", { name: "Its last words" }));
      expect(own.getByText("all").closest("p")).toHaveTextContent("And all of the rest.");
      // Signed with no model, which can have changed since.
      expect(await own.findByText(/^HANDS ·/)).not.toHaveTextContent("Model C");
      expect(within(radio().getByRole("region", { name: "Its Driver's last words to it" })).getByText("Then report.")).toBeInTheDocument();
      expect(await radio().findByText("Working")).toBeInTheDocument();
      const docsOfIt = within(await radio().findByRole("region", { name: "Its documents" }));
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
      expect(radio().getByRole("link", { name: "Open the session" })).toHaveAttribute("href", "/relay/sessions/s-b");
      // Nothing is sent from here, and he is still at the station.
      expect(radio().queryByRole("textbox", { name: /beta chore/ })).toBeNull();
      expect(router.state.location.pathname).toBe("/relay");
    });

    it("shows its Driver's new instruction as it comes", async () => {
      lastWords = wordsIn("The parser is done.", "Do the parser.");
      await openRow();
      expect(await radio().findByText("Do the parser.")).toBeInTheDocument();
      lastWords = wordsIn("The parser is done.", "Now the printer.");
      act(() => fire("agent:messages:batch", [{ ...msg(30, "user", "system_notice", "Delegated message from driver of s-drv:\nNow the printer."), session_id: "s-b" }]));
      expect(await radio().findByText("Now the printer.")).toBeInTheDocument();
    });

    it("stays open with its document when its move changes, and says its halt once", async () => {
      lastWords = wordsIn("Waiting for the build.", "Go on.");
      workerDocs = [doc("plan", "2026-12-21T09:00:00Z")];
      await openRow();
      fireEvent.click(await radio().findByRole("button", { name: /^plan/ }));
      const reason = "The build runs; it wakes me.";
      halts = [{ session_id: "s-b", declared_by: "hands", reason, declared_at: "2026-12-21T11:00:00Z", wake_at: new Date(Date.now() + 3_600_000).toISOString(), at_rest: false, driver: null }];
      const call = { ...haltCall(21, reason, { at: "2026-12-21T11:00:00Z" }), author: "hands", session_id: "s-b" };
      lastWords = { own: [...(lastWords as { own: unknown[] }).own, call], driver: null };
      act(() => fire("session:awaiting_user", { session_id: "s-b", agent: "hands", reason }));
      act(() => fire("agent:messages:batch", [call]));
      const parked = within(await radio().findByRole("region", { name: "Parked" }));
      await waitFor(() => expect(parked.getByRole("button", { name: /beta chore/ })).toHaveAttribute("aria-expanded", "true"));
      expect(parked.getByText("the text of plan")).toBeInTheDocument();
      expect(parked.getAllByText(reason)).toHaveLength(1);
      expect(await parked.findByText(/^Not running · halted, its wake set for .+$/)).toBeInTheDocument();
      // It halts for him: open still, with the box to answer it, and its words
      // are those of the halt before, which has ended.
      halts = [{ ...(halts[0] as object), reason: "Which one?", wake_at: null }];
      act(() => fire("session:awaiting_user", { session_id: "s-b", agent: "hands", reason: "Which one?" }));
      const mine = within(await radio().findByRole("region", { name: "Your move" }));
      expect(await mine.findByRole("textbox", { name: "Message beta chore" })).toBeInTheDocument();
      expect(mine.getByRole("button", { name: /beta chore/ })).toHaveAttribute("aria-expanded", "true");
      expect(mine.getByText("the text of plan")).toBeInTheDocument();
      expect(within(mine.getByRole("region", { name: "Its last words" })).getByText(reason)).toBeInTheDocument();
      expect(mine.getByText("Halted — your move · not running")).toBeInTheDocument();
    });

    it("says who paused it beside its halt, and nothing of a ring that stopped by itself", async () => {
      useActivityStore.setState({ bySession: { "s-b": "paused" } });
      runtime = [{ session_id: "s-b", activity: "paused", slot0_busy: false, slot1_busy: false, busy_slots: [], pause_detail: "at_rest", slot0_health: null, slot1_health: null, attention: null }];
      halts = [{ session_id: "s-b", declared_by: "system", reason: "a full lap of passes", declared_at: "2026-12-21T11:00:00Z", wake_at: null, at_rest: true, driver: { session: "s-drv", slug: "driver", held: false, cannot_be_woken: null } }];
      drivers = [{ session_id: "s-b", driver: "s-drv" }];
      renderRelay();
      const alpha = within(await radio().findByRole("region", { name: "Driver of alpha" }));
      fireEvent.click(await alpha.findByRole("button", { name: "Parked 1" }));
      fireEvent.click(await radio().findByRole("button", { name: /beta chore/, expanded: false }));
      expect(await radio().findByText(/^Paused by you since .+ · at rest · its Driver's move$/)).toBeInTheDocument();
      expect(radio().getByRole("region", { name: "Its halt" })).toHaveTextContent(/^Since /);
      expect(radio().queryByText(/full lap/)).toBeNull();
    });

    it.each([
      ["without a runtime", [], "At rest · its Driver's move · not running"],
      ["with one", [{ session_id: "s-b", activity: "idle", slot0_busy: false, slot1_busy: false, busy_slots: [], pause_detail: null, slot0_health: null, slot1_health: null, attention: null }], "At rest · its Driver's move"],
    ])("says once that a session is at rest under its Driver, %s", async (_, runs, line) => {
      runtime = runs;
      halts = [{ session_id: "s-b", declared_by: "system", reason: "a full lap of passes", declared_at: "2026-12-21T11:00:00Z", wake_at: null, at_rest: true, driver: { session: "s-drv", slug: "driver", held: false, cannot_be_woken: null } }];
      drivers = [{ session_id: "s-b", driver: "s-drv" }];
      renderRelay();
      const alpha = within(await radio().findByRole("region", { name: "Driver of alpha" }));
      fireEvent.click(await alpha.findByRole("button", { name: "Parked 1" }));
      fireEvent.click(await radio().findByRole("button", { name: /beta chore/, expanded: false }));
      expect(await radio().findByText(line)).toBeInTheDocument();
      expect(radio().getByRole("region", { name: "Its halt" })).toHaveTextContent(/^Since /);
    });

    it("counts its open card, and beside it only names the halt that is its Driver's", async () => {
      await openRow();
      expect(await radio().findByText("Not running · a message starts it")).toBeInTheDocument();
      pending = [...pending, tray("s-b", "choice", "Which colour?")];
      halts = [{ session_id: "s-b", declared_by: "hands", reason: "Waits for the colour.", declared_at: "2026-12-21T11:00:00Z", wake_at: null, at_rest: false, driver: { session: "s-drv", slug: "driver", held: false, cannot_be_woken: null } }];
      act(() => fire("session:pending_choice", { session_id: "s-b" }));
      act(() => fire("session:awaiting_user", { session_id: "s-b", agent: "hands", reason: "Waits for the colour." }));
      expect(await radio().findByText("Your move · 1 question · halted; not running")).toBeInTheDocument();
      expect(radio().getByRole("region", { name: "Its halt" })).toHaveTextContent("Waits for the colour.");
    });

    it("tells the two sessions of an opened item apart without repeating the row's title", async () => {
      cardless = true;
      created = [session("s-2", "review the parser #7", "reading the diff")];
      renderRelay();
      const alpha = within(await radio().findByRole("region", { name: "Driver of alpha" }));
      fireEvent.click(await alpha.findByRole("button", { name: /^Watching [1-9]/ }));
      fireEvent.click(await radio().findByRole("button", { name: /^fix the parser #7/, expanded: false }));
      const watching = within(radio().getByRole("region", { name: "Watching" }));
      expect(watching.getAllByRole("heading", { level: 4 }).map((h) => h.textContent)).toEqual([
        "Session 1",
        "Session 2 · review the parser #7",
      ]);
      expect(watching.getAllByText(/fix the parser #7/)).toHaveLength(1);
    });

    it("names the other session of an item on his move, and says that a task leads to its page", async () => {
      created = [session("s-2", "review the parser #7", "reading the diff")];
      tasks = [{ id: 30, number: 3, title: "sort the shelf", status: "running", hold: false, archived_at: null, run: { sight: "working", asking: null, last_line: "sorting" } }];
      const router = renderRelay();
      const alpha = within(await radio().findByRole("region", { name: "Driver of alpha" }));
      fireEvent.click(await alpha.findByRole("button", { name: "Watching 1" }));
      const mine = within(await radio().findByRole("region", { name: "Your move" }));
      const other = await mine.findByRole("button", { name: "Not your move, on the same work item (#7) review the parser #7 reading the diff" });
      fireEvent.click(other);
      expect(await mine.findByText("Nothing said in it yet.")).toBeInTheDocument();
      const task = within(radio().getByRole("region", { name: "Watching" })).getByRole("button", { name: "sort the shelf sorting" });
      expect(task).toHaveClass("rl-opens");
      fireEvent.click(task);
      expect(router.state.location.pathname).toBe("/relay/tasks/alpha/30");
    });
  });

  it("shows a document that opens from its row on, once its text stands there", async () => {
    forYou = [forYouDoc(9, "s-1", "deploy-command"), forYouDoc(8, "s-1", "a-draft")];
    // The second row stands 900 px down; there is nothing to scroll to it by
    // before the text under it is drawn.
    const box = vi.spyOn(HTMLElement.prototype, "getBoundingClientRect").mockImplementation(function (this: HTMLElement) {
      const pane = this.closest(".rl-rscroll");
      const at = [...(pane?.querySelectorAll(".rl-foryou > li") ?? [])].indexOf(this);
      return { top: at < 0 ? 100 : 100 + 900 * at - (pane?.scrollTop ?? 0) } as DOMRect;
    });
    const top = Object.getOwnPropertyDescriptor(Element.prototype, "scrollTop")!;
    const seen = vi.spyOn(HTMLElement.prototype, "scrollTop", "set").mockImplementation(function (this: HTMLElement, y: number) {
      if (this.textContent!.includes("Reading the document…")) return;
      top.set!.call(this, y);
    });
    try {
      renderRelay();
      const alpha = within(await radio().findByRole("region", { name: "Driver of alpha" }));
      fireEvent.click(await alpha.findByRole("button", { name: "Docs 2" }));
      fireEvent.click(await radio().findByRole("button", { name: /^a-draft/ }));
      const text = await radio().findByText("the whole of a-draft");
      expect(text.closest(".rl-rscroll")!.scrollTop).toBe(900);
    } finally {
      seen.mockRestore();
      box.mockRestore();
    }
  });

  it("names what is critical first, there and on the Desk, each with the way to it", async () => {
    pending = [{ ...tray("s-1", "approval", "Stop the job?"), urgent_reason: "it overruns" }];
    stuck = [{ session_id: "s-drv", kind: "provider_limit", why: "provider limit until later" }];
    runtime = [{ session_id: "s-b", activity: "idle", slot0_busy: false, slot1_busy: false, busy_slots: [], pause_detail: null, slot0_health: "dead", slot1_health: null, attention: null }];
    renderRelay();
    const strip = within(await radio().findByRole("region", { name: "Critical" }));
    const limit = "at its provider's limit, and bot-hq no longer resumes it by itself";
    const head = await strip.findByRole("button", { name: `3 critical ${limit} — alpha driver` });
    // The list opens on the user's click only, and a step out of it closes it.
    expect(strip.queryByRole("listitem")).toBeNull();
    fireEvent.click(head);
    expect(strip.getAllByRole("listitem").map((li) => li.textContent)).toEqual([
      `alpha driver: ${limit}Open its chat`,
      "fix the parser #7: urgent approval: it overrunsOpen the card",
      "beta chore: a participant stopped after errorsOpen the session",
    ]);
    expect(strip.getByRole("link", { name: "Open the session" })).toHaveAttribute("href", "/relay/sessions/s-b");
    expect(within(screen.getByRole("main")).getByRole("status")).toHaveTextContent(`3 critical — ${limit} — alpha driver`);
    fireEvent.click(strip.getByRole("button", { name: "Open the card" }));
    expect(strip.queryByRole("listitem")).toBeNull();
    expect(await radio().findByRole("region", { name: /approval from/i })).toBeInTheDocument();
    fireEvent.click(head);
    fireEvent.click(strip.getByRole("button", { name: "Open its chat" }));
    expect(radio().getByRole("tab", { name: "Chat" })).toHaveAttribute("aria-selected", "true");
    fireEvent.click(head);
    fireEvent.keyDown(head, { key: "Escape" });
    expect(strip.queryByRole("listitem")).toBeNull();
  });

  it("never opens the critical list by itself: one that emptied is closed for the next row", () => {
    const row = { key: "d", title: "a Driver", what: "at its provider's limit", counted: true, step: null, of: ["d"] };
    const strip = (rows: (typeof row)[]) => <CriticalStrip critical={{ rows, unread: [], pending: false }} onGo={() => {}} />;
    const { rerender } = render(strip([row]));
    fireEvent.click(screen.getByRole("button"));
    expect(screen.getByRole("listitem")).toBeInTheDocument();
    rerender(strip([]));
    rerender(strip([row]));
    expect(screen.queryByRole("listitem")).toBeNull();
  });

  it("keeps its critical line while nothing is, and says when a read behind it gave no answer", async () => {
    renderRelay();
    const strip = () => within(radio().getByRole("region", { name: "Critical" }));
    expect(await strip().findByRole("button", { name: "Nothing critical" })).toBeDisabled();
    cleanup();
    stuckFail = true;
    renderRelay();
    fireEvent.click(await strip().findByRole("button", { name: "Not everything could be read" }, { timeout: 4000 }));
    expect(strip().getByRole("alert")).toHaveTextContent(
      "Could not be read: which Driver can go on. Something critical may be missing here.",
    );
  });

  it("counts no failing session as undriven while it cannot be read who directs it, and says so", async () => {
    const failing = [{ agent: "hands", since: "2026-12-21T09:00:00Z", on: "other", line: "it broke", account: "claude ~/.claude", row: null }];
    runtime = [{ session_id: "s-b", activity: "idle", slot0_busy: false, slot1_busy: false, busy_slots: [], slot0_health: null, slot1_health: null, attention: null, failing }];
    drivers = [];
    renderRelay();
    const strip = () => within(radio().getByRole("region", { name: "Critical" }));
    expect(await strip().findByRole("button", { name: /^1 critical its turns fail since .* — beta chore$/ })).toBeInTheDocument();
    // A later read that fails leaves the old answer, which counts no more.
    driversFail = true;
    act(() => fire("agent:messages:batch", [msg(10, "driver", "text", "a line")]));
    const unsure = { name: /^1 to look at · not everything could be read/ };
    expect(await strip().findByRole("button", unsure, { timeout: 4000 })).toBeInTheDocument();
    cleanup();
    renderRelay();
    fireEvent.click(await strip().findByRole("button", unsure, { timeout: 4000 }));
    expect(strip().getByRole("alert")).toHaveTextContent("Could not be read: which Driver directs each session.");
  });

  it("draws no Docs where there are none, and says when they could not be read", async () => {
    renderRelay();
    await radio().findByRole("region", { name: "Driver of alpha" });
    await waitFor(() => expect(calls("list_action_items").length).toBeGreaterThan(0));
    expect(radio().queryByRole("tab", { name: /^Docs/ })).toBeNull();
    expect(radio().queryByRole("button", { name: /^Docs/ })).toBeNull();
    cleanup();
    forYouFail = true;
    renderRelay();
    fireEvent.click(await radio().findByRole("tab", { name: "Docs" }, { timeout: 4000 }));
    expect(radio().getByRole("alert")).toHaveTextContent("Could not read the FOR YOU documents.");
    fireEvent.click(radio().getByRole("tab", { name: "Standing" }));
    const words = "2 open cards · the documents for you could not be read";
    expect(radio().getByRole("alert")).toHaveTextContent(words);
    expect(radio().getAllByRole("button", { name: /^Yours / })[0]).toHaveAttribute("title", words);
  });

  it.each([true, false])("never substitutes another station when the tuned Driver disappears (manual %s)", async (manual) => {
    const beta = { session_id: "s-b", slugs: ["driver"], last: [] };
    controllers.push(beta);
    renderRelay();
    await radio().findByLabelText("Message this Driver");
    if (manual) fireEvent.click(radio().getByRole("button", { name: /^beta/ }));
    const old = manual ? "beta" : "alpha";
    fireEvent.change(radio().getByLabelText("Message this Driver"), { target: { value: "keep it here" } });
    const both = controllers;
    controllers = manual ? controllers.slice(0, 1) : [beta];
    act(() => fire("session:participant_changed", { session_id: manual ? "s-b" : "s-drv", agent: "driver" }));
    await waitFor(() => expect(radio().queryByRole("region", { name: "Driver of " + old })).toBeNull());
    expect(radio().queryByLabelText("Message this Driver")).toBeNull();
    expect(radio().getByRole("alert")).toHaveTextContent(old);
    controllers = both;
    act(() => fire("session:participant_changed", { session_id: manual ? "s-b" : "s-drv", agent: "driver" }));
    await radio().findByRole("region", { name: "Driver of " + old });
    expect(radio().queryByLabelText("Message this Driver")).toBeNull();
    fireEvent.click(radio().getByRole("button", { name: manual ? /^alpha/ : /^beta/ }));
    expect(radio().getByLabelText("Message this Driver")).toHaveValue("");
    expect(calls("broadcast_message")).toHaveLength(0);
  });

  it("drops a station when its session leaves the Drivers, without a reload", async () => {
    renderRelay();
    await radio().findByRole("region", { name: "Driver of alpha" });
    await waitFor(() => expect(handlers.has("session:participant_changed")).toBe(true));
    controllers = [];
    act(() => fire("session:participant_changed", { session_id: "s-drv", agent: "driver" }));
    expect(await radio().findByText("No Driver session open.")).toBeInTheDocument();
    expect(radio().queryByRole("region", { name: "Driver of alpha" })).toBeNull();
  });

  it("shows no station from a failed Driver read", async () => {
    controllersFail = true;
    renderRelay();
    expect(
      await radio().findByText(/the stations are not shown/, {}, { timeout: 4000 }),
    ).toBeInTheDocument();
    expect(radio().queryByRole("region", { name: /Driver/ })).toBeNull();
    // What could be read of the critical list stays, and what could not is said.
    const strip = within(radio().getByRole("region", { name: "Critical" }));
    fireEvent.click(strip.getByRole("button", { name: "Not everything could be read" }));
    expect(strip.getByRole("alert")).toHaveTextContent("Could not be read: the Driver sessions.");
  });
});

const doc = (slug: string, body: string) => ({
  id: slug.length,
  session_id: "s-drv",
  slug,
  body,
  created_at: "2026-12-21T09:00:00Z",
  updated_at: "2026-12-21T09:30:00Z",
  phase: null,
  kind: null,
});
const paused = () => [
  { session_id: "s-drv", activity: "paused", pause_detail: "at_rest", slot0_busy: false, slot1_busy: false, busy_slots: [], slot0_health: null, slot1_health: null, attention: null },
];

describe("the radio's Log and Control", () => {
  it("reads just the log for the selected station even with identical list revisions", async () => {
    controllers.push({ session_id: "s-b", slugs: ["driver"], last: [] });
    docs = [doc("driver-log", "first"), doc("plan", "never open")];
    workerDocs = [{ ...doc("driver-log", "other"), session_id: "s-b" }];
    renderRelay();
    const beta = await radio().findByRole("region", { name: "Driver of beta" });
    fireEvent.click(radio().getByRole("tab", { name: "Log" }));
    await radio().findByText("first");
    fireEvent.click(within(beta).getByRole("button", { name: /^beta/ }));
    fireEvent.click(radio().getByRole("tab", { name: "Log" }));
    expect(radio().queryByText("first")).toBeNull();
    await radio().findByText("other");
    expect(mockInvoke.mock.calls.filter(([cmd]) => cmd === "session_doc_read")).toEqual([
      ["session_doc_read", { sessionId: "s-drv", slug: "driver-log" }],
      ["session_doc_read", { sessionId: "s-b", slug: "driver-log" }],
    ]);
  });

  it("shows the Driver's driver-log document with its Markdown drawn, and no other document", async () => {
    docs = [doc("driver-log", "## Day 2\n- 02:10 **started** slice 2\n- 02:20 plan written"), doc("plan", "not the log")];
    renderRelay();
    await radio().findByRole("region", { name: "Driver of alpha" });
    fireEvent.click(radio().getByRole("tab", { name: "Log" }));
    const log = await radio().findByRole("region", { name: "driver-log" });
    expect(within(log).getByRole("heading", { name: "Day 2" })).toBeInTheDocument();
    expect(within(log).getAllByRole("listitem")[0]).toHaveTextContent(/^02:10 started slice 2$/);
    expect(radio().queryByText("not the log")).not.toBeInTheDocument();
    // How old it is stands outside of what scrolls.
    const age = radio().getByText(/^Last written/);
    expect(age).toHaveTextContent(/^Last written .*ago$/);
    expect(age.closest(".rl-rscroll")).toBeNull();
  });

  it("draws only the newest part of a very long log, with the way to all of it", async () => {
    docs = [doc("driver-log", `the first entry\n\n${"a line of an entry\n\n".repeat(4000)}the last entry`)];
    renderRelay();
    await radio().findByRole("region", { name: "Driver of alpha" });
    fireEvent.click(radio().getByRole("tab", { name: "Log" }));
    const log = within(await radio().findByRole("region", { name: "driver-log" }));
    expect(log.getByText("the last entry")).toBeInTheDocument();
    expect(log.queryByText("the first entry")).toBeNull();
    expect(log.getByRole("link", { name: "the whole document" })).toHaveAttribute(
      "href",
      "/relay/sessions/s-drv?doc=driver-log",
    );
  });

  it("says a Driver keeps no log rather than drawing an empty one", async () => {
    renderRelay();
    await radio().findByRole("region", { name: "Driver of alpha" });
    fireEvent.click(radio().getByRole("tab", { name: "Log" }));
    expect(await radio().findByText(/This Driver keeps no/)).toBeInTheDocument();
  });

  it("pauses with the classic Stop and resumes with the classic Resume", async () => {
    renderRelay();
    await radio().findByRole("region", { name: "Driver of alpha" });
    fireEvent.click(radio().getByRole("tab", { name: "Control" }));
    fireEvent.click(await radio().findByRole("button", { name: "Pause" }));
    await waitFor(() => expect(calls("cancel_session_turn")).toEqual([["cancel_session_turn", { sessionId: "s-drv" }]]));
    expect(calls("resume_session")).toHaveLength(0);
  });

  it("offers Resume on a paused Driver", async () => {
    runtime = paused();
    renderRelay();
    await radio().findByRole("region", { name: "Driver of alpha" });
    fireEvent.click(radio().getByRole("tab", { name: "Control" }));
    fireEvent.click(await radio().findByRole("button", { name: "Resume" }));
    await waitFor(() => expect(calls("resume_session")).toEqual([["resume_session", { sessionId: "s-drv" }]]));
    expect(radio().queryByRole("button", { name: "Pause" })).not.toBeInTheDocument();
  });

  it("closes only after a confirmation that names the uncommitted files, as the classic Close", async () => {
    dirty = 2;
    renderRelay();
    await radio().findByRole("region", { name: "Driver of alpha" });
    fireEvent.click(radio().getByRole("tab", { name: "Control" }));
    fireEvent.click(await radio().findByRole("button", { name: "Close…" }));
    const ask = await radio().findByRole("alertdialog", { name: "Close the Driver session “alpha driver”" });
    expect(ask).toHaveTextContent("2 uncommitted files are kept in its worktree, not committed.");
    expect(calls("close_session")).toHaveLength(0);
    fireEvent.click(within(ask).getByRole("button", { name: "Keep it open" }));
    expect(calls("close_session")).toHaveLength(0);
    fireEvent.click(radio().getByRole("button", { name: "Close…" }));
    fireEvent.click(within(await radio().findByRole("alertdialog")).getByRole("button", { name: "Close it" }));
    await waitFor(() => expect(calls("close_session")).toEqual([["close_session", { sessionId: "s-drv", archive: true }]]));
  });

  it("names what a close keeps and deletes, every file of it, and deletes the kept files only by the second button", async () => {
    const logs = Array.from({ length: 30 }, (_, i) => ({ name: `run-${i}.log`, size: "1.0 KB" }));
    worktree = {
      kept_whole: null,
      files: [{ name: "REPORT.md", size: "12 bytes" }, ...logs],
      build: [{ name: "target/", size: "3.0 GB" }],
      digest: "d1",
    };
    renderRelay();
    await radio().findByRole("region", { name: "Driver of alpha" });
    fireEvent.click(radio().getByRole("tab", { name: "Control" }));
    fireEvent.click(await radio().findByRole("button", { name: "Close…" }));
    let ask = within(await radio().findByRole("alertdialog"));
    expect(ask.getByText("Kept in its worktree:")).toBeInTheDocument();
    expect(ask.getByText("Deleted as build output:")).toBeInTheDocument();
    expect(ask.getAllByRole("listitem").map((li) => li.textContent)).toEqual([
      "REPORT.md (12 bytes)",
      ...logs.map((f) => `${f.name} (1.0 KB)`),
      "target/ (3.0 GB)",
    ]);
    fireEvent.click(ask.getByRole("button", { name: "Close it" }));
    await waitFor(() => expect(calls("close_session")).toEqual([["close_session", { sessionId: "s-drv", archive: true }]]));
    await waitFor(() => expect(radio().queryByRole("alertdialog")).toBeNull());
    fireEvent.click(radio().getByRole("button", { name: "Close…" }));
    ask = within(await radio().findByRole("alertdialog"));
    fireEvent.click(ask.getByRole("button", { name: "Close and delete these too" }));
    await waitFor(() =>
      expect(calls("close_session")[1]).toEqual(["close_session", { sessionId: "s-drv", archive: true, deleteShown: "d1" }]),
    );
  });

  it("asks again with the new list when the files changed since they were shown", async () => {
    const list = (name: string, digest: string) => ({ kept_whole: null, files: [{ name, size: "12 bytes" }], build: [], digest });
    worktree = list("REPORT.md", "d1");
    changed = { has_repo: true, dirty_count: 0, worktree: list("late.log", "d2") };
    renderRelay();
    await radio().findByRole("region", { name: "Driver of alpha" });
    fireEvent.click(radio().getByRole("tab", { name: "Control" }));
    fireEvent.click(await radio().findByRole("button", { name: "Close…" }));
    const first = await radio().findByRole("button", { name: "Close and delete these too" });
    first.focus();
    fireEvent.click(first);
    expect(await radio().findByText("late.log (12 bytes)")).toBeInTheDocument();
    const ask = within(radio().getByRole("alertdialog"));
    // The focus does not stay on the button: a second Return would confirm a list nobody has read.
    expect(ask.getByRole("button", { name: "Close and delete these too" })).not.toHaveFocus();
    expect(ask.getByText(/have changed since they were listed here\. Nothing was deleted, and the session is still open\./)).toBeInTheDocument();
    expect(ask.queryByText("REPORT.md (12 bytes)")).toBeNull();
    changed = null;
    await waitFor(() => expect(ask.getByRole("button", { name: "Close and delete these too" })).toBeEnabled());
    fireEvent.click(ask.getByRole("button", { name: "Close and delete these too" }));
    await waitFor(() => expect(calls("close_session").map(([, args]) => (args as { deleteShown: string }).deleteShown)).toEqual(["d1", "d2"]));
    await waitFor(() => expect(radio().queryByRole("alertdialog")).toBeNull());
  });

  it("offers no second button when a close has no file of somebody's to delete", async () => {
    for (const [seen, uncommitted, says] of [
      [{ kept_whole: null, files: [], build: [{ name: "dist/", size: "1.0 MB" }], digest: "d1" }, 0, "Deleted with its worktree, as build output:"],
      [{ kept_whole: "it is locked", files: [], build: [], digest: "" }, 0, "Its worktree is kept whole: it is locked."],
      [{ kept_whole: "1 uncommitted change", files: [], build: [], digest: "" }, 1, "1 uncommitted file is kept in its worktree, not committed."],
    ] as const) {
      worktree = seen;
      dirty = uncommitted;
      renderRelay();
      await radio().findByRole("region", { name: "Driver of alpha" });
      fireEvent.click(radio().getByRole("tab", { name: "Control" }));
      fireEvent.click(await radio().findByRole("button", { name: "Close…" }));
      const ask = await radio().findByRole("alertdialog");
      expect(ask).toHaveTextContent(says);
      expect(ask.textContent?.match(/kept/g) ?? []).toHaveLength(says.includes("kept") ? 1 : 0);
      expect(within(ask).queryByRole("button", { name: "Close and delete these too" })).toBeNull();
      cleanup();
    }
  });

  it("pauses a session under the station, one opened at a time, and never the Driver for it", async () => {
    renderRelay();
    await radio().findByRole("region", { name: "Driver of alpha" });
    fireEvent.click(radio().getByRole("tab", { name: "Control" }));
    const under = within(await radio().findByRole("region", { name: "Sessions here" }));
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
    await radio().findByRole("region", { name: "Driver of alpha" });
    fireEvent.click(radio().getByRole("tab", { name: "Control" }));
    const under = within(await radio().findByRole("region", { name: "Sessions here" }));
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
    await radio().findByRole("region", { name: "Driver of alpha" });
    fireEvent.click(radio().getByRole("tab", { name: "Control" }));
    fireEvent.click(await radio().findByRole("button", { name: "Close…" }));
    const both = () => within(radio().getByRole("alertdialog")).getByRole("button", { name: "Close and delete these too" });
    await radio().findByText("REPORT.md (12 bytes)");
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
    expect(radio().getByText("late.log (12 bytes)")).toBeInTheDocument();
    fireEvent.click(both(), { detail: 1 });
    expect(words()).toEqual(["d1"]);
    move(140);
    fireEvent.click(both(), { detail: 1 });
    expect(words()).toEqual(["d1", "d2"]);
    await act(async () => answer(null));
  });

  it("says in how many work items its sessions stand and what Close does, and colours only what is worked", async () => {
    created = [session("s-new", "review the parser #7", "reading")];
    projectOfNew = Promise.resolve({ project: "alpha", provenance: "explicit" });
    tasks = [{ id: 30, number: 3, title: "sort the shelf", status: "running", hold: false, archived_at: null, run: { sight: "working", asking: null, last_line: "sorting" } }];
    runtime = [turnOf("s-new", 30)];
    renderRelay();
    await radio().findByRole("region", { name: "Driver of alpha" });
    fireEvent.click(radio().getByRole("tab", { name: "Control" }));
    const under = within(await radio().findByRole("region", { name: "Sessions here" }));
    expect(await under.findByRole("heading", { name: "Sessions here · 2 in 1 work item" })).toBeInTheDocument();
    expect(await under.findByText("1 planner task stands here too, not counted: it is controlled on its own page.")).toBeInTheDocument();
    expect(radio().getByText(/^Close… asks first\. It stops the runtime and archives the session;/)).toBeInTheDocument();
    const reason = (title: RegExp) => under.getByRole("button", { name: title }).querySelector("span");
    expect(reason(/review the parser/)).toHaveClass("rl-live", "rl-clamp2");
    expect(reason(/fix the parser/)).not.toHaveClass("rl-live");
  });

  it.each([
    ["of the turn that runs", 30, "20m ago · reading", true],
    ["from before the turn that runs", 10, "20m ago · before this turn: reading", false],
    ["of no turn that runs", null, "20m ago · reading", false],
  ])("says how old a worked session's line is, in Standing and in Control: %s", async (_, minutes, words, live) => {
    created = [session("s-new", "review the reader", "reading")];
    projectOfNew = Promise.resolve({ project: "alpha", provenance: "explicit" });
    runtime = minutes === null ? [] : [turnOf("s-new", minutes)];
    renderRelay();
    await radio().findByRole("region", { name: "Driver of alpha" });
    fireEvent.click(radio().getByRole("tab", { name: "Standing" }));
    const line = async () => (await radio().findByRole("button", { name: /review the reader/ })).querySelector("span")!;
    await waitFor(async () => expect((await line()).textContent).toBe(words));
    expect((await line()).classList.contains("rl-live")).toBe(live);
    fireEvent.click(radio().getByRole("tab", { name: "Control" }));
    expect((await line()).textContent).toBe(words);
    expect((await line()).classList.contains("rl-live")).toBe(live);
  });

  it.each([
    ["Parked", { held: false, session_id: "s-drv", slug: "driver", cannot_be_woken: null }, " · its Driver's move"],
    ["Your move", null, ""],
  ])("says how old each halt is, the newest first, in Standing and in Control: %s", async (region, driver, whose) => {
    cardless = true;
    created = [session("s-new", "review the reader", "reading")];
    projectOfNew = Promise.resolve({ project: "alpha", provenance: "explicit" });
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
    halts = [halt("s-1", "The parser is built.", 42), halt("s-new", "The reader is read.", 3)];
    renderRelay();
    await radio().findByRole("region", { name: "Driver of alpha" });
    const rows = (within_: HTMLElement) => [...within_.querySelectorAll(".rl-rcard > span")].map((s) => s.textContent);
    const told = [`halted 3m ago${whose} — The reader is read.`, `halted 42m ago${whose} — The parser is built.`];
    fireEvent.click(radio().getByRole("tab", { name: "Standing" }));
    const parked = await radio().findByRole("region", { name: region });
    await waitFor(() => expect(rows(parked)).toEqual(told));
    fireEvent.click(radio().getByRole("tab", { name: "Control" }));
    expect(rows(await radio().findByRole("region", { name: "Sessions here" }))).toEqual(told);
  });

  it("tells the newer halt of two sessions on one work item, in Standing as in Control", async () => {
    cardless = true;
    created = [session("s-new", "review the parser #7", "reading")];
    projectOfNew = Promise.resolve({ project: "alpha", provenance: "explicit" });
    const halt = (session_id: string, reason: string, minutes: number) => ({
      session_id,
      declared_by: "hands",
      reason,
      declared_at: new Date(Date.now() - minutes * 60_000).toISOString(),
      wake_at: null,
      at_rest: false,
      driver: { held: false, session_id: "s-drv", slug: "driver", cannot_be_woken: null },
    });
    halts = [halt("s-1", "The parser is built.", 42), halt("s-new", "The parser is read.", 3)];
    renderRelay();
    await radio().findByRole("region", { name: "Driver of alpha" });
    const told = "review the parser #7halted 3m ago · its Driver's move — The parser is read.";
    fireEvent.click(radio().getByRole("tab", { name: "Standing" }));
    const parked = await radio().findByRole("region", { name: "Parked" });
    await waitFor(() => expect([...parked.querySelectorAll(".rl-rcard")].map((r) => r.textContent)).toEqual([told]));
    fireEvent.click(radio().getByRole("tab", { name: "Control" }));
    const here = await radio().findByRole("region", { name: "Sessions here" });
    expect(here.querySelector(".rl-rcard")?.textContent).toBe(told);
  });

  it("says what a halt that wakes by itself waits for, in Standing and in Control", async () => {
    cardless = true;
    halts = [{
      session_id: "s-1",
      declared_by: "hands",
      reason: "The build runs.",
      declared_at: new Date(Date.now() - 3 * 60_000).toISOString(),
      wake_at: new Date(Date.now() + 30 * 60_000).toISOString(),
      at_rest: false,
      driver: null,
    }];
    renderRelay();
    await radio().findByRole("region", { name: "Driver of alpha" });
    const told = /^halted 3m ago, .*wake.* — The build runs\.$/;
    fireEvent.click(radio().getByRole("tab", { name: "Standing" }));
    const parked = await radio().findByRole("region", { name: "Parked" });
    await waitFor(() => expect(parked.querySelector(".rl-rcard > span")?.textContent).toMatch(told));
    fireEvent.click(radio().getByRole("tab", { name: "Control" }));
    const here = await radio().findByRole("region", { name: "Sessions here" });
    expect(here.querySelector(".rl-rcard > span")?.textContent).toMatch(told);
  });

  it("controls the sessions that stand under no Driver too", async () => {
    pending = [tray("s-b", "choice", "Which colour?")];
    renderRelay();
    const none = within(await radio().findByRole("region", { name: "No Driver" }));
    fireEvent.click(none.getByRole("button", { name: "Yours 1" }));
    fireEvent.click(radio().getByRole("tab", { name: "Control" }));
    fireEvent.click(await radio().findByRole("button", { name: /beta chore/ }));
    fireEvent.click(await radio().findByRole("button", { name: "Pause" }));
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
    scheduled = [run("s-1", "deploy the worker"), run("s-drv", "deploy the driver"), run("s-b", "deploy elsewhere")];
    renderRelay();
    await radio().findByRole("region", { name: "Driver of alpha" });
    fireEvent.click(radio().getByRole("tab", { name: "Control" }));
    const row = (await radio().findByText("deploy the worker")).closest<HTMLElement>("[data-testid=scheduled-runs]")!;
    expect(radio().getByText("deploy the driver")).toBeInTheDocument();
    expect(radio().queryByText("deploy elsewhere")).toBeNull();
    fireEvent.click(within(row).getByRole("button", { name: /Cancel/ }));
    const ask = await screen.findByRole("dialog", { name: "Cancel this scheduled run?" });
    expect(calls("cancel_scheduled_gate")).toHaveLength(0);
    scheduled = scheduled.slice(1);
    fireEvent.click(within(ask).getByRole("button", { name: "Cancel run" }));
    await waitFor(() => expect(calls("cancel_scheduled_gate")).toEqual([["cancel_scheduled_gate", { choiceId: "c-s-1" }]]));
    await waitFor(() => expect(radio().queryByText("deploy the worker")).toBeNull());
  });

  it("links to its Driver's handoff document and has a context line per Driver participant only", async () => {
    docs = [doc("handoff-driver", "standing: slice 2"), doc("handoff-eyes", "the reviewer's own")];
    renderRelay();
    await radio().findByRole("region", { name: "Driver of alpha" });
    fireEvent.click(radio().getByRole("tab", { name: "Control" }));
    expect(await radio().findByRole("link", { name: "handoff-driver" })).toHaveAttribute(
      "href",
      "/relay/sessions/s-drv?doc=handoff-driver",
    );
    expect(radio().queryByText("standing: slice 2")).not.toBeInTheDocument();
    expect(mockInvoke).not.toHaveBeenCalledWith("session_doc_read", expect.anything());
    expect(radio().queryByRole("link", { name: "handoff-eyes" })).not.toBeInTheDocument();
    const ctx = await radio().findByRole("region", { name: "Context" });
    await waitFor(() => expect(within(ctx).getByText(/no reading yet: one is taken when a turn ends/)).toBeInTheDocument());
    expect(within(ctx).queryByText(/EYES/)).not.toBeInTheDocument();
  });

  it("leads Control with context, names its denominator and dates a live event on receipt", async () => {
    renderRelay();
    fireEvent.click(await radio().findByRole("tab", { name: "Control" }));
    const ctx = await radio().findByRole("region", { name: "Context" });
    const sessions = radio().getByRole("region", { name: "Sessions here" });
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
    fireEvent.click(radio().getByRole("tab", { name: "Chat" }));
    expect(radio().queryByText("95%")).toBeNull();
  });

  it("shows the last context reading on record while no turn has ended since bot-hq started", async () => {
    const reading = (used: number | null, verdict: string, created_at: string) => ({
      model: "m", used_tokens: used, reported_window: 1_000_000, verdict, created_at,
    });
    readings = [reading(100_000, "usable", "2026-12-21T08:00:00Z"), reading(420_000, "usable", "2026-12-21T09:00:00Z")];
    renderRelay();
    await radio().findByRole("region", { name: "Driver of alpha" });
    fireEvent.click(radio().getByRole("tab", { name: "Control" }));
    const ctx = await radio().findByRole("region", { name: "Context" });
    await waitFor(() => expect(ctx).toHaveTextContent(/42% of its context window.*Dec 21/));
    cleanup();

    // The same measure as the live meter where the compaction point is known.
    readings = [{ ...reading(330_000, "usable", "2026-12-21T09:00:00Z"), compacts_at: 367_000 }];
    renderRelay();
    await radio().findByRole("region", { name: "Driver of alpha" });
    fireEvent.click(radio().getByRole("tab", { name: "Control" }));
    const near = await radio().findByRole("region", { name: "Context" });
    await waitFor(() => expect(near).toHaveTextContent(/89% of the way to its compaction.*Dec 21/));
    cleanup();

    readings = [reading(null, "no_usage", "2026-12-21T09:00:00Z")];
    renderRelay();
    await radio().findByRole("region", { name: "Driver of alpha" });
    fireEvent.click(radio().getByRole("tab", { name: "Control" }));
    expect(await radio().findByText(/gave no usable reading/)).toBeInTheDocument();
  });

  it("opens a long log at its newest end, and leaves the user's scroll be on a refresh", async () => {
    docs = [doc("driver-log", "oldest\n…\nnewest")];
    const height = vi.spyOn(HTMLElement.prototype, "scrollHeight", "get").mockReturnValue(5000);
    try {
      renderRelay();
      await radio().findByRole("region", { name: "Driver of alpha" });
      fireEvent.click(radio().getByRole("tab", { name: "Log" }));
      await radio().findByRole("region", { name: "driver-log" });
      const pane = radio().getByTestId("radio-log");
      expect(pane.scrollTop).toBe(5000);
      pane.scrollTop = 120;
      docs = [doc("driver-log", "oldest\n…\nnewest\nnewer still")];
      act(() => fire("session:doc_changed", { session_id: "s-drv" }));
      await waitFor(() => expect(radio().getByRole("region", { name: "driver-log" })).toHaveTextContent("newer still"));
      expect(pane.scrollTop).toBe(120);
    } finally {
      height.mockRestore();
    }
  });
});

describe("the radio's Watches", () => {
  const openWatches = async () => {
    renderRelay();
    await radio().findByRole("region", { name: "Driver of alpha" });
    fireEvent.click(radio().getByRole("tab", { name: "Watches" }));
  };

  it("shows an event watch and a condition watch as stored", async () => {
    watches = [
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
    const events = within(await radio().findByRole("region", { name: "Watch cards" }));
    expect(events.getByRole("heading", { name: "Wakes this Driver on 1 kind of event in 2 places" })).toBeInTheDocument();
    expect(events.getByText("Something it has not read yet: card opened")).toBeInTheDocument();
    // What is stored stands behind a click, whole.
    expect(events.queryByText(/Kinds:/)).toBeNull();
    fireEvent.click(events.getByRole("button", { name: /As stored/ }));
    expect(events.getByText(/Sessions: fix the parser #7, planner · alpha/)).toBeInTheDocument();
    expect(events.getByText(/Kinds: decision_pending/)).toBeInTheDocument();
    expect(events.getByText(/Pending since journal row 42 \(decision_pending\)/)).toBeInTheDocument();
    const ci = within(radio().getByRole("region", { name: "Watch ci" }));
    expect(ci.getByRole("heading", { name: "Wakes this Driver when CI run 7 ends" })).toBeInTheDocument();
    expect(ci.getByText(/^Still waiting · gives up /)).toBeInTheDocument();
    fireEvent.click(ci.getByRole("button", { name: /As stored/ }));
    expect(ci.getByText('{"kind":"ci_run","run_id":7}')).toBeInTheDocument();
    expect(ci.getByText(/Checked every 60 s/)).toBeInTheDocument();
    expect(ci.getByText(/2 probe errors in a row/)).toBeInTheDocument();
    expect(ci.queryByText(/could not read anything/)).toBeNull();
    // A watch that reads nothing says since when at once, and with what as stored.
    const blind = within(radio().getByRole("region", { name: "Watch blind" }));
    expect(blind.getByText(/^Still waiting · could not read anything since .+ · gives up /)).toBeInTheDocument();
    fireEvent.click(blind.getByRole("button", { name: /As stored/ }));
    expect(blind.getByText(/last error: gh run view: it did not finish within 30 seconds/)).toBeInTheDocument();
    expect(calls("list_session_watches")[0]).toEqual(["list_session_watches", { sessionId: "s-drv" }]);
  });

  it("says a Driver holds no watch", async () => {
    await openWatches();
    expect(await radio().findByText("This Driver holds no watch.")).toBeInTheDocument();
  });

  it("names a failed read and reads again on request", async () => {
    watchesFail = true;
    await openWatches();
    expect(await radio().findByRole("alert", {}, { timeout: 4000 })).toHaveTextContent("Could not read its watches");
    watchesFail = false;
    watches = [watch({ request_id: "back" })];
    fireEvent.click(radio().getByRole("button", { name: "Read again" }));
    expect(await radio().findByRole("region", { name: "Watch back" })).toBeInTheDocument();
  });

  it("shows an ended condition as ended", async () => {
    watches = [watch({ request_id: "done", condition: '{"kind":"time","at":"x"}', ended: "met" })];
    await openWatches();
    expect(await radio().findByText("It happened")).toBeInTheDocument();
  });

  it("says when and with what a condition ended", async () => {
    const at = new Date();
    const clock = `${String(at.getHours()).padStart(2, "0")}:${String(at.getMinutes()).padStart(2, "0")}`;
    const run = { condition: '{"kind":"ci_run","run_id":47}', ended_at: at.toISOString() };
    watches = [
      watch({ ...run, request_id: "ended", ended: "met", ended_detail: "CI run 47, attempt 1, completed: success", woke_at: at.toISOString() }),
      watch({ ...run, request_id: "late", ended: "expired" }),
    ];
    await openWatches();
    expect(await radio().findByText(`It happened at ${clock}: CI run 47, attempt 1, completed: success · last woke it ${clock}`)).toBeInTheDocument();
    expect(radio().getByText(`Its time ran out first at ${clock}`)).toBeInTheDocument();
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

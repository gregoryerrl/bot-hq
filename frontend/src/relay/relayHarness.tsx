/**
 * What the tests of a project's page share: a backend that answers from `be`,
 * the events it sends, and the whole Relay drawn at an address. Each test file
 * mocks the two Tauri modules itself: a mock is a file's own.
 */
import { act, fireEvent, render, waitFor, within } from "@testing-library/react";
import { createMemoryRouter, RouterProvider } from "react-router-dom";
import { afterEach, beforeEach, expect, vi } from "vitest";
import { invoke } from "@tauri-apps/api/core";
import { listen, type Event, type EventCallback } from "@tauri-apps/api/event";
import { Providers } from "../Providers";
import { useActivityStore } from "../stores/activity";
import { useContextStore } from "../stores/context";
import { useRelayDrafts } from "../stores/relayDrafts";
import { forgetChatPlaces } from "./chatPlaces";
import RelayApp from "./RelayApp";
import { haltsSeen } from "./useDriverWakes";
import { forgetLists } from "./useKeptScroll";

export const mockInvoke = vi.mocked(invoke);
export const mockListen = vi.mocked(listen);
export const handlers = new Map<string, ((payload: unknown) => void)[]>();
/** What these events always carry. Without it the notification of one, due a
 *  second and a half later, throws in whatever test then still runs. */
const WORDS: Record<string, object> = { "session:pending_choice": { question: "A question." }, "session:awaiting_user": { agent: "driver", reason: "A halt." } };
export const fire = (event: string, payload: unknown) =>
  handlers.get(event)?.forEach((h) => h(event in WORDS ? { ...WORDS[event], ...(payload as object) } : payload));

export const session = (id: string, title: string, last: string) => ({
  id,
  title,
  archived: false,
  closed_at: null,
  created_at: "2026-12-21T10:00:00Z",
  last_message: last,
  last_author: "driver",
  last_message_at: new Date(Date.now() - 20 * 60_000).toISOString(),
});
export const tray = (session_id: string, kind: string, prompt: string) => ({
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
export const msg = (id: number, author: string, kind: string, content: string) => ({
  id,
  session_id: "s-drv",
  author,
  kind,
  content,
  created_at: "2026-12-21T10:00:00Z",
});

/** A session whose turn runs since so many minutes. */
export const turnOf = (session_id: string, minutes: number) => ({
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

export const LIMIT =
  'Provider limit: "You\'ve hit your 5-hour limit" — the limit names a reset; bot-hq resumes the Driver by itself.\nA message from you releases it sooner.';

export const ago = (minutes: number) => new Date(Date.now() - minutes * 60_000).toISOString();

/** A registered project. */
export const project = (name: string, driver_session_id: string | null, over: Record<string, unknown> = {}) => ({
  name,
  display_name: name,
  registered: true,
  driver_session_id,
  driver_worked: true,
  ...over,
});

/** A halt as the Driver's own call of it is stored. */
export const haltCall = (id: number, reason: string, { at }: { at: string }) => ({
  ...msg(id, "driver", "tool_use", JSON.stringify({ input: { reason }, name: "mcp__bot-hq-signaling__mark_awaiting_user", tool_use_id: `t${id}` })),
  created_at: at,
});

export const forYouDoc = (id: number, session_id: string, slug: string) => ({
  id,
  session_id,
  title: "a session",
  slug,
  updated_at: "2026-12-21T12:00:00Z",
  done: false,
  first_line: `the first line of ${slug}`,
  body: `the whole of ${slug}`,
});
export const watch = (over: Record<string, unknown>) => ({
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

export const doc = (slug: string, body: string) => ({
  id: slug.length,
  session_id: "s-drv",
  slug,
  body,
  created_at: "2026-12-21T09:00:00Z",
  updated_at: "2026-12-21T09:30:00Z",
  phase: null,
  kind: null,
});
export const paused = () => [
  { session_id: "s-drv", activity: "paused", pause_detail: "at_rest", slot0_busy: false, slot1_busy: false, busy_slots: [], slot0_health: null, slot1_health: null, attention: null },
];

/** What the backend holds and answers. A test sets its fields; each starts afresh. */
const fresh = () => ({
  controllers: [{ session_id: "s-drv", slugs: ["driver"], last: [{ ...msg(1, "driver", "text", "watching the queue"), created_at: ago(20) }] }] as unknown[],
  /** The registered projects, `s-drv` the Driver of `alpha`. */
  projects: [project("alpha", "s-drv"), project("beta", null)],
  projectsFail: false,
  /** Every document of a project, as the inventory lists them. */
  inventory: [] as unknown[],
  drivers: [] as unknown[],
  halts: [] as unknown[],
  runtime: [] as unknown[],
  runtimeFails: false,
  words: [] as unknown[],
  /** The Driver's own lines, as the backend picks them, and whether older ones were left out. */
  messages: [] as unknown[],
  older: false,
  /** Those older ones, which only the longest read gives. */
  earlier: [] as unknown[],
  earlierFail: false,
  /** The Driver's whole transcript, tools included. */
  transcript: [] as unknown[],
  controllersFail: false,
  noProject: false,
  /** The sessions whose project is another than it began with, and those whose project cannot be read. */
  moved: {} as Record<string, string>,
  ownersFail: [] as string[],
  cardless: false,
  /** Sessions made while the test runs, and the read of `s-new`'s project. */
  created: [] as unknown[],
  projectOfNew: undefined as Promise<unknown> | undefined,
  pending: [tray("s-1", "approval", "Push the branch?"), tray("s-drv", "choice", "Which slice next?")] as unknown[],
  /** What is staged, as the backend holds it. */
  slot: null as unknown,
  tasks: [] as unknown[],
  docs: [] as ReturnType<typeof doc>[],
  takenDocs: [] as unknown[],
  /** The documents of every session that is no Driver's, and its last words. */
  workerDocs: [] as ReturnType<typeof doc>[],
  lastWords: { own: [], driver: null } as unknown,
  /** What the read of a FOR YOU document waits for. */
  docRead: null as Promise<void> | null,
  /** The FOR YOU documents, as the backend holds them. */
  forYou: [] as ReturnType<typeof forYouDoc>[],
  forYouFail: false,
  /** There is a further page of them, which cannot be read, and what its read waits for. */
  forYouMore: false,
  forYouNext: null as Promise<void> | null,
  /** The Drivers bot-hq cannot give a turn. */
  stuck: [] as unknown[],
  stuckFail: false,
  driversFail: false,
  dirty: 0,
  worktree: null as unknown,
  /** What a close answers when the files changed since they were shown. */
  changed: null as unknown,
  /** The approved gates that wait for their window. */
  scheduled: [] as unknown[],
  watches: [] as unknown[],
  watchesFail: false,
  readings: [] as unknown[],
});
export const be = fresh();

/** Wide enough for the Driver with something beside it, or not. */
export function resize(width: number, height = 900) {
  vi.stubGlobal("innerWidth", width);
  vi.stubGlobal("innerHeight", height);
  act(() => void window.dispatchEvent(new Event("resize")));
}

beforeEach(() => {
  useRelayDrafts.setState(useRelayDrafts.getInitialState());
  localStorage.clear();
  handlers.clear();
  useContextStore.setState(useContextStore.getInitialState());
  useActivityStore.setState({ bySession: {}, busyBySession: {}, pauseDetailBySession: {}, startedBySession: {} });
  haltsSeen.clear();
  forgetChatPlaces();
  forgetLists();
  Object.assign(be, fresh());
  resize(1440);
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
          ...be.created,
        ];
      case "list_controller_sessions":
        if (be.controllersFail) throw { kind: "DbError", message: "unreadable" };
        return be.controllers;
      case "list_session_drivers":
        if (be.driversFail) throw { kind: "DbError", message: "unreadable" };
        return be.drivers;
      case "get_session_project_info":
        if (a["sessionId"] === "s-new") return be.projectOfNew;
        if (be.ownersFail.includes(String(a["sessionId"]))) throw { kind: "DbError", message: "unreadable" };
        if (be.moved[String(a["sessionId"])]) return { project: be.moved[String(a["sessionId"])], provenance: "explicit" };
        if (be.noProject && a["sessionId"] === "s-drv") return { project: null, provenance: "none" };
        return { project: a["sessionId"] === "s-b" ? "beta" : "alpha", provenance: "explicit" };
      case "list_projects":
        if (be.projectsFail) throw { kind: "DbError", message: "unreadable" };
        return be.projects;
      case "list_project_documents":
        return { items: be.inventory, next: null, total: be.inventory.length, open_for_you: 0 };
      case "read_project_document": {
        const all = [...be.docs, ...be.workerDocs, ...be.forYou];
        return all.find((d) => d.id === a["id"]) ?? null;
      }
      case "list_pending_tray":
        return be.cardless ? [] : be.pending;
      case "resolve_choice":
        return { kind: "resolved" };
      case "get_staged_response":
        return be.slot;
      case "stage_user_response":
        be.slot = { text: a["text"], picks: a["picks"] };
        return null;
      case "unstage_user_response":
        be.slot = null;
        return null;
      case "list_session_halts":
        return be.halts;
      case "get_session_runtime":
        if (be.runtimeFails) throw { kind: "DbError", message: "unreadable" };
        return be.runtime;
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
        return be.words;
      case "get_driver_lines":
        if (a["limit"] !== 1000) return { rows: be.messages, more: be.older };
        if (be.earlierFail) throw { kind: "DbError", message: "unreadable" };
        return { rows: [...be.earlier, ...be.messages], more: false };
      case "native_projects":
        return be.tasks.length > 0 ? [{ project: "alpha" }] : [];
      case "native_tasks":
        return { project: { project: "alpha" }, tasks: be.tasks };
      case "get_session_messages":
        return a["beforeId"] ? [] : be.transcript;
      case "session_doc_list":
        return (a["sessionId"] === "s-drv" ? be.docs : be.workerDocs)
          .filter((d) => !/@\d+$/.test(d.slug))
          .map(({ body, ...d }) => ({ ...d, bytes: new TextEncoder().encode(body).length }));
      case "session_doc_read":
        return (a["sessionId"] === "s-drv" ? be.docs : be.workerDocs).find((d) => d.slug === a["slug"]) ?? null;
      case "read_session_last_words":
        return be.lastWords;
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
        if (be.stuckFail) throw { kind: "DbError", message: "unreadable" };
        return be.stuck;
      case "cl_index_search":
        return [];
      case "list_settled_documents":
        return be.takenDocs;
      case "list_action_items":
        if (be.forYouFail) throw { kind: "DbError", message: "unreadable" };
        if (a["before"]) await be.forYouNext;
        if (a["before"]) throw { kind: "DbError", message: "unreadable" };
        return { items: be.forYou.filter((d) => !!d.done === !!a["done"]), next: be.forYouMore ? { updated_at: "x", id: 1 } : null, open_count: 0, done_count: be.forYou.filter((d) => d.done).length };
      case "read_action_item": {
        await be.docRead;
        const d = be.forYou.find((x) => x.id === a["id"]);
        return d ? { updated_at: d.updated_at, body: d.body } : null;
      }
      case "set_action_item_done":
        // Done is of the revision that was read; the way back asks for none.
        if (a["done"] && be.forYou.find((d) => d.id === a["id"])?.updated_at !== a["read"]) {
          throw { kind: "Validation", message: "it was written again since you read it" };
        }
        be.forYou = be.forYou.map((d) => (d.id === a["id"] ? { ...d, done: a["done"] as boolean } : d));
        return null;
      case "get_app_setting":
        return a["key"] === "promptcodes" ? JSON.stringify([{ code: "where", prompt: "Where are we?\nShort." }]) : null;
      case "list_participant_context_readings":
        return be.readings;
      case "list_scheduled_gates":
        return be.scheduled;
      case "check_session_dirty":
        return { dirty_count: be.dirty, worktree: be.worktree };
      case "close_session":
        return be.changed;
      case "list_session_watches":
        if (be.watchesFail) throw { kind: "DbError", message: "unreadable" };
        return a["sessionId"] === "s-drv" ? be.watches : [];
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

/** The whole of Relay, at the page of `alpha` unless another is named. */
export function renderRelay(at = "/relay/projects/alpha") {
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

/** A layout where jsdom has none: the pane begins the lower, the more is written
 *  above it (as if every character took a pixel), and `grow` is what grows by
 *  itself, as a font that arrives does. */
export function laidOut() {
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
    if (!this.matches(".rl-tuned")) return { top: 0, left: 0, width: 0, bottom: 0, height: 0 } as DOMRect;
    const above = [...this.closest(".rl-project")!.children].filter((el) => !el.contains(this));
    const top = more + above.reduce((n, el) => n + (el.textContent?.length ?? 0), 0);
    return { top, left: 600, width: 480, bottom: top + 30, height: 30 } as DOMRect;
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

/** The project's page that is drawn. */
export const view = () => within(document.querySelector<HTMLElement>(".rl-project:not(.rl-nowhere)") ?? document.body);
/** What stands beside its conversation. */
export const pane = () => within(document.querySelector<HTMLElement>(".rl-project .rl-tuned")!);
/** It is drawn, and everything it stands on was read. */
export async function ready() {
  await view().findByRole("textbox", { name: "Message this Driver" });
  await waitFor(() => expect(view().queryByText(/^Reading/)).toBeNull());
}
/** How its Driver stands, in the heading. */
export const stands = () => document.querySelector<HTMLElement>(".rl-projhead .rl-stands")!;
/** Opens one of its parts, by the name of its tab or its link. */
export const go = (part: string) => {
  const link = (name: string) => view().getByRole("link", { name: new RegExp(`^${name}( ?[\\d?…+]+)?$`) });
  const more = view().queryByLabelText("More of this project");
  if (more && part !== "Driver" && part !== "Queue") {
    const value = part === "Sessions & agents" ? "agents" : part.toLowerCase();
    return void fireEvent.change(more, { target: { value } });
  }
  const beside = ["Standing", "Log", "Watches", "Control"].includes(part);
  if (beside && !view().queryByRole("tab", { name: part })) fireEvent.click(link("Driver"));
  fireEvent.click(beside ? view().getByRole("tab", { name: part }) : link(part));
};
/** Waits until one of its lists says that so many of it wait. */
export const counts = (part: "Queue" | "Documents", n: number) =>
  view().findByRole("link", { name: new RegExp(`^${part} ?${n}$`) });
export const calls = (command: string) => mockInvoke.mock.calls.filter(([c]) => c === command);

import { fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { createMemoryRouter, RouterProvider } from "react-router-dom";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { Providers } from "../Providers";
import type { AgentMessage, RecordLines, RecordSpot } from "../lib/bindings";
import { PASS_NOTICE } from "../lib/chatRows";
import RelayApp from "./RelayApp";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn() }));
vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn() }));
vi.mock("@tauri-apps/plugin-notification", () => ({
  isPermissionGranted: vi.fn(async () => true),
  requestPermission: vi.fn(async () => "granted"),
  sendNotification: vi.fn(),
}));

const mockInvoke = vi.mocked(invoke);
const at = (minute: number) => new Date(Date.UTC(2026, 11, 21, 10, minute)).toISOString();
const line = (id: number, content = `line ${id}`, over: Partial<AgentMessage> = {}): AgentMessage => ({
  id,
  session_id: "s-1",
  author: "hands",
  kind: "text",
  content,
  created_at: at(id),
  ...over,
});

let around: (spot: RecordSpot) => RecordLines | Promise<RecordLines>;
let tray: unknown[];
let roster: unknown[];
let closedAt: string | null;
let scrolledTo: (Element | null)[];

beforeEach(() => {
  tray = [];
  roster = [];
  closedAt = null;
  around = () => ({ lines: [line(4), line(5), line(6)], older: false, newer: false });
  scrolledTo = [];
  Element.prototype.scrollIntoView = function (this: Element) {
    scrolledTo.push(this);
  };
  mockInvoke.mockReset();
  mockInvoke.mockImplementation(async (command: string, args?: unknown) => {
    const a = (args ?? {}) as Record<string, unknown>;
    if (command === "get_session")
      return {
        id: "s-1",
        title: "fix the parser #7",
        working_repo_path: null,
        base_repo_path: null,
        archived: false,
        created_at: at(0),
        closed_at: closedAt,
      };
    if (command === "read_record_around") return around(a["spot"] as RecordSpot);
    if (command === "list_session_tray") return tray;
    if (command === "list_session_participants") return roster;
    if (command === "list_action_items") return { items: [], next: null, open_count: 0, done_count: 0 };
    if (command.startsWith("list_") || command === "session_doc_list" || command === "cl_index_search" || command === "get_session_messages") return [];
    return null;
  });
  vi.mocked(listen).mockReset();
  vi.mocked(listen).mockImplementation(async () => () => {});
});

async function open(search: string) {
  const router = createMemoryRouter([{ path: "relay/*", element: <RelayApp classicPages={[]} /> }], {
    initialEntries: [`/relay/sessions/s-1${search}`],
  });
  render(
    <Providers>
      <RouterProvider router={router} />
    </Providers>,
  );
  return router;
}
const record = () => screen.findByRole("region", { name: "The record" });
const spots = () => mockInvoke.mock.calls.filter(([c]) => c === "read_record_around").map(([, a]) => (a as { spot: RecordSpot }).spot);
const marked = () => document.querySelector("[data-target]")!;

describe("a session's chat as a view of the record", () => {
  it("stands at the message, marks it, and offers nothing that acts", async () => {
    tray = [{ id: 1, session_id: "s-1", choice_id: "c-1", agent: "hands", kind: "choice", prompt: "Ship it?", options: ["Yes"], status: "pending", asked_at: at(1) }];
    await open("?at=5");
    const pane = await record();
    expect(spots()).toEqual([{ kind: "message", id: 5 }]);
    expect(within(pane).getByText("The message you opened")).toBeInTheDocument();
    expect(marked()).toHaveTextContent("line 5");
    expect(scrolledTo).toContain(marked());
    expect(await screen.findByRole("heading", { name: "fix the parser #7" })).toBeInTheDocument();
    expect(screen.getByText(/Nothing here answers, sends, pauses or closes anything\./)).toBeInTheDocument();
    // The card is named and not drawn.
    expect(await screen.findByText(/A card waits on the session's page\./)).toBeInTheDocument();
    const page = pane.closest(".rl-sess") as HTMLElement;
    expect(within(page).queryByText("Ship it?")).toBeNull();
    expect(within(page).queryByRole("textbox")).toBeNull();
    expect(within(page).queryAllByRole("button")).toEqual([]);
    expect(within(page).getByRole("link", { name: "Open the session at its newest line" })).toHaveAttribute("href", "/relay/sessions/s-1");
  });

  it("stands at the first line from a card's time on", async () => {
    await open(`?when=${Date.UTC(2026, 11, 21, 10, 5, 0) - 1}`);
    await record();
    expect(spots()).toEqual([{ kind: "moment", at: Date.UTC(2026, 11, 21, 10, 5, 0) - 1 }]);
    expect(marked()).toHaveTextContent("line 5");
    expect(within(marked() as HTMLElement).getByText("The time of the card")).toBeInTheDocument();
    expect(screen.queryByText("The message you opened")).toBeNull();
    expect(screen.getByText(/, the time of the card/)).toBeInTheDocument();
  });

  it("says that a message is gone, where it stood", async () => {
    around = () => ({ lines: [line(4), line(7)], older: false, newer: false });
    await open("?at=5");
    await record();
    expect(marked()).toHaveTextContent("The message you opened is not in the record any more. This is where it stood.");
    expect(marked()).toHaveTextContent("line 7");
  });

  it("marks the one row a run of passes is drawn as", async () => {
    around = () => ({ lines: [line(4), line(5, PASS_NOTICE), line(6, PASS_NOTICE, { author: "eyes" }), line(7)], older: false, newer: false });
    await open("?at=6");
    await record();
    expect(marked()).toHaveTextContent(/The message you opened/);
    expect(document.querySelectorAll("[data-target]")).toHaveLength(1);
    expect(marked()).toHaveTextContent(/passed — .+ · .+/);
  });

  it("signs its lines with no model: rows newer than these can tell of a change", async () => {
    roster = [{ id: 1, slug: "hands", role_display_name: "HANDS", model_display_name: "Model A", turn_position: 0, participation_mode: "active", enabled: true, color: null, label: null }];
    around = () => ({ lines: [line(3, PASS_NOTICE), line(5)], older: false, newer: true });
    await open("?at=5");
    const pane = await record();
    expect(await within(pane).findByText("HANDS")).toBeInTheDocument();
    expect(within(pane).getByText(/^passed — /)).toHaveTextContent(/^passed — HANDS$/);
    expect(pane).not.toHaveTextContent("Model A");
  });

  it("reads further on both sides, and keeps his place", async () => {
    around = (spot) =>
      spot.kind === "before"
        ? { lines: [line(1), line(2)], older: false, newer: false }
        : spot.kind === "after"
          ? { lines: [line(8)], older: false, newer: false }
          : { lines: [line(4), line(5)], older: true, newer: true };
    await open("?at=5");
    const pane = await record();
    Object.defineProperty(pane, "scrollHeight", { get: () => 200 * document.querySelectorAll(".rl-recordlog > div").length });
    pane.scrollTop = 30;
    fireEvent.click(screen.getByRole("button", { name: "Older lines" }));
    expect(await screen.findByText("line 1")).toBeInTheDocument();
    // Two rows of 200 px came above him.
    expect(pane.scrollTop).toBe(430);
    expect(screen.queryByRole("button", { name: "Older lines" })).toBeNull();
    expect(screen.getByText("Nothing older is in the record.")).toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: "Newer lines" }));
    expect(await screen.findByText("line 8")).toBeInTheDocument();
    expect(pane.scrollTop).toBe(430);
    expect(spots().slice(1)).toEqual([
      { kind: "before", id: 4 },
      { kind: "after", id: 5 },
    ]);
    expect(marked()).toHaveTextContent("line 5");
  });

  it("says what it cannot read, and keeps what it had", async () => {
    let calls = 0;
    around = () => {
      if (calls++ > 0) throw { kind: "DbError", message: "the disk is away" };
      return { lines: [line(5)], older: true, newer: false };
    };
    await open("?at=5");
    await record();
    fireEvent.click(screen.getByRole("button", { name: "Older lines" }));
    expect(await screen.findByRole("alert")).toHaveTextContent("the disk is away");
    expect(screen.getByText("line 5")).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Older lines" })).toBeEnabled();
  });

  it("gives way to the live page when the address names no place", async () => {
    closedAt = at(9);
    const router = await open("?at=5");
    await record();
    fireEvent.click(await screen.findByRole("link", { name: "Open the session's page" }));
    await waitFor(() => expect(screen.queryByRole("region", { name: "The record" })).toBeNull());
    expect(router.state.location.search).toBe("");
    // An address that is not a place is the live page as well.
    await router.navigate("/relay/sessions/s-1?at=x");
    await waitFor(() => expect(router.state.location.search).toBe("?at=x"));
    expect(screen.queryByRole("region", { name: "The record" })).toBeNull();
  });
});

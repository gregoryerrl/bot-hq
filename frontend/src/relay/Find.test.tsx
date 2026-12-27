import { act, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { useState } from "react";
import { createMemoryRouter, RouterProvider, useLocation } from "react-router-dom";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { invoke } from "@tauri-apps/api/core";
import type { FindAnswer, FindHit, FindQuestion, FindState } from "../lib/bindings";
import { formatShort } from "../lib/time";
import { composeSnippet, type SnippetName } from "../lib/webviewSnippets";
import { Find } from "./Find";
import RelayApp from "./RelayApp";
import { AGAIN_MS, ASK_AFTER_MS } from "./useFind";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn() }));
vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn(async () => () => {}) }));
// The one way round the check: no event made in a test is trusted. `hands` says
// for each test which events count as made by a hand.
let hands: (e: Event) => boolean;
vi.mock("./byHand", () => ({ byHand: (e: Event) => hands(e) }));

const mockInvoke = vi.mocked(invoke);
const session = (id: string, open = true) => ({ id, title: `session ${id.slice(2)}`, open });
const message = (row: number, over: Partial<FindHit["source"]> = {}, text = `zebra ${row}`): FindHit => ({
  source: {
    row,
    session: session(`s-${row}`),
    project: "alpha",
    at: Date.UTC(2026, 11, 20, 10, 0),
    who: "agent",
    place: { kind: "message" },
    ...over,
  },
  snippet: { text, marks: [{ from: 0, to: 5 }] },
});

let hits: FindHit[];
let state: FindState;
let answer: (question: FindQuestion, older: unknown) => FindAnswer | Promise<FindAnswer>;
let whole: Record<number, unknown>;
let tray: unknown[];
let documents: Record<string, { id: number; slug: string }[]>;
let files: { id: number; project_id: string; file_path: string }[];
let asked: { question: FindQuestion; older: unknown }[];
let commands: string[];

const found = (rows: number[], over: Partial<Extract<FindAnswer, { kind: "found" }>> = {}): FindAnswer => ({
  kind: "found",
  rows,
  total: rows.length,
  older: null,
  ...over,
});

beforeEach(() => {
  hands = () => true;
  hits = [message(1), message(2, { session: session("s-2", false), who: "user" }), message(3)];
  state = { kind: "complete" };
  answer = () => found(hits.map((h) => h.source.row));
  whole = {};
  tray = [];
  documents = {};
  files = [];
  asked = [];
  commands = [];
  mockInvoke.mockReset();
  mockInvoke.mockImplementation(async (command: string, args?: unknown) => {
    const a = (args ?? {}) as Record<string, unknown>;
    commands.push(command);
    switch (command) {
      case "find_state":
        return state;
      case "list_projects":
        return [{ name: "_globals", display_name: "_globals" }, { name: "alpha", display_name: "Alpha" }];
      case "find_in_record":
        asked.push({ question: a["question"] as FindQuestion, older: a["older"] });
        return answer(a["question"] as FindQuestion, a["older"]);
      case "find_page": {
        const rows = (a["rows"] as number[]).slice(0, 50);
        return { hits: rows.flatMap((r) => hits.filter((h) => h.source.row === r)), read: rows.length };
      }
      case "read_found": {
        const row = a["row"] as number;
        const key = a["all"] ? -row : row;
        if (key in whole) return whole[key];
        const hit = hits.find((h) => h.source.row === row)!;
        return { source: hit.source, sections: [{ field: null, body: hit.snippet }] };
      }
      case "list_session_tray":
        return tray;
      case "session_doc_search":
        return documents[a["sessionId"] as string] ?? [];
      case "cl_index_search":
        return files.filter((f) => f.project_id === a["project"]);
      default:
        throw new Error(`no command ${command}`);
    }
  });
});
afterEach(() => {
  vi.useRealTimers();
});

function Shell() {
  const [open, setOpen] = useState(true);
  const { pathname, search, state: carried } = useLocation();
  return (
    <>
      <p data-testid="where">{pathname + search}</p>
      <p data-testid="carried">{JSON.stringify(carried)}</p>
      <button onClick={() => setOpen(true)}>find</button>
      <Find open={open} onClose={() => setOpen(false)} />
    </>
  );
}
function draw() {
  const router = createMemoryRouter([{ path: "*", element: <Shell /> }], { initialEntries: ["/relay"] });
  render(
    <QueryClientProvider client={new QueryClient({ defaultOptions: { queries: { retry: false } } })}>
      <RouterProvider router={router} />
    </QueryClientProvider>,
  );
}
const field = () => screen.getByRole<HTMLInputElement>("searchbox", { name: "Find in record" });
const type = (value: string) => fireEvent.change(field(), { target: { value } });
const listed = () => within(screen.getByRole("list", { name: "Hits" })).getAllByRole("button");
const search = async (value: string) => {
  type(value);
  await screen.findByRole("list", { name: "Hits" });
};
const where = () => screen.getByTestId("where").textContent;

describe("asking", () => {
  it("asks once, after the last key, and says how many there are", async () => {
    draw();
    expect(screen.getByText(/Every word must stand in a hit/)).toBeInTheDocument();
    type("ze");
    type("zebra");
    await screen.findByRole("list", { name: "Hits" });
    expect(asked.map((a) => a.question.typed)).toEqual(["zebra"]);
    expect(asked[0]!.question).toMatchObject({ kinds: [], who: [], project: null, open: null, session_id: null, order: "best" });
    expect(screen.getByText("3 hits")).toBeInTheDocument();
    expect(listed()).toHaveLength(3);
    expect(within(listed()[1]!).getByText("Closed")).toBeInTheDocument();
    expect(listed()[1]).toHaveTextContent("said by you");
    expect([...listed()[0]!.querySelectorAll("mark")].map((m) => m.textContent)).toEqual(["zebra"]);
  });

  it("draws a hit's text as text, never as HTML", async () => {
    hits = [message(1, {}, "zebra <img src=x onerror=alert(1)>")];
    draw();
    await search("zebra");
    expect(listed()[0]).toHaveTextContent("zebra <img src=x onerror=alert(1)>");
    await screen.findByText("Match 1 of 1");
    expect(document.querySelector("img")).toBeNull();
  });

  it("drops an answer that is not for its newest question", async () => {
    const late: ((a: FindAnswer) => void)[] = [];
    answer = (q) => (q.typed === "one" ? new Promise((r) => late.push(r)) : found([2]));
    draw();
    type("one");
    await waitFor(() => expect(late).toHaveLength(1));
    await search("two");
    await act(async () => late[0]!(found([1])));
    expect(listed().map((b) => b.textContent)).toEqual([expect.stringContaining("session 2")]);
  });

  it("asks again when a filter or the order changes", async () => {
    draw();
    await search("zebra");
    fireEvent.change(screen.getByRole("combobox", { name: "Project" }), { target: { value: "alpha" } });
    fireEvent.change(screen.getByRole("combobox", { name: "What" }), { target: { value: "card" } });
    fireEvent.change(screen.getByRole("combobox", { name: "Who" }), { target: { value: "user" } });
    fireEvent.change(screen.getByRole("combobox", { name: "Sessions" }), { target: { value: "closed" } });
    fireEvent.change(screen.getByLabelText("From"), { target: { value: "2026-12-20" } });
    fireEvent.change(screen.getByLabelText("to"), { target: { value: "2026-12-21" } });
    fireEvent.change(screen.getByRole("combobox", { name: "Order" }), { target: { value: "newest" } });
    fireEvent.click(await screen.findByRole("button", { name: "Search only this session" }));
    // The last question holds them all; a slow machine asks one in between.
    await waitFor(() =>
      expect(asked.at(-1)!.question).toEqual({
        typed: "zebra",
        kinds: ["card"],
        who: ["user"],
        project: "alpha",
        open: false,
        session_id: "s-1",
        from: new Date(2026, 11, 20).getTime(),
        before: new Date(2026, 11, 22).getTime(),
        order: "newest",
      }),
    );
    fireEvent.click(screen.getByRole("button", { name: "Clear" }));
    expect(field()).toHaveValue("");
    expect(screen.queryByRole("button", { name: /^Only/ })).toBeNull();
    expect(await screen.findByText(/Every word must stand in a hit/)).toBeInTheDocument();
  });

  it("says that a filter may be why nothing was found", async () => {
    answer = () => found([]);
    draw();
    type("zebra");
    expect(await screen.findByText("Nothing found.")).toBeInTheDocument();
    fireEvent.change(screen.getByRole("combobox", { name: "What" }), { target: { value: "card" } });
    expect(await screen.findByText("Nothing found. The filters above are on.")).toBeInTheDocument();
  });

  it("goes on by pages, past the ones whose hits are all gone", async () => {
    hits = Array.from({ length: 130 }, (_, i) => message(i + 1)).filter((h) => h.source.row <= 50 || h.source.row > 100);
    answer = () => found(Array.from({ length: 130 }, (_, i) => i + 1), { total: 4321 });
    draw();
    // Read without roles: finding one reads every button of the long list, and
    // on a busy machine that takes longer than a test may.
    const rows = () => document.querySelectorAll(".rl-findlist li");
    type("zebra");
    await waitFor(() => expect(rows()).toHaveLength(50));
    expect(screen.getByText("The best 130 of 4,321")).toBeInTheDocument();
    fireEvent.click(screen.getByText("More hits"));
    await waitFor(() => expect(rows()).toHaveLength(80));
    expect(screen.queryByText("More hits")).toBeNull();
  });

  it("goes on through the newest by the place it was given", async () => {
    const older = { message: 2, other_at: 7, other: 8 };
    answer = (_, from) => (from ? found([3], { total: null }) : found([1, 2], { total: null, older }));
    draw();
    await search("zebra");
    expect(screen.getByText("The newest 2")).toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: "More hits" }));
    await waitFor(() => expect(listed()).toHaveLength(3));
    expect(asked[1]).toMatchObject({ older });
    expect(screen.getByText("3 hits")).toBeInTheDocument();
  });

  it("says that a search failed and tries again when asked to", async () => {
    answer = () => Promise.reject({ kind: "DbError", message: "searching the index: code 11" });
    draw();
    type("zebra");
    expect(await screen.findByRole("alert")).toHaveTextContent("The search failed: searching the index: code 11");
    answer = () => found([1]);
    fireEvent.click(screen.getByRole("button", { name: "Try again" }));
    expect(await screen.findByRole("list", { name: "Hits" })).toBeInTheDocument();
  });
});

describe("the state of the index", () => {
  it("says how far a first build is, and offers a new search once it is done", async () => {
    state = { kind: "building", done: 620_000, last: 910_000 };
    draw();
    expect(await screen.findByText(/indexed up to message 620,000 of 910,000/)).toBeInTheDocument();
    await search("zebra");
    state = { kind: "complete" };
    expect(await screen.findByText(/made before the index was complete/, {}, { timeout: 3000 })).toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: "Search again" }));
    await waitFor(() => expect(asked).toHaveLength(2));
    await waitFor(() => expect(screen.queryByText(/made before the index was complete/)).toBeNull());
  });

  it("asks by itself again when the index was not open yet", async () => {
    answer = () => ({ kind: "not_yet" });
    draw();
    type("zebra");
    expect(await screen.findByText(/index is not open yet/)).toBeInTheDocument();
    answer = () => found([1]);
    expect(await screen.findByRole("list", { name: "Hits" }, { timeout: AGAIN_MS + ASK_AFTER_MS + 1000 })).toBeInTheDocument();
  });

  it("names the step it stands still at", async () => {
    state = { kind: "failed", step: "writing the index", code: "13" };
    draw();
    expect(await screen.findByText(/stands still at "writing the index" \(SQLite error 13\)/)).toBeInTheDocument();
  });
});

describe("the list and the reader", () => {
  it("moves by ↑ and ↓ from the field and opens the source by Enter", async () => {
    draw();
    await search("zebra");
    fireEvent.keyDown(field(), { key: "ArrowDown" });
    fireEvent.keyDown(field(), { key: "ArrowDown" });
    fireEvent.keyDown(field(), { key: "ArrowUp" });
    expect(listed()[1]).toHaveAttribute("aria-current", "true");
    expect(within(screen.getByRole("region", { name: "The hit" })).getByRole("heading")).toHaveTextContent("session 2Closed session");
    fireEvent.keyDown(field(), { key: "Enter" });
    await waitFor(() => expect(where()).toBe("/relay/sessions/s-2?at=2"));
    expect(screen.queryByRole("dialog")).toBeNull();
    // Opened again, it stands where it was left, without asking.
    fireEvent.click(screen.getByRole("button", { name: "find" }));
    expect(field()).toHaveValue("zebra");
    expect(listed()[1]).toHaveAttribute("aria-current", "true");
    expect(asked).toHaveLength(1);
  });

  it("opens nothing while a newer question is being asked", async () => {
    draw();
    await search("zebra");
    type("zebra crossing");
    fireEvent.keyDown(field(), { key: "Enter" });
    expect(screen.getByRole("button", { name: "Open source →" })).toBeDisabled();
    expect(where()).toBe("/relay");
  });

  it("closes by Escape", () => {
    draw();
    fireEvent.keyDown(field(), { key: "Escape" });
    expect(screen.queryByRole("dialog")).toBeNull();
  });

  it("steps through the matches of a hit", async () => {
    hits = [message(1)];
    whole[1] = { source: hits[0]!.source, sections: [{ field: null, body: { text: "zebra, **zebra** and zebra", marks: [{ from: 0, to: 5 }, { from: 9, to: 14 }, { from: 21, to: 26 }] } }] };
    draw();
    await search("zebra");
    expect(await screen.findByText("Match 1 of 3")).toBeInTheDocument();
    const reader = screen.getByRole("region", { name: "The hit" });
    const current = () => [...reader.querySelectorAll("mark")].map((m) => m.hasAttribute("data-current"));
    expect(current()).toEqual([true, false, false]);
    fireEvent.click(screen.getByRole("button", { name: "Next match" }));
    expect(current()).toEqual([false, true, false]);
    fireEvent.click(screen.getByRole("button", { name: "Previous match" }));
    fireEvent.click(screen.getByRole("button", { name: "Previous match" }));
    expect(screen.getByText("Match 3 of 3")).toBeInTheDocument();
    expect(current()).toEqual([false, false, true]);
  });

  it("shows a document's part, then all of it at the match he was at", async () => {
    const place = { kind: "document" as const, document: 7, slug: "plan", part: 1, parts: 2, heading: "Two" };
    documents = { "s-d": [{ id: 7, slug: "plan" }] };
    hits = [message(2 ** 40 + 7, { session: session("s-d"), place })];
    const row = hits[0]!.source.row;
    const [one, two] = ["# One\n\nzebra\n\n", "# Two\n\nzebra zebra"];
    whole[row] = { source: hits[0]!.source, sections: [{ field: null, body: { text: two, marks: [{ from: 7, to: 12 }, { from: 13, to: 18 }] } }] };
    const at = one.length;
    whole[-row] = {
      source: hits[0]!.source,
      sections: [{ field: null, body: { text: one + two, marks: [{ from: 7, to: 12 }, { from: at + 7, to: at + 12 }, { from: at + 13, to: at + 18 }] } }],
    };
    draw();
    await search("zebra");
    expect(screen.getByText(/Part 2 of 2, under “Two”/)).toBeInTheDocument();
    expect(await screen.findByText("Match 1 of 2")).toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: "Show the whole document" }));
    expect(await screen.findByText("Match 2 of 3")).toBeInTheDocument();
    // The second of the part is the third of the whole.
    fireEvent.click(screen.getByRole("button", { name: "Show only the part that matched" }));
    expect(await screen.findByText("Match 1 of 2")).toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: "Next match" }));
    fireEvent.click(screen.getByRole("button", { name: "Show the whole document" }));
    expect(await screen.findByText("Match 3 of 3")).toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: "Open source →" }));
    await waitFor(() => expect(where()).toBe("/relay/sessions/s-d?doc=plan"));
    expect(JSON.parse(screen.getByTestId("carried").textContent!)).toEqual({ docPlace: { heading: "Two", part: 1, parts: 2 } });
  });

  it("shows a card by its fields, and opens it where it waits or when it was decided", async () => {
    const place = { kind: "card" as const, status: "answered", picked: "yes", decided_by: "the user", decided_by_unknown: null };
    const row = 2 ** 41 + 9;
    hits = [message(row, { session: session("s-c"), who: "user", place })];
    const body = (text: string) => ({ text, marks: [] });
    whole[row] = {
      source: hits[0]!.source,
      sections: [
        { field: "question", body: { text: "zebra?", marks: [{ from: 0, to: 5 }] } },
        { field: "command", body: body("ls -l") },
        { field: "pick", body: body("yes") },
      ],
    };
    tray = [{ id: 8, choice_id: "c-8", status: "pending" }, { id: 9, choice_id: "c-9", status: "answered" }];
    draw();
    await search("zebra");
    expect(listed()[0]).toHaveTextContent("Decision · alpha · decided by you");
    expect(screen.getByText("Answered “yes” by the user.")).toBeInTheDocument();
    expect(await screen.findByRole("heading", { name: "Command" })).toBeInTheDocument();
    // It is a read: nothing in it answers a card.
    expect(within(screen.getByRole("dialog")).queryByRole("button", { name: /approve|reject|^yes|^no$|send|pause/i })).toBeNull();
    fireEvent.click(screen.getByRole("button", { name: "Open source →" }));
    await waitFor(() => expect(where()).toBe(`/relay/sessions/s-c?when=${hits[0]!.source.at}`));
    tray = [{ id: 9, choice_id: "c-9", status: "pending" }];
    fireEvent.click(screen.getByRole("button", { name: "find" }));
    fireEvent.click(screen.getByRole("button", { name: "Open source →" }));
    await waitFor(() => expect(where()).toBe("/relay?open=c-9"));
  });

  it("labels the stored reason for a withdrawal without presenting it as a pick", async () => {
    const place = { kind: "card" as const, status: "withdrawn", picked: null, decided_by: null, decided_by_unknown: null };
    const row = 2 ** 41 + 9;
    hits = [message(row, { session: session("s-c"), place })];
    whole[row] = { source: hits[0]!.source, sections: [
      { field: "question", body: { text: "zebra?", marks: [{ from: 0, to: 5 }] } },
      { field: "pick", body: { text: "withdrawn by bot-hq", marks: [] } },
    ] };
    draw();
    await search("zebra");
    expect(await screen.findByRole("heading", { name: "Withdrawal" })).toBeInTheDocument();
    expect(screen.queryByRole("heading", { name: "Picked" })).toBeNull();
    expect(screen.getByText("withdrawn by bot-hq")).toBeInTheDocument();
  });

  it("says a withdrawal in this clock and by name, and as it is stored where the match stands in it", async () => {
    const others = mockInvoke.getMockImplementation()!;
    mockInvoke.mockImplementation(async (command, args) =>
      command === "list_session_participants"
        ? [{ id: 1, slug: "hands", role_display_name: "HANDS", model_display_name: "Model A", turn_position: 0, participation_mode: "active", enabled: true, color: null, label: null }]
        : others(command, args),
    );
    const at = "2026-12-21T05:13:07.383Z";
    const stored = `withdrawn at ${at} by hands: withdraw_question`;
    const place = { kind: "card" as const, status: "withdrawn", picked: null, decided_by: null, decided_by_unknown: null };
    const [one, two] = [2 ** 41 + 9, 2 ** 41 + 10];
    hits = [one, two].map((row) => message(row, { session: session("s-c"), place }));
    const sections = (marks: { from: number; to: number }[]) => [
      { field: "question", body: { text: "zebra?", marks: [{ from: 0, to: 5 }] } },
      { field: "pick", body: { text: stored, marks } },
    ];
    whole[one] = { source: hits[0]!.source, sections: sections([]) };
    whole[two] = { source: hits[1]!.source, sections: sections([{ from: 0, to: 9 }]) };
    draw();
    await search("zebra");
    expect(await screen.findByText(`Withdrawn ${formatShort(at)} by HANDS · Model A`)).toBeInTheDocument();
    fireEvent.click(listed()[1]!);
    await waitFor(() => expect(screen.getByRole("heading", { name: "Withdrawal" }).nextElementSibling).toHaveTextContent(stored));
  });

  it("shows a file of the Library, which stands in no session", async () => {
    const place = { kind: "library" as const, file: 4, path: "ui/keys.md", part: 1, parts: 2, heading: "Keys" };
    hits = [
      message(2 ** 42 + 1, { session: null, place }),
      message(2 ** 42 + 2, { session: null, project: "_globals", place: { ...place, file: 5, path: "general-policy.yaml", parts: 1 } }, "# zebra: 1"),
    ];
    files = [
      { id: 4, project_id: "alpha", file_path: "ui/keys.md" },
      { id: 5, project_id: "_globals", file_path: "general-policy.yaml" },
    ];
    for (const { source, snippet } of hits) whole[source.row] = { source, sections: [{ field: null, body: { ...snippet, marks: [] } }] };
    draw();
    await search("zebra");
    expect(listed()[0]).toHaveTextContent(/^Library · alpha · .*ui\/keys\.md/);
    expect(listed()[0]).not.toHaveTextContent(/session|Closed/);
    expect(screen.getByText("In the Context Library, for alpha. Part 2 of 2, under “Keys”.")).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Search only this session" })).toBeNull();
    fireEvent.click(screen.getByRole("button", { name: "Show the whole file" }));
    expect(await screen.findByText(/The whole file as its index has it/)).toBeInTheDocument();
    // Settings are no Markdown: a comment is not a heading.
    fireEvent.click(listed()[1]!);
    expect(await screen.findByText("# zebra: 1", { selector: ".rl-findtext" })).toBeInTheDocument();
    expect(screen.getByText("In the Context Library, for every project.")).toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: "Open source →" }));
    await waitFor(() => expect(where()).toBe("/relay/classic/cl?project=_globals&file=general-policy.yaml"));
  });

  it("opens a document and a file by its number, whatever its shown name is, and nothing when it is gone", async () => {
    const part = { part: 0, parts: 1, heading: null };
    hits = [
      message(2 ** 40 + 1, { session: session("s-d"), place: { kind: "document", document: 7, slug: "about-<redacted>", ...part } }),
      message(2 ** 42 + 1, { session: null, place: { kind: "library", file: 4, path: "notes/<redacted>.md", ...part } }),
      message(2 ** 42 + 2, { session: null, place: { kind: "library", file: null, path: "unlisted.md", ...part } }),
    ];
    const openSource = () => fireEvent.click(screen.getByRole("button", { name: "Open source →" }));
    draw();
    await search("zebra");
    // Another one stands under the name that is shown.
    documents = { "s-d": [{ id: 8, slug: "about-<redacted>" }] };
    openSource();
    expect(await screen.findByText(/This document is no longer in its session. Search again./)).toBeInTheDocument();
    files = [{ id: 9, project_id: "alpha", file_path: "notes/<redacted>.md" }, { id: 10, project_id: "alpha", file_path: "unlisted.md" }];
    for (const n of [1, 2]) {
      fireEvent.click(listed()[n]!);
      await waitFor(() => expect(screen.queryByText(/Search again\./)).toBeNull());
      openSource();
      expect(await screen.findByText(/This file is no longer in the Context Library. Search again./)).toBeInTheDocument();
    }
    expect(where()).toBe("/relay");

    documents["s-d"]!.push({ id: 7, slug: "about-the-real-name" });
    files.push({ id: 4, project_id: "alpha", file_path: "notes/the-real-name.md" });
    fireEvent.click(listed()[0]!);
    openSource();
    await waitFor(() => expect(where()).toBe("/relay/sessions/s-d?doc=about-the-real-name"));
    fireEvent.click(screen.getByRole("button", { name: "find" }));
    fireEvent.click(listed()[1]!);
    openSource();
    await waitFor(() => expect(where()).toBe("/relay/classic/cl?project=alpha&file=notes%2Fthe-real-name.md"));
  });

  it("goes nowhere when another hit was picked, or the dialog closed, before the source was found", async () => {
    const part = { part: 0, parts: 1, heading: null };
    hits = [message(2 ** 42 + 1, { session: null, place: { kind: "library", file: 4, path: "notes.md", ...part } }), message(1)];
    const found = [{ id: 4, project_id: "alpha", file_path: "notes.md" }];
    draw();
    await search("zebra");
    const late = async (meanwhile: () => void) => {
      let answer!: (files: unknown) => void;
      const answers = vi.mocked(invoke).getMockImplementation()!;
      vi.mocked(invoke).mockImplementation((command, args) =>
        command === "cl_index_search" ? new Promise((r) => (answer = r)) : answers(command, args),
      );
      fireEvent.click(listed()[0]!);
      fireEvent.click(screen.getByRole("button", { name: "Open source →" }));
      await waitFor(() => expect(answer).toBeTypeOf("function"));
      meanwhile();
      await act(async () => answer(found));
      vi.mocked(invoke).mockImplementation(answers);
    };
    await late(() => fireEvent.click(listed()[1]!));
    expect(where()).toBe("/relay");
    expect(screen.getByRole("dialog", { name: "Find in record" })).toBeInTheDocument();
    await late(() => fireEvent.click(screen.getByRole("button", { name: /^Close/ })));
    expect(where()).toBe("/relay");
  });

  it("says so when the source has changed, and when a match is not drawn", async () => {
    hits = [message(1), message(2)];
    whole[1] = null;
    whole[2] = { source: hits[1]!.source, sections: [{ field: null, body: { text: "[docs](https://example.com/zebra)", marks: [{ from: 27, to: 32 }] } }] };
    draw();
    await search("zebra");
    expect(await screen.findByText(/has changed since it was indexed/)).toBeInTheDocument();
    fireEvent.click(listed()[1]!);
    expect(await screen.findByText(/What matched is not drawn here/)).toBeInTheDocument();
  });
});

describe("only a hand asks", () => {
  const run = (action: SnippetName, args: Record<string, unknown>) => (0, eval)(composeSnippet(action, args)) as { outcome: string };
  const typed = () => asked.map((a) => a.question.typed);
  const settle = () => act(() => new Promise((r) => setTimeout(r, ASK_AFTER_MS + 100)));
  let real: (e: Event) => boolean;
  beforeEach(async () => {
    real = (await vi.importActual<typeof import("./byHand")>("./byHand")).byHand;
  });

  it("trusts what the browser trusts, which is no event a script made", () => {
    expect(real(new Event("input", { bubbles: true }))).toBe(false);
    expect(real({ isTrusted: true } as Event)).toBe(true);
  });

  it("says that an empty date field means any day, where the engine draws today's date", async () => {
    draw();
    await search("zebra");
    const day = (label: string) => screen.getByLabelText(label).parentElement!;
    expect(day("From")).toHaveTextContent("any day");
    expect(day("to")).toHaveTextContent("any day");
    fireEvent.change(screen.getByLabelText("From"), { target: { value: "2026-12-20" } });
    expect(day("From")).not.toHaveTextContent("any day");
    expect(day("to")).toHaveTextContent("any day");
    // The words are drawn over a field whose own are not (`find.css`), and
    // change nothing of what is asked.
    expect(day("to")).toHaveClass("rl-anyday");
    expect(day("From")).not.toHaveClass("rl-anyday");
    await waitFor(() => expect(asked.at(-1)!.question).toMatchObject({ from: expect.any(Number), before: null }));
  });

  it("asks nothing when the window tools type, press or pick, and puts back what stood there", async () => {
    draw();
    await search("zebra");
    hands = real;
    act(() => void expect(run("type", { selector: ".rl-find input[role=searchbox]", text: "an agent's words" }).outcome).toBe("done"));
    expect(field()).toHaveValue("zebra");
    expect(screen.getByRole("alert")).toHaveTextContent("not done by hand");
    act(() => void run("press_key", { selector: ".rl-find input[role=searchbox]", key: "x" }));
    act(() => void run("type", { selector: ".rl-find select[aria-label=What]", text: "Documents" }));
    act(() => void run("type", { selector: ".rl-find input[type=date]", text: "2026-12-01" }));
    act(() => void run("click", { selector: ".rl-findtools button" }));
    expect(screen.getByRole("combobox", { name: "What" })).toHaveValue("");
    expect(screen.getByLabelText("From")).toHaveValue("");
    await settle();
    expect(typed()).toEqual(["zebra"]);
    expect(commands.filter((c) => c === "find_in_record")).toHaveLength(1);
  });

  it("sends nothing an agent wrote when a key follows text a script set", async () => {
    draw();
    const el = field();
    const set = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!;
    /** One key by hand, as the browser does it: told before, changed, told after. */
    const key = (letter: string) =>
      act(() => {
        el.dispatchEvent(new InputEvent("beforeinput", { bubbles: true, data: letter }));
        set.call(el, el.value + letter);
        el.dispatchEvent(new InputEvent("input", { bubbles: true, data: letter }));
      });
    // Set by the window tool, which says so…
    hands = real;
    act(() => void run("type", { selector: ".rl-find input[role=searchbox]", text: "an agent's words" }));
    hands = () => true;
    key("a");
    // …and set without a word.
    set.call(el, "an agent's words");
    key("b");
    expect(el).toHaveValue("ab");
    await settle();
    expect(typed()).toEqual(["ab"]);
  });

  it("lets a script use nothing of his list, and close it", async () => {
    answer = () => found([1, 2], { older: { message: 1, other_at: 0, other: 0 } });
    whole[1] = { source: hits[0]!.source, sections: [{ field: null, body: { text: "zebra zebra", marks: [{ from: 0, to: 5 }, { from: 6, to: 11 }] } }] };
    draw();
    await search("zebra");
    await screen.findByText("Match 1 of 2");
    const before = commands.length;
    hands = real;
    const press = (key: string) => act(() => void run("press_key", { selector: ".rl-find input[role=searchbox]", key }));
    const click = (name: string) => fireEvent.click(screen.getByRole("button", { name }));
    fireEvent.click(listed()[1]!);
    expect(screen.getByRole("alert")).toHaveTextContent("not done by hand");
    press("ArrowDown");
    press("Enter");
    click("More hits");
    click("Next match");
    click("Search only this session");
    click("Open source →");
    await settle();
    expect(commands.slice(before)).toEqual([]);
    expect(listed()[0]).toHaveAttribute("aria-current", "true");
    expect(screen.getByText("Match 1 of 2")).toBeInTheDocument();
    expect(where()).toBe("/relay");
    // The same by hand.
    hands = () => true;
    click("Next match");
    expect(screen.getByText("Match 2 of 2")).toBeInTheDocument();
    press("ArrowDown");
    expect(listed()[1]).toHaveAttribute("aria-current", "true");
    hands = real;
    click("Close Esc");
    expect(screen.queryByRole("dialog")).toBeNull();
  });

  it("keeps his question for him, and shows a script that opens it none", async () => {
    const router = createMemoryRouter([{ path: "relay/*", element: <RelayApp classicPages={[]} /> }], { initialEntries: ["/relay/records"] });
    render(
      <QueryClientProvider client={new QueryClient({ defaultOptions: { queries: { retry: false } } })}>
        <RouterProvider router={router} />
      </QueryClientProvider>,
    );
    const slash = () => fireEvent.keyDown(window, { key: "/" });
    await screen.findByRole("button", { name: /^Find in record/ });
    slash();
    await search("zebra");
    fireEvent.keyDown(field(), { key: "Escape" });
    expect(screen.queryByRole("dialog")).toBeNull();
    slash();
    expect(field()).toHaveValue("zebra");
    expect(listed()).toHaveLength(3);
    // A script that opens it while it is open changes nothing.
    hands = real;
    fireEvent.click(screen.getByRole("button", { name: /^Find in record/, hidden: true }));
    expect(field()).toHaveValue("zebra");
    fireEvent.keyDown(field(), { key: "Escape" });
    for (const open of [slash, () => fireEvent.click(screen.getByRole("button", { name: /^Find in record/ }))]) {
      open();
      expect(field()).toHaveValue("");
      expect(screen.queryByRole("list", { name: "Hits" })).toBeNull();
      fireEvent.keyDown(field(), { key: "Escape" });
    }
    hands = () => true;
    slash();
    expect(field()).toHaveValue("");
  });

  it("takes no question from the address or from storage, and keeps none there", async () => {
    window.history.pushState({}, "", "/relay?find=zebra&q=zebra&typed=zebra");
    draw();
    await settle();
    expect(asked).toEqual([]);
    await search("zebra");
    expect(JSON.stringify([{ ...localStorage }, { ...sessionStorage }])).not.toContain("zebra");
    window.history.pushState({}, "", "/");
  });
});

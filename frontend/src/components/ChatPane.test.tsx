import { cleanup, render, screen, fireEvent, act, waitFor } from "@testing-library/react";
import { describe, it, expect, vi, afterAll, beforeEach } from "vitest";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { invoke } from "@tauri-apps/api/core";
import { ChatPane, type ReadingPlace } from "./ChatPane";
import { CHAT_KEPT, useChatStore } from "../stores/chat";
import type { AgentMessage } from "../lib/bindings";

// The virtualizer observes the scroll element; jsdom has no ResizeObserver.
const observed = new Map<Element, Set<(height?: number) => void>>();
class ResizeObserverStub {
  constructor(private readonly told: (entries: unknown[], observer: unknown) => void) {}
  private readonly runs = new Set<(height?: number) => void>();
  observe(el: Element) {
    const run = (height?: number) =>
      this.told(height === undefined ? [] : [{ target: el, borderBoxSize: [{ inlineSize: 800, blockSize: height }] }], this);
    this.runs.add(run);
    observed.set(el, (observed.get(el) ?? new Set()).add(run));
  }
  unobserve() {}
  disconnect() {
    observed.forEach((of) => this.runs.forEach((run) => of.delete(run)));
  }
}
/** The browser's word that `el` has another size now: for a row, its height. */
const resized = (el: Element, height?: number) => act(() => observed.get(el)?.forEach((run) => run(height)));
vi.stubGlobal("ResizeObserver", ResizeObserverStub);

// jsdom elements measure 0×0, which makes the virtualizer compute an empty
// visible range and mount nothing. virtual-core reads the scroll viewport
// from offsetWidth/offsetHeight and row sizes from getBoundingClientRect —
// stub both so rows mount and measure.
Object.defineProperty(HTMLElement.prototype, "offsetHeight", {
  configurable: true,
  get: () => 600,
});
Object.defineProperty(HTMLElement.prototype, "offsetWidth", {
  configurable: true,
  get: () => 800,
});
vi.spyOn(Element.prototype, "getBoundingClientRect").mockReturnValue({
  width: 800,
  height: 60,
  top: 0,
  left: 0,
  bottom: 60,
  right: 800,
  x: 0,
  y: 0,
  toJSON: () => ({}),
} as DOMRect);

function msg(
  id: number,
  content: string,
  kind: AgentMessage["kind"] = "text",
  author = "hands",
): AgentMessage {
  return {
    id,
    session_id: "s1",
    author,
    kind,
    content,
    created_at: "2026-07-18T00:00:00Z",
  } as AgentMessage;
}

const initialMessages: AgentMessage[] = [
  msg(1, "hello one"),
  msg(2, "hello two", "text", "eyes"),
  msg(3, JSON.stringify({ name: "Bash", input: { command: "ls -la" } }), "tool_use"),
];

/**
 * The session's roster, as `list_session_participants` returns it (rc3 D10).
 * Two participants sharing a role, with different models — the configuration
 * the user could not tell apart until the agents said so.
 */
const PARTICIPANTS = [
  {
    id: 1,
    slug: "hands",
    role_display_name: "HANDS",
    model_display_name: "Claude Opus 5",
    turn_position: 0,
    participation_mode: "active",
    enabled: true,
  },
  {
    id: 2,
    slug: "eyes",
    role_display_name: "EYES",
    model_display_name: "DeepSeek R2",
    turn_position: 1,
    participation_mode: "active",
    enabled: true,
  },
];

/** The default backend for these tests; restored before each one so a test
 *  that swaps it (to stage a different roster) cannot leak into the next. */
const defaultInvoke = (cmd: string) => {
  if (cmd === "get_session_messages") return Promise.resolve(initialMessages);
  if (cmd === "list_session_participants") return Promise.resolve(PARTICIPANTS);
  return Promise.resolve([]);
};

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn() }));

// Capture event handlers so tests can push live batches like the backend does.
const eventHandlers: Record<string, (ev: { payload: unknown }) => void> = {};
vi.mock("@tauri-apps/api/event", () => ({
  listen: vi.fn((name: string, cb: (ev: { payload: unknown }) => void) => {
    eventHandlers[name] = cb;
    return Promise.resolve(() => {
      delete eventHandlers[name];
    });
  }),
}));

function renderPane(props: Partial<Parameters<typeof ChatPane>[0]> = {}) {
  const qc = new QueryClient({
    defaultOptions: { queries: { retry: false } },
  });
  return render(
    <QueryClientProvider client={qc}>
      <ChatPane sessionId="s1" {...props} />
    </QueryClientProvider>,
  );
}

// The virtualizer answers a scroll with a timer of 150 ms, and a pane that goes
// does not clear it. What it then tells React needs a `window`, so none may be
// left when this file's goes. This timer is asked for later and for longer: it
// fires after every one of them, however slow the machine is.
afterAll(() => new Promise<void>((done) => void setTimeout(done, 151)));

describe("ChatPane", () => {
  beforeEach(() => {
    // The zustand store is module-global — reset between tests.
    useChatStore.setState({ messages: {}, watermarks: {} });
    vi.mocked(invoke).mockImplementation(defaultInvoke);
  });

  it("renders the fetched history", async () => {
    renderPane();
    expect(await screen.findByText("hello one")).toBeInTheDocument();
    expect(screen.getByText("hello two")).toBeInTheDocument();
    // The tool_use row renders as a collapsed pill, not raw JSON.
    expect(screen.getByText(/Bash/)).toBeInTheDocument();
  });

  it("folds a long notice to its first line only where it is asked to, and opens it whole", async () => {
    const long = `⚠ the window was compacted\n\n${"what was kept. ".repeat(40)}the end`;
    vi.mocked(invoke).mockImplementation((cmd: string) =>
      Promise.resolve(
        cmd === "get_session_messages"
          ? [msg(1, long, "system_notice", "user"), msg(2, "a short notice", "system_notice", "user")]
          : [],
      ),
    );
    const { unmount } = renderPane();
    expect(await screen.findByText(/the end/)).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: /notice/ })).toBeNull();
    unmount();

    renderPane({ foldNotices: true });
    expect(await screen.findByText("the window was compacted")).toBeInTheDocument();
    expect(screen.queryByText(/the end/)).toBeNull();
    fireEvent.click(screen.getByRole("button", { name: "show the whole notice" }));
    expect(screen.getByText(/the end/)).toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: "show less" }));
    expect(screen.queryByText(/the end/)).toBeNull();
  });

  it.each([true, false])("gives a notice its time and draws its code, on Relay's page alone (there: %s)", async (foldNotices) => {
    const at = new Date(Date.now() - 5 * 60_000).toISOString();
    const long = `Delegated message from driver of s-drv:\n\nRead \`plan.md\` first, then ${"go on and ".repeat(16)}run \`cargo test --all-features --locked\`.`;
    const rows = [msg(1, long, "system_notice", "user"), msg(2, "⚠ `plan.md` is gone", "system_notice", "user")].map((m) => ({ ...m, created_at: at }));
    vi.mocked(invoke).mockImplementation((cmd: string) => (cmd === "get_session_messages" ? Promise.resolve(rows) : defaultInvoke(cmd)));
    renderPane({ foldNotices });
    const row = (await screen.findByText(/first, then go on/)).closest("div")!;
    const short = screen.getByText(/is gone/).closest("div")!;
    const code = (el: Element) => [...el.querySelectorAll("code")].map((c) => c.textContent);
    if (!foldNotices) {
      expect([row, short].map((el) => el.querySelector("time"))).toEqual([null, null]);
      expect([...code(row), ...code(short)]).toEqual([]);
      return;
    }
    expect([row, short].map((el) => el.querySelector("time")?.textContent)).toEqual(["5m ago", "5m ago"]);
    expect(row).toHaveTextContent(/^5m ago From a Driver: Read plan\.md first/);
    // The second one's other half was cut off with the end of the line.
    expect(code(row)[0]).toBe("plan.md");
    expect(code(row)[1]).toMatch(/^cargo .*…$/);
    expect(row).not.toHaveTextContent("`");
    expect(code(short)).toEqual(["plan.md"]);
    expect(short).toHaveClass("text-warning");
    // Opened, it keeps its time and is read as it is stored.
    fireEvent.click(screen.getByRole("button", { name: "show the whole notice" }));
    const whole = screen.getByText(/--locked/).closest("div")!;
    expect(whole).toHaveTextContent("`cargo test --all-features --locked`.");
    expect(whole.querySelector("time")).toHaveTextContent("5m ago");
  });

  it.each([true, false])("keeps a notice that warns yellow, folded or whole, and calls its participant by name (folded: %s)", async (foldNotices) => {
    const long = `⚠ hands's context was compacted\n\nhands works from a summary. ${"More of it. ".repeat(30)}`;
    const relayed = "Delegated message from driver of s-drv:\n\nhands's work is done\nhands now rests";
    vi.mocked(invoke).mockImplementation((cmd: string) => {
      if (cmd === "get_session_messages") return Promise.resolve([msg(1, long, "system_notice", "user"), msg(2, relayed, "system_notice", "user")]);
      return defaultInvoke(cmd);
    });
    renderPane({ foldNotices });
    const row = await screen.findByText(/HANDS's context was compacted/);
    expect(row).toHaveClass("text-warning");
    // A Driver's message is no warning, and its words are its own.
    const message = screen.getByText(foldNotices ? "From a Driver: hands's work is done" : /hands now rests/);
    expect(message).not.toHaveClass("text-warning");
    if (!foldNotices) {
      expect(row).toHaveTextContent(/HANDS's context was compacted hands works from a summary\./);
      return;
    }
    // Opened, both are read as they are stored.
    for (const button of screen.getAllByRole("button", { name: "show the whole notice" })) fireEvent.click(button);
    expect(await screen.findByText(/hands's context was compacted/)).toHaveClass("text-warning");
    expect(screen.getByText(/Delegated message from driver of s-drv:/)).toHaveTextContent("hands's work is done hands now rests");
  });

  it("draws a participant's change of model calm and named, and folded only where notices are", async () => {
    const change =
      'eyes now uses Model 6.2 (codex). Capabilities: ["read_channel","run_bash"]. This starts a fresh runtime with bounded session excerpts; saved history remains available.';
    const effort = "hands now uses high effort in the same conversation.";
    vi.mocked(invoke).mockImplementation((cmd: string) => {
      if (cmd === "get_session_messages")
        return Promise.resolve([msg(1, change, "system_notice", "user"), msg(2, effort, "system_notice", "user"), msg(3, "⚠ a limit", "system_notice", "user")]);
      return defaultInvoke(cmd);
    });
    // The classic interface: whole, by its name too, and as calm.
    const { unmount } = renderPane();
    for (const text of [change.replace("eyes", "EYES"), effort.replace("hands", "HANDS")])
      expect(await screen.findByText(text)).not.toHaveClass("text-warning");
    expect(screen.queryByRole("button", { name: /notice/ })).toBeNull();
    unmount();

    renderPane({ foldNotices: true });
    const line = await screen.findByText("EYES now uses Model 6.2 (codex).");
    expect(line).not.toHaveClass("text-warning");
    expect(line.querySelector("svg")).toBeNull();
    expect(screen.getByText("HANDS now uses high effort in the same conversation.")).not.toHaveClass("text-warning");
    // What is no such change stays as it is drawn.
    expect(screen.getByText("a limit")).toHaveClass("text-warning");
    // The one with more to read opens; the short one has nothing behind it.
    fireEvent.click(screen.getByRole("button", { name: "show the whole notice" }));
    expect(screen.getByText(change)).not.toHaveClass("text-warning");
  });

  it("names no model above a participant's last change of model, only where notices are folded", async () => {
    const to = (slug: string, model: string) => `${slug} now uses ${model} (codex). Capabilities: ["read_channel"]. This starts a fresh runtime.`;
    const notice = (id: number, content: string) => msg(id, content, "system_notice", "user");
    const newest = [
      msg(202, "said before both", "text", "eyes"),
      msg(203, JSON.stringify({ name: "Bash", input: { command: "ls" } }), "tool_use", "eyes"),
      msg(204, "the other's", "text", "hands"),
      msg(205, "(passed — nothing to add this round)", "text", "eyes"),
      notice(206, to("eyes", "Model 6.1")),
      msg(207, "said between them", "text", "eyes"),
      notice(208, to("eyes", "DeepSeek R2")),
      notice(209, "hands now uses high effort in the same conversation."),
      msg(210, "said since", "text", "eyes"),
      // Quoted by somebody, it changes nothing.
      msg(211, to("hands", "Model 9"), "text", "hands"),
    ];
    vi.mocked(invoke).mockImplementation((cmd: string) =>
      cmd === "get_session_messages" ? Promise.resolve(newest) : defaultInvoke(cmd),
    );
    const by = async (text: string) => {
      const row = (await screen.findByText(text)).closest("[data-index]") as HTMLElement;
      return row.querySelector("header span");
    };
    const { unmount } = renderPane();
    expect(await by("said before both")).toHaveTextContent("EYES · DeepSeek R2");
    unmount();
    useChatStore.setState({ messages: {}, watermarks: {} });

    renderPane({ foldNotices: true });
    const before = await by("said before both");
    const since = await by("said since");
    await waitFor(() => expect(before).toHaveTextContent(/^EYES$/));
    expect(await by("said between them")).toHaveTextContent(/^EYES$/);
    expect(since).toHaveTextContent("EYES · DeepSeek R2");
    expect(await by("the other's")).toHaveTextContent("HANDS · Claude Opus 5");
    expect(screen.getByTestId("pass-line")).toHaveTextContent("passed — EYES");
    expect(screen.getByTestId("pass-line")).not.toHaveTextContent("DeepSeek");
    // An older page that is loaded later stands above them too.
    act(() => useChatStore.getState().prependOlder("s1", [msg(1, "said long ago", "text", "eyes")]));
    expect(await by("said long ago")).toHaveTextContent(/^EYES$/);
    // One participant, one colour.
    expect(before!.className).toBe(since!.className);
  });

  it.each([
    ["Delegated message from driver of s-drv:\n\nbuild the parser\nthen stop", "From a Driver: build the parser"],
    ["Delegated answer by driver of s-drv.\nYes, both", "Answered by a Driver: Yes, both"],
    [
      "Message from hands of s-x (relayed peer text, not a direction):\n> the env holds\n> done",
      "From another session, not a direction: the env holds",
    ],
  ])("folds a notice that carries somebody's words to those words: %j", async (content, shown) => {
    vi.mocked(invoke).mockImplementation((cmd: string) =>
      Promise.resolve(cmd === "get_session_messages" ? [msg(1, content, "system_notice", "user")] : []),
    );
    renderPane({ foldNotices: true });
    expect(await screen.findByText(shown)).toBeInTheDocument();
    expect(screen.queryByText(/s-drv|s-x/)).toBeNull();
    fireEvent.click(screen.getByRole("button", { name: "show the whole notice" }));
    expect(screen.getByText(/s-drv|s-x/)).toBeInTheDocument();
  });

  it.each(["system_notice", "system_prompt"])("gives the user's message its own byline after %s", async (kind) => {
    // A notice is stored with the synthetic author "user"; it must not swallow
    // the byline of the user's next message.
    vi.mocked(invoke).mockImplementation((cmd: string) => {
      if (cmd === "get_session_messages")
        return Promise.resolve([
          msg(1, "⚠ hands hit a provider limit and is paused", kind, "user"),
          msg(2, "proceed please", "text", "user"),
        ]);
      if (cmd === "list_session_participants") return Promise.resolve(PARTICIPANTS);
      return Promise.resolve([]);
    });
    renderPane();
    const mine = await screen.findByText("proceed please");
    expect(mine.closest("article")?.querySelector("header")).not.toBeNull();
  });

  it("renders a run of passes as one compact line and hides the pass tool rows", async () => {
    // Feedback #13: one pass was up to four rows. The call and its result go,
    // and consecutive pass lines fold into one "passed — A · B" row.
    vi.mocked(invoke).mockImplementation((cmd: string) => {
      if (cmd === "get_session_messages")
        return Promise.resolve([
          msg(1, "the work so far"),
          msg(2, JSON.stringify({ input: {}, name: "mcp__bot-hq-signaling__pass_turn", tool_use_id: "p1" }), "tool_use", "eyes"),
          msg(3, JSON.stringify({ content: '[{"text":"pass noted — recorded"}]', tool_use_id: "p1" }), "tool_result", "eyes"),
          msg(4, "(passed — nothing to add this round)", "text", "eyes"),
          msg(5, "(passed — nothing to add this round)", "text", "hands"),
        ]);
      if (cmd === "list_session_participants") return Promise.resolve(PARTICIPANTS);
      return Promise.resolve([]);
    });
    renderPane();
    const line = await screen.findByTestId("pass-line");
    expect(line).toHaveTextContent("passed — EYES · DeepSeek R2 · HANDS · Claude Opus 5");
    expect(screen.queryByText("(passed — nothing to add this round)")).toBeNull();
    expect(screen.queryByText(/pass_turn/)).toBeNull();
    expect(screen.getByText("the work so far")).toBeInTheDocument();
  });

  it("bylines each message as ROLE · Model, resolved through the roster", async () => {
    // rc3 D10, tested as ONE chain: the stored `author` slug goes through
    // `list_session_participants` and comes out as the rendered byline. Pinning
    // the lookup and the render separately would not catch a pane that renders
    // the slug it holds instead of the label it resolved.
    renderPane();
    await screen.findByText("hello one");

    // Two rows carry the `hands` slug (a text message and a tool call), so
    // findAll — one byline per ungrouped header.
    expect(
      (await screen.findAllByText("HANDS · Claude Opus 5")).length,
    ).toBeGreaterThan(0);
    expect(screen.getByText("EYES · DeepSeek R2")).toBeInTheDocument();
    // The slug is an internal key; it must not reach the screen.
    expect(screen.queryByText("hands")).toBeNull();
    expect(screen.queryByText("eyes")).toBeNull();
  });

  it("keeps two participants of the SAME role apart", async () => {
    // The live complaint: "I accidentally set the two agents to EYES + EYES,
    // there's no way for me to know that until they explicitly said in the
    // session". Same role — the byline has to distinguish them.
    //
    // Two things do it now. The model differs here, which was the original fix;
    // rc3 D20 added the ORDINAL, which is what covers the harder case the user
    // hit later — same role AND same model, where the model told them nothing:
    // "for the 2 reviewers, i don't know which is which".
    vi.mocked(invoke).mockImplementation((cmd: string) => {
      if (cmd === "get_session_messages")
        return Promise.resolve([
          msg(1, "first reviewer speaks", "text", "eyes"),
          msg(2, "second reviewer speaks", "text", "eyes-2"),
        ]);
      if (cmd === "list_session_participants")
        return Promise.resolve([
          { ...PARTICIPANTS[1], id: 1, slug: "eyes", model_display_name: "Claude Opus 5" },
          { ...PARTICIPANTS[1], id: 2, slug: "eyes-2", model_display_name: "DeepSeek R2" },
        ]);
      return Promise.resolve([]);
    });

    renderPane();
    await screen.findByText("first reviewer speaks");
    expect(await screen.findByText("EYES · Claude Opus 5")).toBeInTheDocument();
    expect(screen.getByText("EYES-2 · DeepSeek R2")).toBeInTheDocument();
  });

  it("keeps them apart even on the SAME model, which the byline could not before", async () => {
    // rc3 D20, and the case that has no other signal: one role, one model, two
    // participants. Before the ordinal both bylines read `EYES · DeepSeek V4
    // Pro` — identical strings, and `authorColor` hashes the string, so
    // identical colours too.
    vi.mocked(invoke).mockImplementation((cmd: string) => {
      if (cmd === "get_session_messages")
        return Promise.resolve([
          msg(1, "first reviewer speaks", "text", "eyes"),
          msg(2, "second reviewer speaks", "text", "eyes-2"),
        ]);
      if (cmd === "list_session_participants")
        return Promise.resolve([
          { ...PARTICIPANTS[1], id: 1, slug: "eyes", model_display_name: "DeepSeek V4 Pro" },
          { ...PARTICIPANTS[1], id: 2, slug: "eyes-2", model_display_name: "DeepSeek V4 Pro" },
        ]);
      return Promise.resolve([]);
    });

    renderPane();
    await screen.findByText("first reviewer speaks");
    expect(await screen.findByText("EYES · DeepSeek V4 Pro")).toBeInTheDocument();
    expect(screen.getByText("EYES-2 · DeepSeek V4 Pro")).toBeInTheDocument();
  });

  it("attributes a row the roster cannot back WITHOUT printing its slug", async () => {
    // A legacy row, or a participant that has left. rc3 D10 keeps these
    // renderable on purpose — "brian and rain's history can be legacy data" —
    // and every legacy row carries `author = 'brian'` / `'rain'`, so printing
    // the slug here put the two removed names straight back on screen.
    vi.mocked(invoke).mockImplementation((cmd: string) => {
      if (cmd === "get_session_messages")
        return Promise.resolve([msg(1, "orphan line", "text", "brian")]);
      if (cmd === "list_session_participants") return Promise.resolve([]);
      return Promise.resolve([]);
    });

    renderPane();
    // The line survives, attributed…
    expect(await screen.findByText("orphan line")).toBeInTheDocument();
    expect(await screen.findByText("Unknown participant")).toBeInTheDocument();
    // …and the stored agent name does not reach the screen.
    expect(screen.queryByText(/^brian$/i)).toBeNull();
  });

  it("never renders a BLANK byline, even for a row with no author at all", async () => {
    // `authorLabel` answers "" for an empty author, which is the one input that
    // reaches the header's own fallback. An empty byline would read as part of
    // the previous message rather than as an unattributed one.
    vi.mocked(invoke).mockImplementation((cmd: string) => {
      if (cmd === "get_session_messages")
        return Promise.resolve([msg(1, "authorless line", "text", "")]);
      if (cmd === "list_session_participants") return Promise.resolve([]);
      return Promise.resolve([]);
    });

    renderPane();
    expect(await screen.findByText("authorless line")).toBeInTheDocument();
    expect(screen.getByText("Unknown participant")).toBeInTheDocument();
  });

  it("appends live batches for this session and ignores other sessions", async () => {
    renderPane();
    await screen.findByText("hello one");
    act(() => {
      eventHandlers["agent:messages:batch"]?.({
        payload: [
          msg(4, "late message"),
          { ...msg(5, "foreign message"), session_id: "OTHER" },
        ],
      });
    });
    expect(await screen.findByText("late message")).toBeInTheDocument();
    expect(screen.queryByText("foreign message")).not.toBeInTheDocument();
  });

  it("has every row after it is closed and opened again at once: one that came live, and one that came while it was closed", async () => {
    let stored = [...initialMessages];
    vi.mocked(invoke).mockImplementation((cmd: string) => (cmd === "get_session_messages" ? Promise.resolve([...stored]) : defaultInvoke(cmd)));
    // As the app has it: an answer of the last seconds is fresh.
    const client = new QueryClient({ defaultOptions: { queries: { retry: false, staleTime: 5_000 } } });
    const draw = () =>
      render(
        <QueryClientProvider client={client}>
          <ChatPane sessionId="s1" />
        </QueryClientProvider>,
      );
    const first = draw();
    await screen.findByText("hello one");
    stored.push(msg(20, "came live"));
    act(() => eventHandlers["agent:messages:batch"]?.({ payload: [msg(20, "came live")] }));
    await screen.findByText("came live");
    first.unmount();

    // It stands there at once, before any read has answered.
    const second = draw();
    expect(screen.getByText("came live")).toBeInTheDocument();
    await waitFor(() => expect(client.isFetching()).toBe(0));
    second.unmount();

    stored = [...stored, msg(21, "came while it was closed")];
    draw();
    expect(await screen.findByText("came while it was closed")).toBeInTheDocument();
    expect(useChatStore.getState().messages.s1.map((m) => m.id)).toEqual([1, 2, 3, 20, 21]);
  });

  it.each([
    ["under way, is closed and opened again", true, false],
    ["under way, is left for another session's and drawn again", false, false],
    ["answered a moment ago, is left for another session's and drawn again", false, true],
  ])(
    "has the rows that came while nobody listened when a chat whose read is %s",
    async (_, closes, answered) => {
      let stored = [...initialMessages];
      const answers: (() => void)[] = [];
      vi.mocked(invoke).mockImplementation((cmd: string, args?: unknown) => {
        if (cmd !== "get_session_messages") return defaultInvoke(cmd);
        if ((args as { sessionId: string }).sessionId !== "s1") return Promise.resolve([]);
        // As it stood when it was asked for, and told later.
        const snapshot = [...stored];
        return new Promise((done) => void answers.push(() => done(snapshot)));
      });
      const client = new QueryClient({ defaultOptions: { queries: { retry: false, staleTime: 5_000 } } });
      const pane = (sessionId: string) => (
        <QueryClientProvider client={client}>
          <ChatPane sessionId={sessionId} />
        </QueryClientProvider>
      );
      const first = render(pane("s1"));
      await waitFor(() => expect(answers).toHaveLength(1));
      if (answered) {
        answers[0]();
        await screen.findByText("hello one");
      }
      if (closes) first.unmount();
      else first.rerender(pane("s2"));
      stored = [...stored, msg(21, "came while nobody listened")];
      if (closes) render(pane("s1"));
      else first.rerender(pane("s1"));
      await act(async () => answers[0]());
      await waitFor(() => expect(answers).toHaveLength(2));
      await act(async () => answers[1]());
      expect(await screen.findByText("came while nobody listened")).toBeInTheDocument();
    },
  );

  it("keeps a row that comes live while its page is read", async () => {
    let answer!: (rows: AgentMessage[]) => void;
    vi.mocked(invoke).mockImplementation((cmd: string) =>
      cmd === "get_session_messages" ? new Promise((done) => void (answer = done as typeof answer)) : defaultInvoke(cmd),
    );
    renderPane();
    act(() => eventHandlers["agent:messages:batch"]?.({ payload: [msg(20, "came live")] }));
    await act(async () => answer(initialMessages));
    expect(await screen.findByText("hello one")).toBeInTheDocument();
    expect(screen.getByText("came live")).toBeInTheDocument();
  });

  it("joins no older page to a newer first page than the one it was asked before", async () => {
    const page = (from: number, to: number) => Array.from({ length: to - from + 1 }, (_, i) => msg(from + i, `line ${from + i}`));
    let last = 400;
    const older: ((rows: AgentMessage[]) => void)[] = [];
    const asked: number[] = [];
    vi.mocked(invoke).mockImplementation((cmd: string, args?: unknown) => {
      if (cmd !== "get_session_messages") return defaultInvoke(cmd);
      const before = (args as { beforeId?: number }).beforeId;
      if (before === undefined) return Promise.resolve(page(last - 300, last));
      asked.push(before);
      return new Promise((done) => void older.push(done as (rows: AgentMessage[]) => void));
    });
    const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
    render(
      <QueryClientProvider client={client}>
        <ChatPane sessionId="s1" place={{ at: { row: 40, offset: 10 } }} />
      </QueryClientProvider>,
    );
    await waitFor(() => expect(asked).toEqual([101]));
    last = 700;
    await act(() => client.refetchQueries({ queryKey: ["get_session_messages"] }));
    await waitFor(() => expect(useChatStore.getState().messages.s1[0].id).toBe(401));
    await act(async () => older[0](page(1, 100)));
    await waitFor(() => expect(asked).toEqual([101, 401]));
    await act(async () => older[1](page(101, 400)));
    expect(useChatStore.getState().messages.s1.map((m) => m.id)).toEqual(page(101, 700).map((m) => m.id));
  });

  it("mounts on the newest page and loads older rows on demand (round 8, N2)", async () => {
    // A 3,412-row session used to be pulled whole across IPC on every mount.
    // The mount read asks for CHAT_PAGE + 1 (the extra row is a PROBE, trimmed
    // before the store sees it); a full probe shows the "Load older" button;
    // the next page is asked for BEFORE the oldest held id and is prepended,
    // and a short probe hides the button. Exactly 2 × CHAT_PAGE rows is the
    // case a "full page ⇒ more" heuristic got wrong (one dud click); the
    // probe gets it right: two pages, then no button.
    const { CHAT_PAGE } = await import("../stores/chat");
    const row = (id: number) => ({ ...msg(id, `row ${id}`, "text"), id });
    const total = CHAT_PAGE * 2;
    const calls: Array<Record<string, unknown> | undefined> = [];
    vi.mocked(invoke).mockImplementation((cmd: string, args?: unknown) => {
      if (cmd === "get_session_messages") {
        const a = args as { limit?: number; beforeId?: number | null } | undefined;
        calls.push(a);
        const before = a?.beforeId ?? total + 1;
        const limit = a?.limit ?? total;
        const ids = [];
        for (let id = before - 1; id >= 1 && ids.length < limit; id--) ids.push(id);
        return Promise.resolve(ids.reverse().map(row));
      }
      if (cmd === "list_session_participants") return Promise.resolve(PARTICIPANTS);
      return Promise.resolve([]);
    });
    renderPane();
    // The mount read asks for the probe…
    await waitFor(() => expect(calls[0]?.limit).toBe(CHAT_PAGE + 1));
    const older = await screen.findByRole("button", { name: /older/i });
    // …and the store holds exactly one page (probe trimmed), ending at the newest row.
    expect(useChatStore.getState().messages["s1"]).toHaveLength(CHAT_PAGE);
    expect(useChatStore.getState().messages["s1"]?.[CHAT_PAGE - 1].id).toBe(total);
    // The button describes the action, not a count it cannot know.
    expect(older.textContent).toBe(`Load ${CHAT_PAGE} older`);
    fireEvent.click(older);
    await waitFor(() =>
      expect(useChatStore.getState().messages["s1"]).toHaveLength(CHAT_PAGE * 2),
    );
    // Asked for the page BEFORE the oldest held id, with the probe, prepended in order.
    expect(calls[1]?.beforeId).toBe(total - CHAT_PAGE + 1);
    expect(calls[1]?.limit).toBe(CHAT_PAGE + 1);
    expect(useChatStore.getState().messages["s1"]?.[0].id).toBe(1);
    // Exactly two pages existed: the second probe came back short, so the
    // button is gone without a dud click.
    await waitFor(() =>
      expect(screen.queryByRole("button", { name: /older/i })).not.toBeInTheDocument(),
    );
  });

  it("offers to view the file a tool call names — from its args, never its prose (round 8)", async () => {
    // issues.md #1's second half: the file viewer existed and was wired to the
    // gate card only. A Read's `file_path`, a Bash file argument, get a View
    // button; a command with no file argument, and prose, do not.
    const onViewFile = vi.fn();
    renderPane({ onViewFile });
    await screen.findByText("hello one");
    act(() => {
      eventHandlers["agent:messages:batch"]?.({
        payload: [
          msg(
            20,
            JSON.stringify({
              name: "Read",
              input: { file_path: "/repo/src/lib.rs" },
              tool_use_id: "t-read",
            }),
            "tool_use",
          ),
          msg(
            21,
            JSON.stringify({
              name: "Bash",
              input: { command: "cat --file /tmp/pr-body.md" },
              tool_use_id: "t-cat",
            }),
            "tool_use",
          ),
          msg(22, "see /repo/src/lib.rs for details", "text"),
        ],
      });
    });
    // The three calls are one burst; opened, each call carries its own link.
    fireEvent.click(await screen.findByRole("button", { name: /3 tools/ }));
    const readBtn = await screen.findByRole("button", { name: "View lib.rs" });
    fireEvent.click(readBtn);
    expect(onViewFile).toHaveBeenCalledWith("/repo/src/lib.rs");
    fireEvent.click(screen.getByRole("button", { name: "View pr-body.md" }));
    expect(onViewFile).toHaveBeenCalledWith("/tmp/pr-body.md");
    // The seeded `ls -la` Bash row and the prose row offer nothing.
    expect(screen.getAllByRole("button", { name: /^View / })).toHaveLength(2);
  });

  it("labels an unanswered call in Relay without claiming the job runs", async () => {
    renderPane({ pendingToolLabel: "Awaiting tool result" });
    await screen.findByText("hello one");
    act(() => eventHandlers["agent:messages:batch"]?.({
      payload: [msg(10, JSON.stringify({ name: "Read", input: {}, tool_use_id: "lookup" }), "tool_use")],
    }));
    expect(await screen.findByText(/^Awaiting tool result/)).toBeInTheDocument();
    expect(screen.queryByText(/^running/)).toBeNull();
  });

  it("marks a tool call running until its result lands", async () => {
    // A five-minute `cargo build --release` and a 20ms `Read` used to render
    // identically, with nothing on screen changing while the build ran.
    renderPane();
    await screen.findByText("hello one");
    act(() => {
      eventHandlers["agent:messages:batch"]?.({
        payload: [
          {
            ...msg(
              10,
              JSON.stringify({
                name: "Bash",
                input: { command: "cargo build --release" },
                tool_use_id: "t-run",
              }),
              "tool_use",
            ),
            // Elapsed is derived from created_at, so a just-started call needs a
            // current stamp (the shared fixture's is weeks old on purpose).
            created_at: new Date().toISOString(),
          },
        ],
      });
    });
    // Running: the burst's line says so, with an elapsed counter.
    const running = await screen.findByText(/^running/);
    expect(running).toHaveTextContent(/running \d+s/);

    act(() => {
      eventHandlers["agent:messages:batch"]?.({
        payload: [
          msg(
            11,
            JSON.stringify({ content: "Finished", is_error: false, tool_use_id: "t-run" }),
            "tool_result",
          ),
        ],
      });
    });
    // Resolved: the running marker is gone; the seeded `ls -la` call and this
    // one are one burst of two Bash calls.
    await waitFor(() => expect(screen.queryByText(/^running/)).not.toBeInTheDocument());
    expect(screen.getByRole("button", { name: /2 tools · Bash ×2/ })).toBeInTheDocument();
  });

  it("does not claim a tool is running when it carries no tool_use_id", async () => {
    // The seeded row has no `tool_use_id`, so nothing can match it to a result.
    // Guessing "running" there would be a fresh lie, not a fix.
    renderPane();
    await screen.findByText("hello one");
    expect(await screen.findByRole("button", { name: /^Bash/ })).toHaveTextContent("Bash · ls -la");
    expect(screen.queryByText(/^running/)).not.toBeInTheDocument();
  });

  it("shows the full command when the burst is opened, not an 80-char clip", async () => {
    renderPane();
    await screen.findByText("hello one");
    const long =
      "cargo test > /tmp/gate1.log 2>&1; echo \"cargo test exit=$?\"; tail -25 /tmp/gate1.log";
    act(() => {
      eventHandlers["agent:messages:batch"]?.({
        payload: [
          msg(
            12,
            JSON.stringify({
              name: "Bash",
              input: { command: long },
              tool_use_id: "t-long",
            }),
            "tool_use",
          ),
        ],
      });
    });
    fireEvent.click(await screen.findByRole("button", { name: /2 tools/ }));
    const lines = await screen.findAllByRole("listitem");
    expect(lines.some((li) => li.textContent?.includes(long))).toBe(true);
  });

  it("stays at its newest line when something beside it takes its height, and leaves a reader who scrolled up", async () => {
    const full = vi.spyOn(HTMLElement.prototype, "scrollHeight", "get").mockReturnValue(5000);
    let own = 600;
    const seen = vi.spyOn(HTMLElement.prototype, "clientHeight", "get").mockImplementation(() => own);
    // As a browser keeps it: never past the end.
    const top = Object.getOwnPropertyDescriptor(Element.prototype, "scrollTop")!;
    const kept = vi.spyOn(HTMLElement.prototype, "scrollTop", "set").mockImplementation(function (this: HTMLElement, y: number) {
      top.set!.call(this, Math.min(y, 5000 - own));
    });
    try {
      renderPane();
      const pane = (await screen.findByText("hello one")).closest(".overflow-y-auto")!;
      expect(pane.scrollTop).toBe(4400);
      // A card comes to stand under the chat.
      own = 200;
      resized(pane);
      expect(pane.scrollTop).toBe(4800);
      pane.scrollTop = 1000;
      fireEvent.scroll(pane);
      own = 150;
      resized(pane);
      expect(pane.scrollTop).toBe(1000);
      // The way back covers no call's "raw", which stands at the right edge.
      expect(screen.getByRole("button", { name: "↓ Jump to latest" }).parentElement).toHaveClass("pr-12", "pointer-events-none");
    } finally {
      kept.mockRestore();
      seen.mockRestore();
      full.mockRestore();
    }
  });

  // A chat of rows of 60 px, one of them a group of tools, in a pane that is as
  // the browser has it: as long as the rows are, and never past its end.
  const folding = async (paneHigh: number) => {
    const long = () => parseFloat(document.querySelector<HTMLElement>("[data-index]")?.parentElement?.style.height ?? "0");
    const full = vi.spyOn(HTMLElement.prototype, "scrollHeight", "get").mockImplementation(() => Math.max(long(), paneHigh));
    const seen = vi.spyOn(HTMLElement.prototype, "clientHeight", "get").mockReturnValue(paneHigh);
    const top = Object.getOwnPropertyDescriptor(Element.prototype, "scrollTop")!;
    const end = () => Math.max(0, long() - paneHigh);
    const kept = vi.spyOn(HTMLElement.prototype, "scrollTop", "set").mockImplementation(function (this: HTMLElement, y: number) {
      top.set!.call(this, Math.min(y, end()));
    });
    const place: ReadingPlace = { at: null };
    renderPane({ place });
    await screen.findByText("hello one");
    const burst = screen.getByRole("button", { name: /^Bash/ });
    const row = burst.closest("[data-index]")!;
    const pane = burst.closest<HTMLElement>(".overflow-y-auto")!;
    // What is drawn is as high as it is at once; the word of it comes later.
    let high = 60;
    const box = vi.spyOn(HTMLElement.prototype, "getBoundingClientRect").mockImplementation(function (this: HTMLElement) {
      return { top: 0, left: 0, width: 800, bottom: 0, height: this === row ? high : 60 } as DOMRect;
    });
    const measure = (height = 60) => {
      document.querySelectorAll("[data-index]").forEach((el) => resized(el, el === row ? height : 60));
      // Shorter than it was scrolled to, it is moved to its end, and that is told.
      if (top.get!.call(pane) <= end()) return;
      pane.scrollTop = end();
      fireEvent.scroll(pane);
    };
    measure();
    return {
      pane, place, end,
      draws: (height: number) => void (high = height),
      click: (height: number, name?: RegExp) => {
        high = height;
        fireEvent.click(name ? screen.getByRole("button", { name }) : burst);
        measure(height);
      },
      arrives: () => {
        act(() => useChatStore.getState().applyBatch([msg(900, "the answer")]));
        measure();
      },
      pill: () => screen.queryByRole("button", { name: "↓ Jump to latest" }),
      restore: () => [full, seen, kept, box].forEach((spy) => spy.mockRestore()),
    };
  };

  it("follows again once a fold leaves it at its end, and a row that arrives then comes into view", async () => {
    const t = await folding(100);
    try {
      const closed = t.end();
      expect(closed).toBeGreaterThan(0);
      expect(t.pane.scrollTop).toBe(closed);
      t.click(360);
      // Opened, its line stays where it was clicked.
      expect(t.pill()).toBeInTheDocument();
      expect(t.pane.scrollTop).toBe(closed);
      t.click(60);
      expect(t.pane.scrollTop).toBe(closed);
      expect(t.pill()).toBeNull();
      expect(t.place.at).toBeNull();
      t.arrives();
      expect(t.end()).toBe(closed + 60);
      expect(t.pane.scrollTop).toBe(t.end());
    } finally {
      t.restore();
    }
  });

  it("goes on following when all of what was opened is in view, and leaves the reader where any of it is not", async () => {
    const t = await folding(400);
    try {
      t.click(100);
      expect(t.pill()).toBeNull();
      t.click(60);
      t.click(300);
      expect(t.end()).toBeGreaterThan(0);
      expect(t.end()).toBeLessThan(80);
      expect(t.pill()).toBeInTheDocument();
      t.arrives();
      expect(t.pane.scrollTop).toBe(0);
    } finally {
      t.restore();
    }
  });

  it("keeps a raw text's line where it was clicked, opened in a chat that follows", async () => {
    const t = await folding(300);
    try {
      t.arrives();
      t.click(100);
      expect(t.pill()).toBeNull();
      const clicked = t.pane.scrollTop;
      t.click(900, /^raw$/);
      expect(t.pane.scrollTop).toBe(clicked);
      expect(t.pill()).toBeInTheDocument();
      expect(t.place.at).not.toBeNull();
      t.click(100, /^raw$/);
      expect(t.pill()).toBeNull();
      expect(t.place.at).toBeNull();
      // And it is found again there, with no scroll between.
      t.click(900, /^raw$/);
      const read = { ...t.place.at! };
      cleanup();
      renderPane({ place: t.place });
      expect(await screen.findByRole("button", { name: "raw" })).toHaveAttribute("aria-expanded", "true");
      expect(t.place.at).toEqual(read);
      expect(t.pill()).toBeInTheDocument();
    } finally {
      t.restore();
    }
  });

  it("follows again once a call's raw text was folded at its end", async () => {
    const t = await folding(400);
    try {
      t.click(300);
      t.click(900, /^raw$/);
      expect(t.pill()).toBeInTheDocument();
      t.click(300, /^raw$/);
      expect(t.pill()).toBeNull();
      expect(t.pane.scrollTop).toBe(t.end());
    } finally {
      t.restore();
    }
  });

  it("follows on where what was opened or folded is as high as before", async () => {
    const t = await folding(100);
    try {
      for (let i = 0; i < 2; i++) {
        t.click(60);
        expect(t.pill()).toBeNull();
        expect(t.place.at).toBeNull();
      }
      t.arrives();
      expect(t.pane.scrollTop).toBe(t.end());
    } finally {
      t.restore();
    }
  });

  it("decides by the row that was folded, not by another one that changes its height meanwhile", async () => {
    const t = await folding(100);
    try {
      t.click(360);
      t.draws(60);
      fireEvent.click(screen.getByRole("button", { name: /^Bash/ }));
      const other = screen.getByText("hello one").closest("[data-index]")!;
      resized(other, 50);
      expect(t.pill()).toBeInTheDocument();
      resized(screen.getByRole("button", { name: /^Bash/ }).closest("[data-index]")!, 60);
      expect(t.pill()).toBeNull();
    } finally {
      t.restore();
    }
  });

  it("opens again deep in the raw text that was read, with its group and it open", async () => {
    const t = await folding(100);
    const raw = () => screen.getByRole("button", { name: "raw" });
    // A row that is drawn is as high as what it has open.
    const high = vi.spyOn(HTMLElement.prototype, "offsetHeight", "get").mockImplementation(function (this: HTMLElement) {
      if (!this.hasAttribute("data-index")) return 600;
      const open = [...this.querySelectorAll("button[aria-expanded=true]")];
      return open.some((b) => b.textContent === "raw") ? 5000 : open.length ? 360 : 60;
    });
    try {
      // Opened by a click alone, the group's line is the place.
      t.click(360);
      expect(t.place.at).not.toBeNull();
      t.click(5000, /^raw$/);
      t.pane.scrollTop = t.pane.scrollTop + 3000;
      fireEvent.scroll(t.pane);
      const read = { ...t.place.at! };
      expect(read).toMatchObject({ size: 5000 });
      cleanup();

      renderPane({ place: t.place });
      await waitFor(() => expect(raw()).toHaveAttribute("aria-expanded", "true"));
      const pane = raw().closest<HTMLElement>(".overflow-y-auto")!;
      const row = raw().closest("[data-index]")!;
      const top = () => pane.scrollTop - Number(/translateY\((.*)px\)/.exec((row as HTMLElement).style.transform)![1]);
      expect(top()).toBe(read.offset);
      expect(t.place.at).toEqual(read);

      // Folded, it is folded on the next way back.
      fireEvent.click(raw());
      fireEvent.click(screen.getByRole("button", { name: /^Bash/ }));
      cleanup();
      renderPane({ place: t.place });
      expect(await screen.findByRole("button", { name: /^Bash/ })).toHaveAttribute("aria-expanded", "false");
      fireEvent.click(screen.getByRole("button", { name: /^Bash/ }));
      expect(raw()).toHaveAttribute("aria-expanded", "false");
    } finally {
      high.mockRestore();
      t.restore();
    }
  });

  // As a browser does, and jsdom does not: a place that is set is told as a scroll.
  const tellsScrolls = () => {
    const top = Object.getOwnPropertyDescriptor(Element.prototype, "scrollTop")!;
    return vi.spyOn(HTMLElement.prototype, "scrollTop", "set").mockImplementation(function (this: HTMLElement, y: number) {
      if (top.get!.call(this) === y) return;
      top.set!.call(this, y);
      queueMicrotask(() => act(() => void this.dispatchEvent(new Event("scroll"))));
    });
  };

  it("opens again at the row that was read, also one older than its first page, and without a place at the end", async () => {
    const page = (from: number, to: number) => Array.from({ length: to - from + 1 }, (_, i) => msg(from + i, `line ${from + i}`));
    vi.mocked(invoke).mockImplementation((cmd: string, args?: unknown) => {
      if (cmd !== "get_session_messages") return defaultInvoke(cmd);
      const before = (args as { beforeId?: number }).beforeId;
      return Promise.resolve(before === undefined ? page(100, 400) : page(1, before - 1));
    });
    const full = vi.spyOn(HTMLElement.prototype, "scrollHeight", "get").mockReturnValue(50_000);
    const told = tellsScrolls();
    const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
    const draw = (place?: ReadingPlace) =>
      render(
        <QueryClientProvider client={client}>
          <ChatPane sessionId="s1" place={place} />
        </QueryClientProvider>,
      );
    const pane = (c: HTMLElement) => c.querySelector<HTMLElement>(".overflow-y-auto")!;
    try {
      const place: ReadingPlace = { at: null };
      const first = draw(place);
      await screen.findAllByText(/^line \d+$/);
      expect(pane(first.container).scrollTop).toBe(50_000);
      expect(place.at).toBeNull();
      // Every row is measured or taken for 60 to 64 px: some row is at the edge.
      pane(first.container).scrollTop = 1000;
      fireEvent.scroll(pane(first.container));
      const read = { ...place.at! };
      expect(read).toMatchObject({ offset: expect.any(Number) });
      first.unmount();

      // The rows are measured taller than they were taken for: the row holds the
      // place, not the pixels above it.
      const again = draw(place);
      await screen.findByText(`line ${read.row}`);
      expect(place.at).toEqual(read);
      expect(screen.queryByText("line 400")).toBeNull();
      again.unmount();

      act(() => useChatStore.setState(useChatStore.getInitialState()));
      const old: ReadingPlace = { at: { row: 40, offset: 10 } };
      const older = draw(old);
      await screen.findByText("line 40");
      expect(invoke).toHaveBeenCalledWith("get_session_messages", expect.objectContaining({ beforeId: 101 }));
      expect(old.at).toEqual({ row: 40, offset: 10 });
      older.unmount();

      // Deep in a tall row, which is out of the rows around that place unless
      // it is taken for as high as it was.
      act(() => useChatStore.setState(useChatStore.getInitialState()));
      const deep: ReadingPlace = { at: { row: 40, offset: 3000, size: 5000 } };
      const tall = draw(deep);
      await screen.findByText("line 40");
      expect(deep.at).toEqual({ row: 40, offset: 3000, size: 5000 });
      tall.unmount();

      const classic = draw();
      await screen.findAllByText(/^line \d+$/);
      expect(pane(classic.container).scrollTop).toBe(50_000);
      expect(old.at).toEqual({ row: 40, offset: 10 });
    } finally {
      told.mockRestore();
      full.mockRestore();
    }
  });

  it.each([["tall", 900], ["low", 36]])("draws the rows one under the other after the place has left a %s row it was opened at", async (_, size) => {
    const high = vi.spyOn(HTMLElement.prototype, "offsetHeight", "get").mockImplementation(function (this: HTMLElement) {
      return !this.hasAttribute("data-index") ? 600 : this.textContent!.includes("the one read") ? size : 60;
    });
    const full = vi.spyOn(HTMLElement.prototype, "scrollHeight", "get").mockReturnValue(50_000);
    const told = tellsScrolls();
    vi.mocked(invoke).mockImplementation((cmd: string) =>
      cmd === "get_session_messages"
        ? Promise.resolve(Array.from({ length: 30 }, (_, i) => msg(i + 1, i === 9 ? "the one read" : `line ${i + 1}`)))
        : defaultInvoke(cmd),
    );
    try {
      const place: ReadingPlace = { at: { row: 10, offset: size - 10, size } };
      renderPane({ place });
      const row = (text: string) => screen.getByText(text).closest<HTMLElement>("[data-index]")!;
      const start = (text: string) => Number(/translateY\((.*)px\)/.exec(row(text).style.transform)![1]);
      await screen.findByText("the one read");
      expect(start("line 11") - start("the one read")).toBe(size);
      // To another row, by a scroll.
      const pane = row("line 11").closest<HTMLElement>(".overflow-y-auto")!;
      await act(async () => void (pane.scrollTop = start("line 13")));
      expect(place.at).toMatchObject({ row: 13 });
      expect(start("line 11") - start("the one read")).toBe(size);
      // To none, at the newest line; and a row that arrives there.
      full.mockReturnValue(pane.scrollTop + 1);
      await act(async () => void (pane.scrollTop += 1));
      expect(place.at).toBeNull();
      act(() => useChatStore.getState().applyBatch([msg(900, "the answer")]));
      expect(start("line 11") - start("the one read")).toBe(size);
      // Another height of its own is taken as of any row.
      resized(row("the one read"), 200);
      expect(start("line 11") - start("the one read")).toBe(200);
    } finally {
      told.mockRestore();
      full.mockRestore();
      high.mockRestore();
    }
  });

  it("asks no further back than the row that was read, and shows the group that older calls made of it", async () => {
    // Every page is full, for as long as anybody asks. Four calls stand over the
    // first page's edge: one group, named by the first of them that is read.
    const call = (id: number) => msg(id, JSON.stringify({ name: "Bash", input: { command: `step ${id}` }, tool_use_id: `t-${id}` }), "tool_use");
    const row = (id: number) => (id >= 5098 && id <= 5101 ? call(id) : msg(id, `line ${id}`));
    const page = (last: number) => Array.from({ length: 301 }, (_, i) => row(last - 300 + i));
    const older = vi.fn((before: number) => page(before - 1));
    vi.mocked(invoke).mockImplementation((cmd: string, args?: unknown) => {
      if (cmd !== "get_session_messages") return defaultInvoke(cmd);
      const before = (args as { beforeId?: number }).beforeId;
      // A seek without an end of its own is stopped here.
      if (before !== undefined && older.mock.calls.length > 5) return Promise.resolve([]);
      return Promise.resolve(before === undefined ? page(5400) : older(before));
    });
    const full = vi.spyOn(HTMLElement.prototype, "scrollHeight", "get").mockReturnValue(50_000);
    const told = tellsScrolls();
    try {
      // Left when the page began within the group.
      const place: ReadingPlace = { at: { row: 5100, offset: 20, size: 60 }, open: new Map([[5100, 5100]]) };
      renderPane({ place });
      const group = await screen.findByRole("button", { name: /^4 tools/ });
      await act(() => new Promise((done) => setTimeout(done, 50)));
      expect(older).toHaveBeenCalledTimes(1);
      const line = group.closest<HTMLElement>("[data-index]")!;
      expect(group.closest(".overflow-y-auto")!.scrollTop).toBe(Number(/translateY\((.*)px\)/.exec(line.style.transform)![1]));
      // Open as the part of it was that was read.
      expect(group).toHaveAttribute("aria-expanded", "true");
      expect(screen.queryByRole("alert")).toBeNull();
    } finally {
      told.mockRestore();
      full.mockRestore();
    }
  });

  describe("a place in an open group that an older page changes", () => {
    const use = (id: number, call: string) =>
      msg(id, JSON.stringify({ name: "Bash", input: { command: `step ${id}` }, tool_use_id: call }), "tool_use");
    const result = (id: number, call: string) =>
      msg(id, JSON.stringify({ content: `output ${id}`, is_error: false, tool_use_id: call }), "tool_result");
    /** An open group is its line of 40 px and its calls: 20 px each, 1000 more
     *  with the raw output open, and 300 more where its arguments stand above. */
    const callHigh = (li: Element) => {
      const raw = li.querySelector("pre")?.textContent;
      return raw === undefined || raw === null ? 20 : 1020 + (raw.includes('"command"') ? 300 : 0);
    };
    const callsOf = (row: Element) => [...row.querySelectorAll("li")];
    let high = { line: 40, row: 60 };
    const rowHigh = (row: Element) => (callsOf(row).length ? callsOf(row).reduce((sum, li) => sum + callHigh(li), high.line) : high.row);

    /** Every row stored, by id from 1 on, read as the backend pages them. */
    const reading = (stored: AgentMessage[]) => {
      vi.mocked(invoke).mockImplementation((cmd: string, args?: unknown) => {
        if (cmd !== "get_session_messages") return defaultInvoke(cmd);
        const before = (args as { beforeId?: number }).beforeId ?? Infinity;
        return Promise.resolve(stored.filter((m) => m.id < before).slice(-301));
      });
      const spies = [
        vi.spyOn(HTMLElement.prototype, "scrollHeight", "get").mockReturnValue(50_000),
        tellsScrolls(),
        vi.spyOn(HTMLElement.prototype, "offsetHeight", "get").mockImplementation(function (this: HTMLElement) {
          return this.hasAttribute("data-index") ? rowHigh(this) : 600;
        }),
        vi.spyOn(HTMLElement.prototype, "getBoundingClientRect").mockImplementation(function (this: HTMLElement) {
          const row = this.closest("[data-index]");
          const before = row && this.tagName === "LI" ? callsOf(row).slice(0, callsOf(row).indexOf(this as HTMLLIElement)) : null;
          const top = before ? before.reduce((sum, li) => sum + callHigh(li), high.line) : 0;
          const height = before ? callHigh(this) : row === this ? rowHigh(this) : 60;
          return { top, height, left: 0, width: 800, bottom: top + height, right: 800 } as DOMRect;
        }),
      ];
      const pane = () => document.querySelector<HTMLElement>(".overflow-y-auto")!;
      const group = (name: RegExp) => screen.getByRole("button", { name });
      const start = (name: RegExp) => Number(/translateY\((.*)px\)/.exec(group(name).closest<HTMLElement>("[data-index]")!.style.transform)![1]);
      const scroll = (y: number) => act(async () => void (pane().scrollTop = y));
      return {
        group, start, scroll,
        /** Its group is drawn, and the browser's word of its height has come. */
        drawn: async (name: RegExp) => {
          const row = (await screen.findByRole("button", { name })).closest("[data-index]")!;
          resized(row, rowHigh(row));
        },
        /** How far into a group's row the top edge stands. */
        into: (name: RegExp) => pane().scrollTop - start(name),
        restore: () => spies.forEach((spy) => spy.mockRestore()),
      };
    };
    const lines = (from: number, to: number) => Array.from({ length: to - from + 1 }, (_, i) => msg(from + i, `line ${from + i}`));
    /** The chat's first page begins at 101. */
    const openFirst = async (t: ReturnType<typeof reading>, place: ReadingPlace, raw: number) => {
      renderPane({ place });
      await screen.findByText("line 400");
      await t.scroll(0);
      const line = await screen.findByRole("button", { name: /^2 tools/ });
      fireEvent.click(line);
      fireEvent.click(screen.getAllByRole("button", { name: "raw" })[raw]);
      const row = line.closest("[data-index]")!;
      resized(row, rowHigh(row));
      await act(async () => {});
    };

    it("stays at the passage that was read when older calls join the group, in the same chat and in one opened again", async () => {
      const stored = [...lines(1, 98), use(99, "t-99"), use(100, "t-100"), use(101, "t-101"), use(102, "t-102"), ...lines(103, 400)];
      const t = reading(stored);
      try {
        const place: ReadingPlace = { at: null };
        await openFirst(t, place, 1);
        // In the raw text of its second call, 700 px down that call.
        await t.scroll(t.start(/^2 tools/) + 40 + 20 + 700);
        const read = place.at!;
        expect(read).toMatchObject({ row: 101, offset: 760, call: { id: "t-102", offset: 700 } });
        fireEvent.click(screen.getByRole("button", { name: /older$/ }));
        await t.drawn(/^4 tools/);
        expect(t.group(/^4 tools/)).toHaveAttribute("aria-expanded", "true");
        await waitFor(() => expect(t.into(/^4 tools/)).toBe(40 + 3 * 20 + 700));
        cleanup();

        // Ten rows more: its first page begins after the group.
        stored.push(...lines(401, 410));
        act(() => useChatStore.setState(useChatStore.getInitialState()));
        place.at = read;
        renderPane({ place });
        await t.drawn(/^4 tools/);
        expect(t.group(/^4 tools/)).toHaveAttribute("aria-expanded", "true");
        await waitFor(() => expect(t.into(/^4 tools/)).toBe(40 + 3 * 20 + 700));
        // Folded by its line, it stays folded.
        fireEvent.click(t.group(/^4 tools/));
        expect(t.group(/^4 tools/)).toHaveAttribute("aria-expanded", "false");
        expect(place.open!.size).toBe(0);
      } finally {
        t.restore();
      }
    });

    it("stays folded when it is folded on a page that holds only its last calls", async () => {
      const stored = [...lines(1, 98), use(99, "t-99"), use(100, "t-100"), use(101, "t-101"), use(102, "t-102"), ...lines(103, 400)];
      const t = reading(stored);
      try {
        // Opened whole, and another one far above it.
        const place: ReadingPlace = { at: null, open: new Map([[20, 20], ...[99, 100, 101, 102].map((id): [number, number] => [id, 99])]) };
        renderPane({ place });
        await screen.findByText("line 400");
        await t.scroll(0);
        fireEvent.click(await screen.findByRole("button", { name: /^2 tools/, expanded: true }));
        fireEvent.click(screen.getByRole("button", { name: /older$/ }));
        await t.drawn(/^4 tools/);
        expect(t.group(/^4 tools/)).toHaveAttribute("aria-expanded", "false");
        expect([...place.open!.keys()]).toEqual([20]);
      } finally {
        t.restore();
      }
    });

    it("finds the call also when its group is drawn as high as it was taken for", async () => {
      // Every row of 64 px, which is what one is taken for before it is measured.
      high = { line: 24, row: 64 };
      const t = reading([...lines(1, 98), use(99, "t-99"), use(100, "t-100"), ...lines(101, 410)]);
      try {
        // Kept while the group's first call was on the page before.
        const place: ReadingPlace = { at: { row: 100, offset: 34, size: 44, call: { id: "t-100", offset: 10, size: 20 } }, open: new Map([[100, 100]]) };
        renderPane({ place });
        expect(await screen.findByRole("button", { name: /^2 tools/ })).toHaveAttribute("aria-expanded", "true");
        await waitFor(() => expect(t.into(/^2 tools/)).toBe(24 + 20 + 10));
      } finally {
        high = { line: 40, row: 60 };
        t.restore();
      }
    });

    it("goes with a result to its call, and leaves the calls after it open", async () => {
      const t = reading([
        ...lines(1, 98), use(99, "t-a"), msg(100, "a limit", "system_notice"), result(101, "t-a"), use(102, "t-b"), result(103, "t-b"), ...lines(104, 400),
      ]);
      try {
        const place: ReadingPlace = { at: null };
        await openFirst(t, place, 0);
        await t.scroll(t.start(/^2 tools/) + 40 + 700);
        expect(place.at).toMatchObject({ row: 101, call: { id: "t-a", offset: 700 } });
        fireEvent.click(screen.getByRole("button", { name: /older$/ }));
        const its = /^Bash.*step 99/;
        await t.drawn(its);
        expect(t.group(its)).toHaveAttribute("aria-expanded", "true");
        // Its arguments stand above what was read.
        await waitFor(() => expect(t.into(its)).toBe(40 + 300 + 700));
        expect(t.group(/^Bash.*step 102/)).toHaveAttribute("aria-expanded", "true");
        // Folding one of the two that came of it leaves the other as it is.
        fireEvent.click(t.group(its));
        expect(t.group(its)).toHaveAttribute("aria-expanded", "false");
        expect(t.group(/^Bash.*step 102/)).toHaveAttribute("aria-expanded", "true");
      } finally {
        t.restore();
      }
    });
  });

  describe("a chat left and opened again after older pages were read", () => {
    const use = (id: number, call = `t-${id}`) =>
      msg(id, JSON.stringify({ name: "Bash", input: { command: `step ${id}` }, tool_use_id: call }), "tool_use");
    const result = (id: number, call: string) =>
      msg(id, JSON.stringify({ content: `output ${id}`, is_error: false, tool_use_id: call }), "tool_result");
    const lines = (from: number, to: number) => Array.from({ length: to - from + 1 }, (_, i) => msg(from + i, `line ${from + i}`));
    const callsOf = (row: Element) => [...row.querySelectorAll("li")];
    const callHigh = (li: Element) => {
      const raw = li.querySelector("pre")?.textContent;
      return raw == null ? 20 : 1020 + (raw.includes('"command"') ? 300 : 0);
    };
    const rowHigh = (row: Element) => callsOf(row).reduce((sum, li) => sum + callHigh(li), 60);
    /** As a Driver works: a line, then nine calls, which stand as one row. */
    const work = (from: number, to: number) => lines(from, to).map((m, i) => (i % 10 === 0 ? m : use(m.id)));

    /** A pane as a browser has it: as long as its rows, never scrolled past its
     *  end, and every move of it told as a scroll, also one the browser makes. */
    const browser = (stored: AgentMessage[]) => {
      const asked = vi.fn((_before: number | undefined) => Promise.resolve());
      vi.mocked(invoke).mockImplementation(async (cmd: string, args?: unknown) => {
        if (cmd !== "get_session_messages") return defaultInvoke(cmd);
        const before = (args as { beforeId?: number }).beforeId;
        const page = stored.filter((m) => m.id < (before ?? Infinity)).slice(-301);
        await asked(before);
        return page;
      });
      const top = Object.getOwnPropertyDescriptor(Element.prototype, "scrollTop")!;
      const long = (el: Element) => Number.parseFloat(el.querySelector<HTMLElement>(".relative.w-full")?.style.height ?? "0");
      const move = (el: HTMLElement, y: number) => {
        if (top.get!.call(el) === y) return;
        top.set!.call(el, y);
        queueMicrotask(() => act(() => void el.dispatchEvent(new Event("scroll"))));
      };
      const within = (el: HTMLElement, y: number) => Math.max(0, Math.min(y, long(el) - 600));
      const spies = [
        vi.spyOn(HTMLElement.prototype, "clientHeight", "get").mockReturnValue(600),
        vi.spyOn(HTMLElement.prototype, "scrollHeight", "get").mockImplementation(function (this: HTMLElement) { return long(this); }),
        vi.spyOn(HTMLElement.prototype, "scrollTop", "set").mockImplementation(function (this: HTMLElement, y: number) { move(this, within(this, y)); }),
        vi.spyOn(HTMLElement.prototype, "scrollTop", "get").mockImplementation(function (this: HTMLElement) {
          move(this, within(this, top.get!.call(this)));
          return top.get!.call(this);
        }),
        vi.spyOn(HTMLElement.prototype, "offsetHeight", "get").mockImplementation(function (this: HTMLElement) {
          return this.hasAttribute("data-index") ? rowHigh(this) : 600;
        }),
        vi.spyOn(HTMLElement.prototype, "getBoundingClientRect").mockImplementation(function (this: HTMLElement) {
          const row = this.closest("[data-index]");
          const before = row && this.tagName === "LI" ? callsOf(row).slice(0, callsOf(row).indexOf(this as HTMLLIElement)) : null;
          const y = before ? before.reduce((sum, li) => sum + callHigh(li), 60) : 0;
          const height = before ? callHigh(this) : row === this ? rowHigh(this) : 60;
          return { top: y, height, left: 0, width: 800, bottom: y + height, right: 800 } as DOMRect;
        }),
      ];
      const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
      const place: ReadingPlace = { at: null };
      const drawOnly = () => {
        const of = (id: string) => <QueryClientProvider client={client}><ChatPane sessionId={id} place={place} /></QueryClientProvider>;
        const drawn = render(of("s1"));
        return { show: (id: string) => drawn.rerender(of(id)) };
      };
      const pane = () => document.querySelector<HTMLElement>(".overflow-y-auto")!;
      /** Until nothing is asked and nothing moves: each row's height is told. */
      const settle = async () => {
        for (let i = 0; i < 8; i++) {
          await act(() => new Promise((done) => setTimeout(done, 5)));
          document.querySelectorAll("[data-index]").forEach((row) => resized(row, rowHigh(row)));
          void pane().scrollTop;
        }
      };
      const at = () => {
        const y = pane().scrollTop;
        const row = [...document.querySelectorAll<HTMLElement>("[data-index]")]
          .map((el) => ({ el, start: Number(/translateY\((.*)px\)/.exec(el.style.transform)![1]) }))
          .find((r) => r.start <= y && r.start + rowHigh(r.el) > y);
        return row && { text: row.el.textContent!.slice(0, 40), into: y - row.start };
      };
      return {
        place, pane, settle, asked, at,
        drawOnly,
        draw: async () => {
          drawOnly();
          await settle();
        },
        leave: cleanup,
        scroll: async (y: number) => {
          pane().scrollTop = y;
          await settle();
        },
        older: async () => {
          fireEvent.click(screen.getByRole("button", { name: /older$/ }));
          await settle();
        },
        ids: () => useChatStore.getState().messages.s1.map((m) => m.id),
        arrives: (...rows: AgentMessage[]) => {
          stored.push(...rows);
          act(() => useChatStore.getState().applyBatch(rows));
        },
        restore: () => spies.forEach((spy) => spy.mockRestore()),
      };
    };

    it("stands in the raw result that was read, after an older page brought its call and seven more", async () => {
      const stored = [...lines(1, 92), ...Array.from({ length: 8 }, (_, i) => use(93 + i)), result(101, "t-100"), use(102), ...work(103, 400)];
      const t = browser(stored);
      try {
        await t.draw();
        await t.scroll(0);
        fireEvent.click(screen.getByRole("button", { name: /^2 tools/ }));
        await t.settle();
        fireEvent.click(screen.getAllByRole("button", { name: "raw" })[0]);
        await t.settle();
        await t.scroll(60 + 700);
        const first = t.at();
        expect(first?.text).toMatch(/2 tools/);
        t.leave();
        await t.draw();
        expect(t.at()?.into).toBe(first?.into);

        await t.older();
        const joined = t.at();
        expect(joined?.text).toMatch(/9 tools/);
        t.arrives(msg(401, "line 401"));
        await t.settle();
        for (const id of [402, 403]) {
          t.leave();
          stored.push(msg(id, `line ${id}`));
          await t.draw();
          expect(t.at()).toEqual(joined);
        }
        // Only the first page was asked for again.
        expect(t.asked.mock.calls.flat().filter((before) => before !== undefined)).toEqual([101]);
      } finally {
        t.restore();
      }
    });

    /** Read two pages before the first one, in a chat to which more than a page
     *  has come since it was left: nothing of what was held joins that page. */
    const farBack = async () => {
      const stored = [...lines(1, 400), ...work(401, 1000)];
      const t = browser(stored);
      await t.draw();
      await t.scroll(0);
      await t.older();
      await t.scroll(0);
      await t.older();
      await t.scroll(6010);
      const read = t.at()!;
      expect(read.text).toMatch(/^HANDS.*line 1\d\d$|^line 1\d\d$/);
      t.leave();
      stored.push(...work(1001, 1400));
      t.asked.mockClear();
      return { ...t, read };
    };

    it("reads the older pages again when more than a page came meanwhile, and only then stands at the row that was read", async () => {
      const t = await farBack();
      try {
        const kept = { ...t.place.at! };
        await t.draw();
        await waitFor(() => expect(t.asked.mock.calls.flat()).toEqual([undefined, 1101, 801, 501, 201]));
        await t.settle();
        expect(t.place.at).toEqual(kept);
        expect(t.at()).toEqual(t.read);
        expect(t.ids()).toEqual(Array.from({ length: 1400 }, (_, i) => i + 1));
      } finally {
        t.restore();
      }
    });

    it("asks for the next older page also when one comes before its wait was drawn", async () => {
      const t = browser([...lines(1, 400), ...work(401, 1400)]);
      try {
        // Not within `act`, which draws each state before the next answer.
        t.asked.mockImplementationOnce(() => new Promise((done) => void setTimeout(done, 20)));
        t.place.at = { row: 40, offset: 10 };
        t.drawOnly();
        await waitFor(() => expect(t.asked.mock.calls.flat()).toEqual([undefined, 1101, 801, 501, 201]));
      } finally {
        t.restore();
      }
    });

    it("keeps the place over an older page that fails, and is there once the next click brings it", async () => {
      const t = await farBack();
      try {
        t.asked.mockImplementation((before) => (before === 501 ? Promise.reject(new Error("no answer")) : Promise.resolve()));
        await t.draw();
        await t.settle();
        expect(screen.getByRole("alert")).toHaveTextContent("so this is not where you left off.");
        expect(t.pane().scrollTop).toBe(0);
        t.asked.mockImplementation(() => Promise.resolve());
        await t.older();
        await t.settle();
        expect(t.at()).toEqual(t.read);
      } finally {
        t.restore();
      }
    });

    it("lets go of what is beyond the bound as it is left, without another visit, and reads it again at one", async () => {
      const last = CHAT_KEPT + 400;
      const t = browser(lines(1, last));
      try {
        t.place.at = { row: 340, offset: 10 };
        await t.draw();
        await waitFor(() => expect(t.ids()[0]).toBeLessThan(340));
        await t.settle();
        expect(t.at()).toMatchObject({ text: expect.stringContaining("line 340"), into: 10 });
        t.leave();
        expect(t.ids()).toEqual(Array.from({ length: CHAT_KEPT }, (_, i) => 401 + i));
        t.asked.mockClear();
        await t.draw();
        await t.settle();
        expect(t.asked.mock.calls.flat()).toEqual([undefined, 401]);
        expect(t.at()).toMatchObject({ text: expect.stringContaining("line 340"), into: 10 });
      } finally {
        t.restore();
      }
    });

    it.each(["closed", "changed for another and back"])("takes no older page that comes after the chat was left, %s", async (how) => {
      const t = browser(lines(1, 700));
      try {
        const pane = t.drawOnly();
        await t.settle();
        await t.scroll(3000);
        let answer = () => {};
        t.asked.mockImplementation(() => new Promise((done) => void (answer = done)));
        fireEvent.click(screen.getByRole("button", { name: /older$/ }));
        await waitFor(() => expect(t.asked.mock.calls.flat()).toEqual([undefined, 401]));
        const late = answer;
        t.asked.mockImplementation(() => Promise.resolve());
        if (how === "closed") t.leave();
        else for (const id of ["s2", "s1"]) pane.show(id);
        late();
        await act(() => new Promise((done) => setTimeout(done, 20)));
        expect(t.ids()).toEqual(Array.from({ length: 300 }, (_, i) => 401 + i));
      } finally {
        t.restore();
      }
    });

    it("says of an older page of an earlier visit neither that it comes nor that it failed", async () => {
      const t = browser(lines(1, 700));
      try {
        const pane = t.drawOnly();
        await t.settle();
        await t.scroll(3000);
        let fails = () => {};
        t.asked.mockImplementation(() => new Promise((_, no) => void (fails = () => no(new Error("no answer")))));
        fireEvent.click(screen.getByRole("button", { name: /older$/ }));
        expect(await screen.findByRole("button", { name: "Loading older…" })).toBeDisabled();
        const late = fails;
        t.asked.mockImplementation(() => Promise.resolve());
        for (const id of ["s2", "s1"]) pane.show(id);
        expect(screen.getByRole("button", { name: /older$/ })).toBeEnabled();
        // Nor does its end end the wait for a page of this visit.
        t.asked.mockImplementation(() => new Promise((_, no) => void (fails = () => no(new Error("no answer")))));
        fireEvent.click(screen.getByRole("button", { name: /older$/ }));
        late();
        await act(() => new Promise((done) => setTimeout(done, 20)));
        expect(screen.queryByRole("alert")).toBeNull();
        expect(screen.getByRole("button", { name: "Loading older…" })).toBeDisabled();
        fails();
        expect(await screen.findByRole("alert")).toBeInTheDocument();
        t.asked.mockImplementation(() => Promise.resolve());
        for (const id of ["s2", "s1"]) pane.show(id);
        expect(screen.queryByRole("alert")).toBeNull();
      } finally {
        t.restore();
      }
    });

    it("joins nothing over what nobody heard, also when a read failed meanwhile", async () => {
      const stored = lines(1, 400);
      const t = browser(stored);
      try {
        await t.draw();
        await t.scroll(0);
        await t.older();
        await t.scroll(3000);
        const read = t.at();
        t.leave();
        stored.push(...lines(401, 500));
        t.asked.mockRejectedValueOnce(new Error("no answer"));
        await t.draw();
        // More than a page comes live, after the hundred that nobody heard.
        t.arrives(...lines(501, 850));
        await t.settle();
        t.leave();
        await t.draw();
        await t.settle();
        expect(t.ids()).toEqual(Array.from({ length: 850 }, (_, i) => i + 1));
        expect(t.at()).toEqual(read);
      } finally {
        t.restore();
      }
    });

    it("looks for the place no further once the user scrolls on", async () => {
      const t = await farBack();
      try {
        let answer = () => {};
        t.asked.mockImplementation((before) => (before === 801 ? new Promise((done) => void (answer = done)) : Promise.resolve()));
        await t.draw();
        expect(t.pane().scrollTop).toBe(0);
        await t.scroll(300);
        const here = t.at();
        answer();
        await t.settle();
        expect(t.at()).toEqual(here);
        expect(t.asked.mock.calls.flat()).toEqual([undefined, 1101, 801]);
      } finally {
        t.restore();
      }
    });

    it("finds a group opened whole when its page begins between a call and its result, and folds it with its call", async () => {
      const t = browser([...lines(1, 99), use(100), result(101, "t-100"), ...work(102, 400)]);
      const first = () => document.querySelector('[data-index="0"] button[aria-expanded]')!;
      try {
        await t.draw();
        await t.scroll(0);
        await t.older();
        fireEvent.click(screen.getByRole("button", { name: /^Bash.*step 100/ }));
        t.leave();
        act(() => useChatStore.setState(useChatStore.getInitialState()));
        t.place.at = null;
        await t.draw();
        await t.scroll(0);
        expect(first()).toHaveAttribute("aria-expanded", "true");
        fireEvent.click(first());
        await t.older();
        expect(screen.getByRole("button", { name: /^Bash.*step 100/ })).toHaveAttribute("aria-expanded", "false");
      } finally {
        t.restore();
      }
    });
  });

  it("asks once for the older page of the row that was read: when it fails it says so, and the next click asks again", async () => {
    const page = (from: number, to: number) => Array.from({ length: to - from + 1 }, (_, i) => msg(from + i, `line ${from + i}`));
    let down = true;
    const older = vi.fn((before: number) => (down ? Promise.reject(new Error("no answer")) : Promise.resolve(page(1, before - 1))));
    vi.mocked(invoke).mockImplementation((cmd: string, args?: unknown) => {
      if (cmd !== "get_session_messages") return defaultInvoke(cmd);
      const before = (args as { beforeId?: number }).beforeId;
      return before === undefined ? Promise.resolve(page(100, 400)) : older(before);
    });
    const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
    const place: ReadingPlace = { at: { row: 40, offset: 10 } };
    render(
      <QueryClientProvider client={client}>
        <ChatPane sessionId="s1" place={place} />
      </QueryClientProvider>,
    );
    expect(await screen.findByRole("alert")).toHaveTextContent("The older messages could not be read, so this is not where you left off.");
    await act(() => new Promise((done) => setTimeout(done, 50)));
    expect(older).toHaveBeenCalledTimes(1);
    down = false;
    fireEvent.click(screen.getByRole("button", { name: /older$/ }));
    await waitFor(() => expect(useChatStore.getState().messages.s1[0].id).toBe(1));
    expect(older).toHaveBeenCalledTimes(2);
    expect(screen.queryByRole("alert")).toBeNull();
  });

  it("opens and closes a burst via the lifted state, and its raw call behind 'raw'", async () => {
    renderPane();
    await screen.findByText("hello one");
    const burst = screen.getByRole("button", { name: /^Bash/ });
    expect(burst).toHaveTextContent("Bash · ls -la");
    expect(burst).toHaveAttribute("aria-expanded", "false");
    fireEvent.click(burst);
    expect(await screen.findByRole("listitem")).toHaveTextContent("Bash · ls -la");
    fireEvent.click(screen.getByRole("button", { name: "raw" }));
    // The raw view is the call as it ran: its arguments, pretty-printed.
    expect(await screen.findByText(/"command": "ls -la"/)).toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: /^Bash/ }));
    expect(screen.queryByRole("listitem")).not.toBeInTheDocument();
  });
});

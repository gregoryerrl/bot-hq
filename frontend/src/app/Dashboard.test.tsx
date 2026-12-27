import { PARTICIPANT_COLORS } from "../components/authorColor";
import { useState } from "react";
import { act, render, screen, fireEvent, waitFor, within } from "@testing-library/react";
import { describe, it, expect, vi, beforeEach } from "vitest";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { MemoryRouter, Route, Routes } from "react-router-dom";
import {
  Dashboard,
  MAX_PARTICIPANTS,
  accountChoices,
  accountLabelFor,
  remapRowsToAccount,
} from "./Dashboard";
import { invoke } from "@tauri-apps/api/core";
import { HostedInRelay } from "../hooks/useHostedInRelay";
import { useActivityStore } from "../stores/activity";
import type { AccountMark, ClaudeOverrides, ModelView, RoleView } from "../lib/bindings";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn() }));
// The dashboard subscribes to `agent:messages:batch` for Quickview liveness.
vi.mock("@tauri-apps/api/event", () => ({
  listen: vi.fn(async () => () => {}),
}));
const mockInvoke = vi.mocked(invoke);

const MODELS: ModelView[] = [
  {
    id: "m-opus",
    display_name: "Opus",
    provider: "anthropic",
    model_name: "claude-opus",
    base_url: null,
    auth_token: null,
    created_at: "",
    updated_at: "",
    context_window: null,
    cli_settings: null,
    claude_config_dir: null,
  runtime: "claude_code",
  },
];

function role(over: Partial<RoleView> = {}): RoleView {
  return {
    id: 1,
    slug: "hands",
    display_name: "HANDS",
    description_prompt: null,
    capabilities: ["read_channel", "edit_files"],
    participation_mode: "active",
    default_model_id: null,
    builtin: false,
    archived: false,
    ...over,
  };
}

const EYES = role({ id: 2, slug: "eyes", display_name: "EYES" });

/**
 * Wires every read the dashboard makes; `roles` overrides the role list and
 * `overrides` the store the "Default (…)" labels read role defaults from.
 */
function mockBackend(
  roles: RoleView[] = [role(), EYES],
  overrides: ClaudeOverrides | Record<string, never> = {},
  models: ModelView[] = MODELS,
  marks: AccountMark[] = [],
) {
  mockInvoke.mockImplementation(async (cmd: string) => {
    switch (cmd) {
      case "list_sessions":
        return [];
      case "list_pending_tray":
        return [];
      case "list_projects":
        return [];
      case "list_models":
        return models;
      case "list_account_marks":
        return marks;
      case "list_roles":
        return roles;
      case "get_app_setting":
        return null;
      case "get_claude_overrides":
        return overrides;
      case "create_session":
        return { id: "s-new" };
      default:
        return undefined;
    }
  });
}

function renderDashboard({ inRelay = false } = {}) {
  const qc = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  return render(
    <QueryClientProvider client={qc}>
      <MemoryRouter>
        <HostedInRelay.Provider value={inRelay}>
          <Dashboard />
        </HostedInRelay.Provider>
      </MemoryRouter>
    </QueryClientProvider>,
  );
}

/** Open the New session dialog and wait for the role list to arrive. */
async function openDialog() {
  renderDashboard();
  fireEvent.click(screen.getByRole("button", { name: /new session/i }));
  await screen.findByRole("dialog", { name: /new session/i });
}

const roleSelect = (n: number) =>
  screen.getByRole("combobox", { name: `Participant ${n} role` });
const modelSelect = (n: number) =>
  screen.getByRole("combobox", { name: `Participant ${n} model` });
const effortSelect = (n: number) =>
  screen.getByRole("combobox", { name: `Participant ${n} effort` });
/** The ultracode OPTION in the row's one effort select (no checkbox since
 *  no-inherit folded the pair into a single control). */
const ultracodeOption = (n: number) =>
  effortSelect(n).querySelector(
    'option[value="ultracode"]',
  ) as HTMLOptionElement;
const createButton = () =>
  screen.getByRole("button", { name: /create session/i });

/** The row's "Default (…)" option text — what its effort resolves to today. */
const defaultOption = (n: number) =>
  effortSelect(n).querySelector('option[value=""]')!.textContent;

/** The options object the dialog actually sent. */
function sentOptions() {
  const call = mockInvoke.mock.calls.find((c) => c[0] === "create_session");
  return (call?.[1] as { options: Record<string, unknown> }).options;
}

describe("New session dialog — the worktree box", () => {
  beforeEach(() => mockInvoke.mockReset());
  const box = () => screen.findByRole("checkbox", { name: /isolated git worktree/i });

  it("takes the default when it is read, until the user has set the box, and again in the next dialog", async () => {
    let land = () => {};
    const read = new Promise<string>((done) => (land = () => done("0")));
    mockBackend();
    const answer = mockInvoke.getMockImplementation()!;
    mockInvoke.mockImplementation((cmd, args) => {
      if (cmd === "list_projects") return Promise.resolve([{ name: "alpha", working_repo_path: "/repo" }]);
      if (cmd === "get_app_setting" && JSON.stringify(args).includes("worktree_default")) return read;
      return answer(cmd, args);
    });
    await openDialog();
    const pick = async () => {
      await screen.findByRole("option", { name: "alpha" });
      fireEvent.change(screen.getByRole("combobox", { name: /project/i }), { target: { value: "alpha" } });
    };
    await pick();
    // Off and on again: the user wants the worktree.
    fireEvent.click(await box());
    fireEvent.click(await box());
    land();
    await act(() => new Promise((r) => setTimeout(r, 20)));
    expect(await box()).toBeChecked();
    fireEvent.click(screen.getByRole("button", { name: "Cancel" }));
    fireEvent.click(screen.getByRole("button", { name: /new session/i }));
    await screen.findByRole("dialog", { name: /new session/i });
    await pick();
    expect(await box()).not.toBeChecked();
  });
});

describe("New session dialog — participants", () => {
  beforeEach(() => mockInvoke.mockReset());

  it("opens with one participant and no role chosen", async () => {
    mockBackend();
    await openDialog();

    // Design §1: how many agents, default 1.
    expect(roleSelect(1)).toBeInTheDocument();
    expect(
      screen.queryByRole("combobox", { name: "Participant 2 role" }),
    ).not.toBeInTheDocument();
    // Nothing is pre-picked: a guessed role is a session running with an agent
    // the user did not choose.
    await waitFor(() => expect(roleSelect(1)).toHaveValue(""));
    fireEvent.change(screen.getByPlaceholderText(/refactor auth flow/i), {
      target: { value: "a task" },
    });
    expect(createButton()).toBeDisabled();
  });

  it("sends the picked roles in turn order, with the model override", async () => {
    mockBackend();
    await openDialog();
    fireEvent.change(screen.getByPlaceholderText(/refactor auth flow/i), {
      target: { value: "a task" },
    });
    await waitFor(() => expect(roleSelect(1)).toHaveValue(""));

    fireEvent.change(roleSelect(1), { target: { value: "1" } });
    fireEvent.click(screen.getByRole("button", { name: /add participant/i }));
    fireEvent.change(roleSelect(2), { target: { value: "2" } });
    // The model picker overrides the role's default for THIS participant (D8).
    fireEvent.change(modelSelect(2), { target: { value: "m-opus" } });

    expect(createButton()).toBeEnabled();
    fireEvent.click(createButton());

    await waitFor(() =>
      expect(mockInvoke).toHaveBeenCalledWith(
        "create_session",
        expect.objectContaining({
          options: expect.objectContaining({
            participants: [
              { roleId: 1, modelId: null, effort: null, ultracode: null, color: null, label: null },
              { roleId: 2, modelId: "m-opus", effort: null, ultracode: null, color: null, label: null },
            ],
          }),
        }),
      ),
    );
    // The roster is the single source: the solo flag and both model columns are
    // derived from it backend-side, so the dialog must not also assert them.
    const args = mockInvoke.mock.calls.find((c) => c[0] === "create_session")?.[1] as {
      multiParticipant: boolean | null;
      slot0ModelId: string | null;
      slot1ModelId: string | null;
    };
    expect(args.multiParticipant).toBeNull();
    expect(args.slot0ModelId).toBeNull();
    expect(args.slot1ModelId).toBeNull();
  });

  it("stops at the participant cap, wherever the cap is set", async () => {
    mockBackend();
    await openDialog();
    await waitFor(() => expect(roleSelect(1)).toHaveValue(""));

    // Driven off MAX_PARTICIPANTS rather than a hardcoded 2, so raising the cap
    // is a one-line change and not a test rewrite. The cap is a PRODUCT choice,
    // not a runtime limit: the backend accepts MAX_SESSION_PARTICIPANTS = 8 and
    // spawn iterates the roster. It is low because each participant is its own
    // claude-code subprocess with its own context window and its own bill.
    // (The reason that used to sit here — "spawn starts two literally-named
    // agents" — stopped being true when D10 made spawn roster-driven and the
    // bilateral router was deleted. A stale REASON on a live assertion is how
    // someone later concludes the cap cannot be raised.)
    const addButton = () =>
      screen.queryByRole("button", { name: /add participant/i });

    for (let n = 2; n <= MAX_PARTICIPANTS; n++) {
      fireEvent.click(addButton()!);
      expect(roleSelect(n)).toBeInTheDocument();
    }
    expect(addButton()).not.toBeInTheDocument();

    fireEvent.click(
      screen.getByRole("button", {
        name: new RegExp(`remove participant ${MAX_PARTICIPANTS}`, "i"),
      }),
    );
    expect(
      screen.queryByRole("combobox", {
        name: `Participant ${MAX_PARTICIPANTS} role`,
      }),
    ).not.toBeInTheDocument();
    expect(addButton()).toBeInTheDocument();
  });

  it("says which CLI a picked model runs through, and only when there is one to pick", async () => {
    // The picker offers a model whose gateway its CLI cannot talk to like any
    // other. The dialog must name the constraint where the choice is made
    // rather than let it arrive as a spawn error.
    mockBackend();
    await openDialog();
    await waitFor(() => expect(roleSelect(1)).toHaveValue(""));
    expect(screen.getByText(/runs through the claude CLI.*Codex model runs through the codex CLI/i)).toBeInTheDocument();
    expect(
      screen.getByText(/Anthropic Messages API/i),
    ).toBeInTheDocument();
  });

  it("drops the CLI note when there are no models, so it cannot contradict the empty-registry hint", async () => {
    mockBackend();
    const withModels = mockInvoke.getMockImplementation()!;
    mockInvoke.mockImplementation(async (cmd, ...rest) =>
      cmd === "list_models" ? [] : withModels(cmd, ...rest),
    );
    await openDialog();
    await waitFor(() => expect(roleSelect(1)).toHaveValue(""));
    expect(screen.getByText(/No saved models yet/i)).toBeInTheDocument();
    expect(screen.queryByText(/spawns through the claude CLI/i)).toBeNull();
  });

  it("offers an on-mention role, because the user can now summon one", async () => {
    // rc3 D17. This test asserted the OPPOSITE while nothing could wake an
    // `on_mention` participant: inviting one seeded a participant the ring
    // skips and nothing ever reaches. The user naming it is what changed —
    // filtering the mode out of the dialog now hides the whole feature.
    mockBackend([
      role(),
      role({ id: 7, slug: "specialist", display_name: "SPECIALIST", participation_mode: "on_mention" }),
    ]);
    await openDialog();
    await waitFor(() => expect(roleSelect(1)).toHaveValue(""));

    const options = Array.from(roleSelect(1).querySelectorAll("option")).map(
      (o) => o.textContent,
    );
    expect(options).toContain("HANDS");
    expect(options).toContain("SPECIALIST");
  });
});

// ===========================================================================
// rc3 D12 — effort is per participant
// ===========================================================================

describe("New session dialog over another page (`dialogOnly`)", () => {
  /** The dialog as Relay's "+ Session" draws it, up to a create under way. */
  async function creating() {
    mockBackend();
    let answer!: () => void;
    const plain = mockInvoke.getMockImplementation()!;
    mockInvoke.mockImplementation((cmd, args) =>
      cmd === "create_session"
        ? new Promise((resolve) => {
            answer = () => resolve({ id: "s-new" });
          })
        : plain(cmd, args),
    );
    const onCreated = vi.fn();
    const Frame = () => {
      const [open, setOpen] = useState(true);
      return open ? <Dashboard dialogOnly={{ project: "not registered", onClose: () => setOpen(false), onCreated }} /> : null;
    };
    render(
      <QueryClientProvider client={new QueryClient({ defaultOptions: { queries: { retry: false } } })}>
        <MemoryRouter>
          <Frame />
        </MemoryRouter>
      </QueryClientProvider>,
    );
    fireEvent.change(await screen.findByPlaceholderText(/refactor auth flow/), { target: { value: "t" } });
    await waitFor(() => expect(roleSelect(1).querySelectorAll("option").length).toBeGreaterThan(1));
    if (!(roleSelect(1) as HTMLSelectElement).value) fireEvent.change(roleSelect(1), { target: { value: "1" } });
    await waitFor(() => expect(createButton()).toBeEnabled());
    fireEvent.click(createButton());
    await screen.findByRole("button", { name: "Creating…" });
    return { onCreated, answer: () => act(async () => answer()) };
  }

  it("opens the session it created", async () => {
    const { onCreated, answer } = await creating();
    await answer();
    await waitFor(() => expect(onCreated).toHaveBeenCalledTimes(1));
    // A project the list does not have is none, as the list showed it.
    expect(mockInvoke.mock.calls.find(([c]) => c === "create_session")?.[1]).toMatchObject({ project: null });
  });

  it("leaves the user where they are when it was closed before the answer", async () => {
    const { onCreated, answer } = await creating();
    fireEvent.click(screen.getByRole("button", { name: "Cancel" }));
    expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
    await answer();
    expect(onCreated).not.toHaveBeenCalled();
  });
});

describe("New session dialog — which account a participant bills (0090)", () => {
  /** Opus on the default dir, Opus on a second account, and a gateway row. */
  const TWO_ACCOUNTS: ModelView[] = [
    MODELS[0],
    { ...MODELS[0], id: "m-opus-b", display_name: "Opus · acct 2", claude_config_dir: "/Users/me/.claude-acct-2" },
    {
      ...MODELS[0],
      id: "m-deepseek",
      display_name: "DeepSeek",
      provider: "deepseek",
      model_name: "deepseek-v4-pro",
      base_url: "https://api.deepseek.com/anthropic",
      auth_token: "ds-token",
    },
  ];

  it("labels each row with the account its model bills — the dir, default, or the gateway's provider", async () => {
    mockBackend([role({ default_model_id: "m-opus" }), EYES], {}, TWO_ACCOUNTS);
    await openDialog();
    await waitFor(() => expect(roleSelect(1)).toHaveValue(""));
    const label = () => screen.getByTestId("participant-1-account").textContent;
    expect(label()).toBe("bills: —");
    fireEvent.change(roleSelect(1), { target: { value: "1" } });
    expect(label()).toBe("bills: default");
    fireEvent.change(modelSelect(1), { target: { value: "m-opus-b" } });
    expect(label()).toBe("bills: .claude-acct-2");
    fireEvent.change(modelSelect(1), { target: { value: "m-deepseek" } });
    expect(label()).toBe("bills: deepseek");
  });

  it("the Account quick-select moves every subscription row to that account's twin and names the rows it cannot", async () => {
    mockBackend([role({ default_model_id: "m-opus" }), EYES], {}, TWO_ACCOUNTS);
    await openDialog();
    await waitFor(() => expect(roleSelect(1)).toHaveValue(""));
    fireEvent.change(roleSelect(1), { target: { value: "1" } });
    fireEvent.click(screen.getByRole("button", { name: /add participant/i }));
    fireEvent.change(roleSelect(2), { target: { value: "2" } });
    fireEvent.change(modelSelect(2), { target: { value: "m-deepseek" } });

    const quick = screen.getByRole("combobox", { name: /account for every participant/i });
    fireEvent.change(quick, { target: { value: "/Users/me/.claude-acct-2" } });
    // Row 1 (Opus by role default) moved to its twin; the gateway row is not
    // an account and stays.
    expect(modelSelect(1)).toHaveValue("m-opus-b");
    expect(modelSelect(2)).toHaveValue("m-deepseek");
    expect(screen.queryByText(/no saved model on that account/i)).toBeNull();

    // Back to the default: the twin the other way. A row with no twin on the
    // chosen account is the helper test's case (`remapRowsToAccount`).
    fireEvent.change(quick, { target: { value: "default" } });
    expect(modelSelect(1)).toHaveValue("m-opus");
    expect(modelSelect(2)).toHaveValue("m-deepseek");
  });

  it("shows a limit on the row of a model that bills a marked account — and names no other account", async () => {
    const until = new Date(Date.now() + 3 * 3600 * 1000).toISOString();
    const marks: AccountMark[] = [
      {
        config_dir: "/Users/me/.claude-acct-2",
        org_id: "org-2",
        model_name: "claude-opus",
        email: "two@example.com",
        limited_until: until,
        limited_text: "You've hit your session limit · resets 8pm (Asia/Manila)",
        marked_at: new Date().toISOString(),
      },
      // A mark whose reset has passed is not news.
      {
        config_dir: "",
        org_id: "org-1",
        model_name: "claude-opus",
        email: "one@example.com",
        limited_until: new Date(Date.now() - 1000).toISOString(),
        limited_text: "old",
        marked_at: new Date(Date.now() - 7200 * 1000).toISOString(),
      },
      // The same account, another model: not this row's limit.
      {
        config_dir: "/Users/me/.claude-acct-2",
        org_id: "org-2",
        model_name: "claude-fable-5-1",
        email: "two@example.com",
        limited_until: until,
        limited_text: "You've hit your weekly limit · resets Oct 5 at 2pm (Asia/Manila)",
        marked_at: new Date().toISOString(),
      },
    ];
    mockBackend([role({ default_model_id: "m-opus" }), EYES], {}, TWO_ACCOUNTS, marks);
    await openDialog();
    await waitFor(() => expect(roleSelect(1)).toHaveValue(""));
    fireEvent.change(roleSelect(1), { target: { value: "1" } });
    expect(screen.queryByTestId("participant-1-limit")).toBeNull();
    fireEvent.change(modelSelect(1), { target: { value: "m-opus-b" } });
    const limit = screen.getByTestId("participant-1-limit");
    expect(limit.textContent).toMatch(/^limited until about /);
    expect(limit.textContent).not.toMatch(/acct|default|switch|other/i);
    // Exactly one line: the Fable mark on the same account is not Opus's.
    expect(screen.getAllByTestId("participant-1-limit")).toHaveLength(1);
    // The quick-select carries no limit information.
    const quick = screen.getByRole("combobox", { name: /account for every participant/i });
    expect(quick.textContent).not.toMatch(/limit/i);
  });

  it("never offers the quick-select with one account, and shows no limit text beside it", async () => {
    mockBackend([role({ default_model_id: "m-opus" }), EYES]);
    await openDialog();
    await waitFor(() => expect(roleSelect(1)).toHaveValue(""));
    expect(screen.queryByRole("combobox", { name: /account for every participant/i })).toBeNull();
    expect(screen.queryByText(/limited until/i)).toBeNull();
  });
});

describe("account helpers (0090)", () => {
  const opus = MODELS[0];
  const opusB: ModelView = { ...opus, id: "m-opus-b", claude_config_dir: "/Users/me/.claude-acct-2/" };
  const gateway: ModelView = { ...opus, id: "m-ds", provider: "deepseek", model_name: "deepseek-v4-pro", auth_token: "t", base_url: "https://x" };
  const roles = [role({ default_model_id: "m-opus" }), EYES];

  it("accountChoices lists each subscription dir once, trailing slash stripped, gateways excluded", () => {
    expect(accountChoices([opus, opusB, gateway, opusB])).toEqual([
      { dir: "", label: "default (~/.claude)" },
      { dir: "/Users/me/.claude-acct-2", label: ".claude-acct-2" },
    ]);
  });

  it("remapRowsToAccount swaps to the twin, reports a row with none, and leaves gateway rows alone", () => {
    const rows = [
      { key: 1, roleId: 1, modelId: "", effort: null, ultracode: null, color: null, label: "" },
      { key: 2, roleId: 2, modelId: "m-ds", effort: null, ultracode: null, color: null, label: "" },
      { key: 3, roleId: 2, modelId: "m-opus-b", effort: null, ultracode: null, color: null, label: "" },
    ];
    const toB = remapRowsToAccount(rows, "/Users/me/.claude-acct-2", roles, [opus, opusB, gateway]);
    expect(toB.rows.map((r) => r.modelId)).toEqual(["m-opus-b", "m-ds", "m-opus-b"]);
    expect(toB.missing).toEqual([]);
    const back = remapRowsToAccount(toB.rows, "", roles, [opus, opusB, gateway]);
    expect(back.rows.map((r) => r.modelId)).toEqual(["m-opus", "m-ds", "m-opus"]);
    const noTwin = remapRowsToAccount(rows, "/Users/me/.claude-acct-3", roles, [opus, opusB, gateway]);
    expect(noTwin.rows.map((r) => r.modelId)).toEqual(["", "m-ds", "m-opus-b"]);
    expect(noTwin.missing).toEqual([0, 2]);
    expect(accountLabelFor(rows[0], roles, [opus, opusB, gateway])).toBe("default");
    expect(accountLabelFor(rows[2], roles, [opus, opusB, gateway])).toBe(".claude-acct-2");
    expect(accountLabelFor(rows[1], roles, [opus, opusB, gateway])).toBe("deepseek");
  });

  /// 0102: the quick-select is a CLAUDE-account swap. A Codex row bills a
  /// ChatGPT account in its own home, so it is neither offered as a choice nor
  /// moved by one — like a gateway row, it stays where the user put it.
  it("a Codex row is not an account choice and is left alone by the swap", () => {
    const astra: ModelView = {
      ...opus,
      id: "m-astra",
      provider: "openai",
      model_name: "gpt-6-astra",
      claude_config_dir: "/Users/me/.codex-bot-hq",
      runtime: "codex",
    };
    expect(accountChoices([opus, opusB, astra])).toEqual([
      { dir: "", label: "default (~/.claude)" },
      { dir: "/Users/me/.claude-acct-2", label: ".claude-acct-2" },
    ]);
    const rows = [
      { key: 1, roleId: 1, modelId: "m-opus", effort: null, ultracode: null, color: null, label: "" },
      { key: 2, roleId: 2, modelId: "m-astra", effort: null, ultracode: null, color: null, label: "" },
    ];
    const toB = remapRowsToAccount(rows, "/Users/me/.claude-acct-2", roles, [opus, opusB, astra]);
    expect(toB.rows.map((r) => r.modelId)).toEqual(["m-opus-b", "m-astra"]);
    expect(toB.missing).toEqual([]);
    expect(accountLabelFor(rows[1], roles, [opus, opusB, astra])).toBe(".codex-bot-hq");
  });
});

describe("New session dialog — per-participant effort (D12)", () => {
  beforeEach(() => mockInvoke.mockReset());

  it("carries each row's own effort into that row's payload entry", async () => {
    // The effort section used to be two fixed blocks labelled Brian and Rain.
    // The pick now belongs to the ROW, and what this asserts is the CHAIN from
    // a row's select to the entry it lands in — not the select and the payload
    // as two separate facts.
    mockBackend();
    await openDialog();
    fireEvent.change(screen.getByPlaceholderText(/refactor auth flow/i), {
      target: { value: "a task" },
    });
    await waitFor(() => expect(roleSelect(1)).toHaveValue(""));

    fireEvent.change(roleSelect(1), { target: { value: "1" } });
    fireEvent.click(screen.getByRole("button", { name: /add participant/i }));
    fireEvent.change(roleSelect(2), { target: { value: "2" } });

    // Two DIFFERENT values, so a row wired to the other row's state fails.
    fireEvent.change(effortSelect(1), { target: { value: "max" } });
    fireEvent.change(effortSelect(2), { target: { value: "low" } });

    fireEvent.click(createButton());
    await waitFor(() =>
      expect(mockInvoke).toHaveBeenCalledWith("create_session", expect.anything()),
    );
    // A concrete pick carries an explicit `ultracode: false` — the shape that
    // clears a role-default ultracode at reconcile (no-inherit, 2026-08-25).
    expect(sentOptions().participants).toEqual([
      { roleId: 1, modelId: null, effort: "max", ultracode: false, color: null, label: null },
      { roleId: 2, modelId: null, effort: "low", ultracode: false, color: null, label: null },
    ]);
    // The per-slot columns spawn still reads are a projection of those same
    // rows, so they cannot disagree with the roster they came from.
    expect(sentOptions().slot0Effort).toBe("max");
    expect(sentOptions().slot1Effort).toBe("low");
  });

  it("carries a row's ultracode choice into that row's payload entry", async () => {
    mockBackend();
    await openDialog();
    fireEvent.change(screen.getByPlaceholderText(/refactor auth flow/i), {
      target: { value: "a task" },
    });
    await waitFor(() => expect(roleSelect(1)).toHaveValue(""));

    fireEvent.change(roleSelect(1), { target: { value: "1" } });
    fireEvent.change(effortSelect(1), { target: { value: "ultracode" } });

    fireEvent.click(createButton());
    await waitFor(() =>
      expect(mockInvoke).toHaveBeenCalledWith("create_session", expect.anything()),
    );
    // The choice decomposes to the stored pair: xhigh is ultracode's implied
    // level, recorded explicitly so a role that never receives `--settings`
    // still spawns at a truthful CLAUDE_CODE_EFFORT_LEVEL.
    expect(sentOptions().participants).toEqual([
      { roleId: 1, modelId: null, effort: "xhigh", ultracode: true, color: null, label: null },
    ]);
    expect(sentOptions().slot0Ultracode).toBe(true);
    expect(sentOptions().slot0Effort).toBe("xhigh");
  });

  it("offers ultracode only to a role that can edit files, and drops the pick on a switch away", async () => {
    // Ultracode rides in on `--settings`, which spawn injects only on the
    // `edit_files` branch. Gating on the ticked box rather than on slot
    // position is the same rule D11 uses: capability, never role meaning.
    mockBackend([
      role(), // id 1 — read_channel + edit_files
      role({ id: 9, slug: "watcher", display_name: "WATCHER", capabilities: ["read_channel"] }),
    ]);
    await openDialog();
    fireEvent.change(screen.getByPlaceholderText(/refactor auth flow/i), {
      target: { value: "a task" },
    });
    await waitFor(() => expect(roleSelect(1)).toHaveValue(""));

    fireEvent.change(roleSelect(1), { target: { value: "1" } });
    expect(ultracodeOption(1).disabled).toBe(false);

    // With ultracode picked, switching the row to a role that can't take it
    // resets the pick to Default — not just the flag: leaving the paired
    // `xhigh` behind would ship a level the user never chose for that role.
    fireEvent.change(effortSelect(1), { target: { value: "ultracode" } });
    fireEvent.change(roleSelect(1), { target: { value: "9" } });
    expect(ultracodeOption(1).disabled).toBe(true);
    expect(effortSelect(1)).toHaveValue("");

    fireEvent.click(createButton());
    await waitFor(() =>
      expect(mockInvoke).toHaveBeenCalledWith("create_session", expect.anything()),
    );
    expect(sentOptions().participants).toEqual([
      { roleId: 9, modelId: null, effort: null, ultracode: null, color: null, label: null },
    ]);
  });

  it("keeps max and ultracode mutually exclusive within a row", async () => {
    // One select holds one value, so the exclusion is structural now — what's
    // left to pin is that swapping ultracode → max ships max WITH the explicit
    // ultracode clear, never the pair.
    mockBackend();
    await openDialog();
    fireEvent.change(screen.getByPlaceholderText(/refactor auth flow/i), {
      target: { value: "a task" },
    });
    await waitFor(() => expect(roleSelect(1)).toHaveValue(""));

    fireEvent.change(roleSelect(1), { target: { value: "1" } });
    fireEvent.change(effortSelect(1), { target: { value: "ultracode" } });
    expect(effortSelect(1)).toHaveValue("ultracode");

    fireEvent.change(effortSelect(1), { target: { value: "max" } });
    expect(effortSelect(1)).toHaveValue("max");

    fireEvent.click(createButton());
    await waitFor(() =>
      expect(mockInvoke).toHaveBeenCalledWith("create_session", expect.anything()),
    );
    expect(sentOptions().participants).toEqual([
      { roleId: 1, modelId: null, effort: "max", ultracode: false, color: null, label: null },
    ]);
  });
});

// ===========================================================================
// rc3 D11 — the capability warning
// ===========================================================================

describe("New session dialog — capability warning (D11)", () => {
  beforeEach(() => mockInvoke.mockReset());

  /** A role with no write capability ticked. */
  const READ_ONLY = role({
    id: 5,
    slug: "eyes",
    display_name: "EYES",
    capabilities: ["read_channel", "post_channel"],
  });

  it("warns when no participant can edit files — including two of the same role", async () => {
    // The user's framing: bot-hq must not know that EYES are reviewers. It
    // knows only the ticked boxes, so it names what the UNION cannot do.
    // Duplicate roles are NOT special-cased; this is simply one roster whose
    // union is missing `edit_files`.
    mockBackend([READ_ONLY]);
    await openDialog();
    fireEvent.change(screen.getByPlaceholderText(/refactor auth flow/i), {
      target: { value: "a task" },
    });
    await waitFor(() => expect(roleSelect(1)).toHaveValue(""));

    fireEvent.change(roleSelect(1), { target: { value: "5" } });
    fireEvent.click(screen.getByRole("button", { name: /add participant/i }));
    fireEvent.change(roleSelect(2), { target: { value: "5" } });

    const warning = screen.getByRole("status");
    expect(warning).toHaveTextContent(/no participant can edit files/i);
    expect(warning).toHaveTextContent(/review, but nothing in it can act/i);
    // It says what the SET cannot do — never who the roles are.
    expect(warning.textContent).not.toMatch(/reviewer|EYES|HANDS/i);
  });

  it("opens an added slot on the first role not yet on the roster, and warns a reviewer-less pair (round 8)", async () => {
    // The `hands` + `hands-2` session: the second slot used to open on
    // "(choose a role)" and the roster shipped with two executors and nobody
    // able to file findings; the ordinal placeholder read as endorsement.
    const HANDS_ONLY = role({ id: 1, slug: "hands", display_name: "HANDS", capabilities: ["read_channel", "edit_files"] });
    const REVIEWER = role({ id: 2, slug: "eyes", display_name: "EYES", capabilities: ["read_channel", "file_finding"] });
    mockBackend([HANDS_ONLY, REVIEWER]);
    await openDialog();
    fireEvent.change(screen.getByPlaceholderText(/refactor auth flow/i), {
      target: { value: "a task" },
    });
    await waitFor(() => expect(roleSelect(1)).toHaveValue(""));
    fireEvent.change(roleSelect(1), { target: { value: "1" } });
    fireEvent.click(screen.getByRole("button", { name: /add participant/i }));
    // Slot 2 defaults to the next unused role — the reviewer.
    expect(roleSelect(2)).toHaveValue("2");
    expect(screen.queryByRole("status")).not.toBeInTheDocument();
    // Picking HANDS again is allowed — and now says so.
    fireEvent.change(roleSelect(2), { target: { value: "1" } });
    const warning = screen.getByRole("status");
    expect(warning).toHaveTextContent(/no participant can file findings/i);
    expect(warning).toHaveTextContent(/HANDS picked more than once/);
    expect(createButton()).not.toBeDisabled();
  });

  it("does not block Create", async () => {
    mockBackend([READ_ONLY]);
    await openDialog();
    fireEvent.change(screen.getByPlaceholderText(/refactor auth flow/i), {
      target: { value: "a task" },
    });
    await waitFor(() => expect(roleSelect(1)).toHaveValue(""));
    fireEvent.change(roleSelect(1), { target: { value: "5" } });

    expect(screen.getByRole("status")).toBeInTheDocument();
    expect(createButton()).toBeEnabled();
    fireEvent.click(createButton());
    await waitFor(() =>
      expect(mockInvoke).toHaveBeenCalledWith("create_session", expect.anything()),
    );
  });

  it("clears once ONE participant holds edit_files", async () => {
    mockBackend([role(), READ_ONLY]);
    await openDialog();
    await waitFor(() => expect(roleSelect(1)).toHaveValue(""));

    fireEvent.change(roleSelect(1), { target: { value: "5" } });
    expect(screen.getByRole("status")).toHaveTextContent(
      /no participant can edit files/i,
    );

    // The union is what is checked, so one editing participant is enough.
    fireEvent.click(screen.getByRole("button", { name: /add participant/i }));
    fireEvent.change(roleSelect(2), { target: { value: "1" } });
    // (Round 8: this pair still hears that nobody can file findings — the
    // read-only role ticks no `file_finding` box — but the edit gap is gone.)
    expect(screen.queryByRole("status")?.textContent ?? "").not.toMatch(
      /edit files/i,
    );
  });

  it("says nothing while a row still has no role", async () => {
    // A half-picked roster has not made a statement to warn about.
    mockBackend([READ_ONLY]);
    await openDialog();
    await waitFor(() => expect(roleSelect(1)).toHaveValue(""));
    expect(screen.queryByRole("status")).toBeNull();
  });
});

// ===========================================================================
// rc3 D10 — the effort default reads the override store by ROLE SLUG
// ===========================================================================

describe("New session dialog — role-default effort", () => {
  beforeEach(() => mockInvoke.mockReset());

  it("labels Default with the ROLE's configured effort, floors everything else to medium", async () => {
    // One chain: the row's picked role → its slug → that slug's entry in
    // `claude-overrides.json`, else the medium floor. `_all` carries a
    // DIFFERENT value on purpose: since no-inherit (2026-08-25) it must reach
    // nobody — a role without its own entry shows the floor, never `_all`.
    mockBackend([role(), EYES], {
      _all: { effort: "low" },
      per_role: { eyes: { effort: "max" } },
    });
    await openDialog();
    await waitFor(() => expect(roleSelect(1)).toHaveValue(""));

    // No role picked yet → no level is claimed.
    expect(defaultOption(1)).toBe("The role's");

    fireEvent.change(roleSelect(1), { target: { value: "2" } });
    expect(defaultOption(1)).toBe("Default (max)");

    // A role with no entry of its own floors, exactly as spawn does.
    fireEvent.change(roleSelect(1), { target: { value: "1" } });
    expect(defaultOption(1)).toBe("Default (medium)");
  });

  it("shows medium when nothing is configured anywhere — nothing falls through", async () => {
    // The settings.json knob used to be the last fall-through; the dialog no
    // longer reads it at all.
    mockBackend([role(), EYES], {});
    await openDialog();
    await waitFor(() => expect(roleSelect(1)).toHaveValue(""));

    fireEvent.change(roleSelect(1), { target: { value: "1" } });
    await waitFor(() => expect(defaultOption(1)).toBe("Default (medium)"));
  });

  it("labels Default 'ultracode' when that is the role's configured default", async () => {
    mockBackend([role(), EYES], {
      per_role: { hands: { effort: "xhigh", ultracode: true } },
    });
    await openDialog();
    await waitFor(() => expect(roleSelect(1)).toHaveValue(""));

    fireEvent.change(roleSelect(1), { target: { value: "1" } });
    expect(defaultOption(1)).toBe("Default (ultracode)");
  });
});

// ===========================================================================
// rc3 D10 — no participant is displayed by an agent name
// ===========================================================================

describe("New session dialog — no agent names (D10)", () => {
  beforeEach(() => mockInvoke.mockReset());

  it("names nobody Brian or Rain, anywhere in the dialog", async () => {
    mockBackend();
    await openDialog();
    await waitFor(() => expect(roleSelect(1)).toHaveValue(""));

    const dialog = screen.getByRole("dialog", { name: /new session/i });
    expect(dialog.textContent).not.toMatch(/\bbrian\b/i);
    expect(dialog.textContent).not.toMatch(/\brain\b/i);
    // …and the roles the user DID pick from are still offered by their own
    // display names, so this is not passing by rendering nothing.
    expect(dialog.textContent).toMatch(/HANDS/);
  });
});

describe("New session dialog — the frame", () => {
  beforeEach(() => mockInvoke.mockReset());

  // The Add/Edit model dialog was made "wide like the New session dialog" by
  // sharing this one frame — both are the kit's `lg` Dialog now, its fixed,
  // viewport-clamped size; this keeps the two from drifting apart
  // (`ModelsPanel.test.tsx` pins the same size).
  it("is the shared wide frame", async () => {
    mockBackend();
    await openDialog();
    expect(screen.getByRole("dialog", { name: /new session/i })).toHaveClass(
      "h-[min(760px,90vh)]",
      "w-[min(1100px,92vw)]",
    );
  });
});

describe("Dashboard tiles — the Quickview byline (rc3 D10)", () => {
  beforeEach(() => mockInvoke.mockReset());

  /** One session with a Quickview to attribute, plus the roster for it. */
  function mockTile(participants: unknown[], lastAuthor: string) {
    mockInvoke.mockImplementation(async (cmd: string) => {
      switch (cmd) {
        case "list_sessions":
          return [
            {
              id: "s1",
              title: "Refactor auth flow",
              working_repo_path: null,
              base_repo_path: null,
              archived: false,
              created_at: "2026-08-12T00:00:00Z",
              closed_at: null,
              slot0_model_at_spawn: null,
              slot1_model_at_spawn: null,
              multi_participant: true,
              last_message: "Looking at the storage layer now",
              last_author: lastAuthor,
            },
          ];
        case "list_session_participants":
          return participants;
        case "list_pending_tray":
        case "list_projects":
        case "list_models":
        case "list_roles":
          return [];
        case "get_claude_overrides":
          return {};
        case "claude_config_read":
          return { core_knobs: [] };
        // `get_app_setting` / `get_session_phase` are nullable reads; React
        // Query rejects an `undefined` result, so answer them explicitly.
        default:
          return null;
      }
    });
  }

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

  it("attributes the Quickview as ROLE · Model, resolved through the session's roster", async () => {
    // Tested as ONE chain: the stored `last_author` slug goes through
    // `list_session_participants` and comes out as the tile's byline.
    // `SessionTileLoader` exists ONLY to deliver that roster to the tile, and
    // its `authorLabels` prop could be deleted with the suite still green —
    // both halves were pinned and the wire between them was not.
    mockTile(ROSTER, "hands");
    renderDashboard();

    expect(
      await screen.findByText("HANDS · Claude Opus 5"),
    ).toBeInTheDocument();
    expect(
      screen.getByText(/looking at the storage layer now/i),
    ).toBeInTheDocument();
    // The slug is an internal key; it must not reach the tile.
    expect(screen.queryByText("hands")).toBeNull();
  });

  it("does not print a legacy agent name when the roster cannot place the author", async () => {
    // Historic rows keep `author = 'brian'` forever (rc3 D10 — "brian and
    // rain's history can be legacy data"), so the tile has to stay attributed
    // without naming an agent.
    mockTile([], "brian");
    renderDashboard();

    expect(await screen.findByText("Unknown participant")).toBeInTheDocument();
    expect(screen.queryByText(/^brian$/i)).toBeNull();
  });
});

// ===========================================================================
// rc3 D20 — a participant's colour is the user's to pick
// ===========================================================================

describe("New session dialog — participant colour (D20)", () => {
  beforeEach(() => mockInvoke.mockReset());

  it("defaults to the rotation, and carries a pick into that row's payload", async () => {
    // "Rotate" is the DEFAULT, not an absence: the rotation already guarantees
    // no two participants of one session share a hue, so a pick is a preference
    // rather than a fix. It has to reach the backend as a NAME — the palette can
    // be re-themed and a session keeps meaning what its user meant.
    mockBackend([role()]);
    await openDialog();
    await waitFor(() => expect(roleSelect(1)).toHaveValue(""));
    fireEvent.change(roleSelect(1), { target: { value: "1" } });

    // Rotate is pressed to begin with.
    expect(
      screen.getByRole("button", { name: /participant 1 colour: rotate/i }),
    ).toHaveAttribute("aria-pressed", "true");

    fireEvent.click(
      screen.getByRole("button", { name: /participant 1 colour: cyan/i }),
    );
    fireEvent.change(screen.getByPlaceholderText(/refactor auth flow/i), {
      target: { value: "coloured" },
    });
    fireEvent.click(createButton());

    await waitFor(() =>
      expect(mockInvoke).toHaveBeenCalledWith(
        "create_session",
        expect.objectContaining({
          options: expect.objectContaining({
            participants: [
              expect.objectContaining({ roleId: 1, color: "Cyan" }),
            ],
          }),
        }),
      ),
    );
  });

  it("marks a colour another participant picked as taken (feedback #11/#12)", async () => {
    mockBackend([role()]);
    await openDialog();
    await waitFor(() => expect(roleSelect(1)).toHaveValue(""));
    fireEvent.click(screen.getByRole("button", { name: /add participant/i }));
    fireEvent.click(
      screen.getByRole("button", { name: /participant 1 colour: cyan/i }),
    );
    const theirs = screen.getByRole("button", { name: /participant 2 colour: cyan/i });
    expect(theirs).toBeDisabled();
    expect(theirs).toHaveAttribute("title", "Cyan — taken by participant 1");
    // The row that picked it can still see — and unpick — its own choice.
    expect(
      screen.getByRole("button", { name: /participant 1 colour: cyan/i }),
    ).not.toBeDisabled();
    expect(
      screen.getByRole("button", { name: /participant 2 colour: orange/i }),
    ).not.toBeDisabled();
  });

  it("sends the user's name for a participant, and blank means the ordinal", async () => {
    // rc3 D20's other half (migration 0053). The field is an OVERRIDE of
    // something that already works, so the untouched case has to reach the
    // backend as an absence — `""` stored would make "never typed" and
    // "cleared" the same row, and the ordinal is what both should mean.
    mockBackend([role()]);
    await openDialog();
    await waitFor(() => expect(roleSelect(1)).toHaveValue(""));
    fireEvent.change(roleSelect(1), { target: { value: "1" } });

    const nameInput = screen.getByLabelText(/participant 1 name/i);
    // Blank by default, with the ordinal as the placeholder: the user sees what
    // it would be called before deciding to override it.
    expect(nameInput).toHaveValue("");
    expect(nameInput).toHaveAttribute("placeholder", "HANDS");

    // Whitespace is not a name — it must reach the backend as null, exactly as
    // an untouched field does.
    fireEvent.change(nameInput, { target: { value: "   " } });
    fireEvent.change(screen.getByPlaceholderText(/refactor auth flow/i), {
      target: { value: "blank name" },
    });
    fireEvent.click(createButton());
    await waitFor(() =>
      expect(mockInvoke).toHaveBeenCalledWith(
        "create_session",
        expect.objectContaining({
          options: expect.objectContaining({
            participants: [expect.objectContaining({ roleId: 1, label: null })],
          }),
        }),
      ),
    );

  });

  it("trims the name it sends, so padding is not part of it", async () => {
    mockBackend([role()]);
    await openDialog();
    await waitFor(() => expect(roleSelect(1)).toHaveValue(""));
    fireEvent.change(roleSelect(1), { target: { value: "1" } });
    fireEvent.change(screen.getByLabelText(/participant 1 name/i), {
      target: { value: "  Skeptic  " },
    });
    fireEvent.change(screen.getByPlaceholderText(/refactor auth flow/i), {
      target: { value: "named" },
    });
    fireEvent.click(createButton());
    await waitFor(() =>
      expect(mockInvoke).toHaveBeenCalledWith(
        "create_session",
        expect.objectContaining({
          options: expect.objectContaining({
            participants: [
              expect.objectContaining({ roleId: 1, label: "Skeptic" }),
            ],
          }),
        }),
      ),
    );
  });

  it("offers every palette entry, so the picker and the rotation cannot disagree", async () => {
    // Built from PARTICIPANT_COLORS rather than its own list — a picker with a
    // hardcoded set is how a user chooses a colour nothing renders.
    mockBackend([role()]);
    await openDialog();
    await waitFor(() => expect(roleSelect(1)).toHaveValue(""));
    for (const c of PARTICIPANT_COLORS) {
      expect(
        screen.getByRole("button", {
          name: new RegExp(`participant 1 colour: ${c.name}`, "i"),
        }),
      ).toBeInTheDocument();
    }
  });
});

describe("Dashboard tiles — drag to SWAP (ideas.md 2026-08-24, tray c38a216b)", () => {
  beforeEach(() => mockInvoke.mockReset());

  function session(id: string, title: string) {
    return {
      id,
      title,
      working_repo_path: null,
      base_repo_path: null,
      archived: false,
      created_at: "2026-08-12T00:00:00Z",
      closed_at: null,
      slot0_model_at_spawn: null,
      slot1_model_at_spawn: null,
      multi_participant: false,
      last_message: null,
      last_author: null,
    };
  }

  function mockTwoTiles() {
    mockInvoke.mockImplementation(async (cmd: string) => {
      switch (cmd) {
        case "list_sessions":
          return [session("s-1", "First"), session("s-2", "Second")];
        case "swap_session_order":
          return true;
        case "list_session_participants":
        case "list_pending_tray":
        case "list_projects":
        case "list_models":
        case "list_roles":
          return [];
        case "get_claude_overrides":
          return {};
        case "claude_config_read":
          return { core_knobs: [] };
        default:
          return null;
      }
    });
  }

  // The user, 2026-09-25: a pending gate and a halted session showed nothing on
  // their cards. The dashboard reads the halt list and the tray and hands each
  // card what it waits on, by kind.
  it("a card names a pending gate, and a halted session's card says it is your move", async () => {
    mockInvoke.mockImplementation(async (cmd: string) => {
      switch (cmd) {
        case "list_sessions":
          return [session("s-1", "First"), session("s-2", "Second")];
        case "list_pending_tray":
          return [{ session_id: "s-1", kind: "approval", options: ["Approve", "Reject"] }];
        case "list_session_halts":
          return [
            {
              session_id: "s-2",
              declared_by: "hands",
              reason: "First launch passed",
              declared_at: "2026-09-15T04:18:58Z",
              wake_at: null,
            },
          ];
        case "list_session_participants":
        case "list_projects":
        case "list_models":
        case "list_roles":
          return [];
        case "get_claude_overrides":
          return {};
        case "claude_config_read":
          return { core_knobs: [] };
        default:
          return null;
      }
    });
    renderDashboard();
    const first = await screen.findByTestId("tile-wrap-s-1");
    const second = await screen.findByTestId("tile-wrap-s-2");
    await waitFor(() =>
      expect(within(first).getByTestId("needs-you")).toHaveTextContent("approval waiting"),
    );
    expect(within(second).getByTestId("needs-you")).toHaveTextContent("halted — your move");
  });

  it("dates the newer message or halt and includes a Driver watch and a timed wake beside a card", async () => {
    const now = Date.now();
    const stamp = (minutes: number) => new Date(now + minutes * 60_000).toISOString();
    const halt = { declared_at: stamp(-6), declared_by: "hands", reason: "Install passed", wake_at: null };
    mockInvoke.mockImplementation(async cmd => {
      switch (cmd) {
        case "list_sessions": return ["first", "second", "third"].map((id, i) => ({
          ...session(id, id), last_message: i ? "Install starting" : "New work", last_message_at: stamp(i ? -8 : -2),
        }));
        case "list_session_halts": return [
          { ...halt, session_id: "first" },
          { ...halt, session_id: "second", at_rest: true, reason: "automatic stop" },
          { ...halt, session_id: "third", wake_at: stamp(30) },
        ];
        case "list_controller_sessions": return [{ session_id: "second" }];
        case "list_session_watches": return [{ wake: true, condition: JSON.stringify({ kind: "time", at: stamp(45) }) }];
        case "list_pending_tray": return [{ session_id: "third", kind: "question", options: ["Yes", "No"] }];
        case "get_session_runtime": return [{ session_id: "third", activity: "idle" }];
        case "get_session_phase": return null;
        case "get_claude_overrides": return {};
        case "claude_config_read": return { core_knobs: [] };
        default: return [];
      }
    });
    renderDashboard({ inRelay: true });
    const first = within(await screen.findByTestId("tile-wrap-first"));
    const second = within(screen.getByTestId("tile-wrap-second"));
    const third = within(screen.getByTestId("tile-wrap-third"));
    expect(await first.findByText("2m ago")).toBeInTheDocument();
    expect(first.getByText(/New work/)).toBeInTheDocument();
    expect(first.queryByText(/Install passed/)).toBeNull();
    expect(await second.findByText(/wakes at/)).toBeInTheDocument();
    expect(second.queryByText(/automatic stop/)).toBeNull();
    expect(third.getByText("6m ago")).toBeInTheDocument();
    expect(third.getByText(/Install passed/)).toBeInTheDocument();
    expect(third.getByText(/wakes by itself/)).toBeInTheDocument();
    expect(screen.queryByText(/Install starting/)).toBeNull();
    mockInvoke.mockClear();
    act(() => useActivityStore.getState().setActivity("second", "paused", {}));
    await waitFor(() => expect(second.queryByText(/wakes at/)).toBeNull());
    expect(mockInvoke.mock.calls.filter(([name]) => name === "get_session_runtime")).toHaveLength(1);
  });

  // Relay calls a halt its Driver's move or a Driver at rest on every page; the
  // Sessions page it hosts must not call the same session "your move". The
  // classic window keeps its own words and does not even read who drives.
  function haltedSessions() {
    const halt = (session_id: string, more: object) => ({
      session_id,
      declared_by: "hands",
      reason: "Slice built",
      declared_at: "2026-09-15T04:18:58Z",
      wake_at: null,
      ...more,
    });
    mockInvoke.mockImplementation(async (cmd: string) => {
      switch (cmd) {
        case "list_sessions":
          return [session("s-1", "Built"), session("s-2", "The Driver"), session("s-3", "Mine")];
        case "list_session_halts":
          return [
            halt("s-1", { driver: { session_id: "s-2", cannot_be_woken: null } }),
            halt("s-2", { at_rest: true }),
            halt("s-3", {}),
          ];
        case "list_controller_sessions":
          return [{ session_id: "s-2" }];
        case "list_pending_tray":
        case "list_session_participants":
        case "list_projects":
        case "list_models":
        case "list_roles":
          return [];
        case "get_claude_overrides":
          return {};
        case "claude_config_read":
          return { core_knobs: [] };
        default:
          return null;
      }
    });
  }

  it("hosted in Relay, a card says a halt is its Driver's move or a Driver at rest", async () => {
    haltedSessions();
    renderDashboard({ inRelay: true });
    const tile = (id: string) => within(screen.getByTestId(`tile-wrap-${id}`));
    await screen.findByTestId("tile-wrap-s-1");
    await waitFor(() => expect(tile("s-1").getByTestId("quiet-halt")).toHaveTextContent("its Driver's move"));
    expect(tile("s-2").getByTestId("quiet-halt")).toHaveTextContent("at rest");
    expect(tile("s-1").queryByTestId("needs-you")).toBeNull();
    expect(tile("s-2").queryByTestId("needs-you")).toBeNull();
    expect(tile("s-3").getByTestId("needs-you")).toHaveTextContent("halted — your move");
    // A Pause and a turn at work have their word too.
    act(() => {
      useActivityStore.getState().setActivity("s-1", "paused", {});
      useActivityStore.getState().setActivity("s-3", "paused", {});
    });
    expect(tile("s-1").getByTestId("quiet-halt")).toHaveTextContent("paused");
    expect(tile("s-3").queryByTestId("quiet-halt")).toBeNull();
    act(() => useActivityStore.setState(useActivityStore.getInitialState()));
  });

  it("the classic window's cards keep their own words for the same halts", async () => {
    haltedSessions();
    renderDashboard();
    await screen.findByTestId("tile-wrap-s-1");
    await waitFor(() => expect(screen.getAllByTestId("needs-you")).toHaveLength(3));
    expect(screen.queryByTestId("quiet-halt")).toBeNull();
    expect(mockInvoke.mock.calls.some(([cmd]) => cmd === "list_controller_sessions")).toBe(false);
  });

  /** jsdom has neither `PointerEvent` nor `elementFromPoint`: dispatch
   *  mouse-typed pointer events — React and the window listeners read the same
   *  fields — and stub the hit test with the card the pointer is over. */
  function pointer(type: string, target: Element | Window, x: number) {
    fireEvent(target, new MouseEvent(type, { bubbles: true, clientX: x, clientY: 10, button: 0 }));
  }
  function dragTile(from: HTMLElement, over: HTMLElement) {
    const doc = document as unknown as { elementFromPoint?: (x: number, y: number) => Element | null };
    doc.elementFromPoint = () => over;
    pointer("pointerdown", from, 10);
    pointer("pointermove", window, 60);
    pointer("pointerup", window, 60);
    delete doc.elementFromPoint;
  }
  function renderWithSessionRoute() {
    const qc = new QueryClient({ defaultOptions: { queries: { retry: false } } });
    return render(
      <QueryClientProvider client={qc}>
        <MemoryRouter initialEntries={["/"]}>
          <Routes>
            <Route path="/" element={<Dashboard />} />
            <Route path="/sessions/:id" element={<div>SESSION PAGE</div>} />
          </Routes>
        </MemoryRouter>
      </QueryClientProvider>,
    );
  }
  const swaps = () => mockInvoke.mock.calls.filter(([cmd]) => cmd === "swap_session_order");

  // The user, 2026-09-25: "I'm not able to swap the cards places". The swap was
  // HTML5 drag-and-drop, whose drop the Tauri webview never fires; these drive
  // the pointer events it now runs on.
  it("dragging card A onto card B swaps exactly those two", async () => {
    mockTwoTiles();
    renderDashboard();
    const a = await screen.findByTestId("tile-wrap-s-1");
    const b = await screen.findByTestId("tile-wrap-s-2");
    dragTile(a, within(b).getByRole("link"));
    await waitFor(() =>
      expect(mockInvoke).toHaveBeenCalledWith("swap_session_order", { a: "s-1", b: "s-2" }),
    );
  });

  it("a drop back on the same card swaps nothing", async () => {
    mockTwoTiles();
    renderDashboard();
    const a = await screen.findByTestId("tile-wrap-s-1");
    dragTile(a, a);
    await waitFor(() => expect(mockInvoke).toHaveBeenCalledWith("list_sessions", {}));
    expect(swaps()).toHaveLength(0);
  });

  it("a click without movement still opens the card, and swaps nothing", async () => {
    mockTwoTiles();
    renderWithSessionRoute();
    const a = await screen.findByTestId("tile-wrap-s-1");
    pointer("pointerdown", a, 10);
    pointer("pointerup", window, 10);
    fireEvent.click(within(a).getByRole("link"));
    expect(await screen.findByText("SESSION PAGE")).toBeInTheDocument();
    expect(swaps()).toHaveLength(0);
  });

  it("the click that ends a drag does not open the card", async () => {
    mockTwoTiles();
    renderWithSessionRoute();
    const a = await screen.findByTestId("tile-wrap-s-1");
    dragTile(a, a);
    fireEvent.click(within(a).getByRole("link"));
    expect(screen.queryByText("SESSION PAGE")).toBeNull();
    expect(screen.getByTestId("tile-wrap-s-1")).toBeInTheDocument();
  });
});

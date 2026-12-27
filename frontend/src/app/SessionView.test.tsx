import { render, screen, fireEvent, waitFor, act } from "@testing-library/react";
import { describe, it, expect, vi, beforeEach, afterEach } from "vitest";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { useLayoutEffect } from "react";
import { MemoryRouter, Route, Routes, useLocation, useNavigate } from "react-router-dom";
import { invoke } from "@tauri-apps/api/core";
import { StageDeliverySync } from "../Providers";
import { SessionView } from "./SessionView";
import { useActivityStore } from "../stores/activity";
import { useHealthStore } from "../stores/health";
import { useContextStore } from "../stores/context";
import { slotKey } from "../lib/participants";
import { draftKeyFor } from "../components/ChatInput";

class ResizeObserverStub {
  observe() {}
  unobserve() {}
  disconnect() {}
}
vi.stubGlobal("ResizeObserver", ResizeObserverStub);

// rc3 D10: the header roster. Two rows sharing a role is the exact
// configuration the user could not see until the agents said so. Mutable so a
// test can hand the view a roster whose SPAWNABLE order differs from its turn
// positions — see the disabled-row test below.
/** The session's phase, and what `advance_session_phase` was called with. */
const phaseFixture = vi.hoisted(() => ({ value: null as string | null }));
const advanceCall = vi.hoisted(() => ({
  args: null as Record<string, unknown> | null,
  reject: null as { kind: string; message: string } | null,
}));

const roster = vi.hoisted(() => ({
  live: true,
  rows: [] as unknown[],
  default: [
    {
      id: 1,
      slug: "eyes",
      role_display_name: "EYES",
      model_display_name: "Claude Opus 5",
      turn_position: 0,
      participation_mode: "active",
      enabled: true,
    },
    {
      id: 2,
      slug: "eyes-2",
      role_display_name: "EYES",
      model_display_name: "DeepSeek R2",
      turn_position: 1,
      participation_mode: "active",
      enabled: true,
    },
  ] as unknown[],
}));

// rc3 P1: what `get_participant_system_prompt` answers, and what it was asked.
// Mutable so one test can hand back a prompt and another an absence, and so the
// slug the view sent is assertable — attribution is the half of P1 that a
// rendered string alone does not pin.
const promptCall = vi.hoisted(() => ({
  reply: {} as Record<string, unknown>,
  lastArgs: null as Record<string, unknown> | null,
}));

// rc3 P7: the recorded context readings a participant's meter opens onto.
const readingsCall = vi.hoisted(() => ({
  rows: [] as unknown[],
  lastArgs: null as Record<string, unknown> | null,
}));

// Keyed invoke mock: `get_session` must return a session row or the view
// renders its not-found state; everything else gets an empty default.
const tray: { rows: unknown[] } = { rows: [] };
const stage = vi.hoisted(() => ({ slot: null as { id: string; text: string; picks: unknown[] } | null }));

/** A pending APPROVAL row — `isApproval` is options === ["Approve","Reject"].
 *  rc3 D33 gives an approval the input slot, which UNMOUNTS ChatInput. */
const APPROVAL_ROW = {
  choice_id: "gate-1",
  session_id: "s1",
  agent: "hands",
  prompt: "Run gated command?",
  options: ["Approve", "Reject"],
  status: "pending",
  asked_at: "2026-08-17T00:00:00Z",
  answered_at: null,
  picked: null,
};

// What the close dialog reads, and what the close was asked with.
const closing = vi.hoisted(() => ({ of: {} as Record<string, unknown>, seen: null as unknown, changed: null as unknown, asked: [] as Record<string, unknown>[] }));

// What `rename_session` was asked with, and how it answers.
const renamed = vi.hoisted(() => ({ asked: [] as Record<string, unknown>[], answer: Promise.resolve() as Promise<unknown> }));

vi.mock("@tauri-apps/api/core", () => ({
  invoke: vi.fn((cmd: string, args?: Record<string, unknown>) => {
    switch (cmd) {
      case "get_participant_system_prompt":
        promptCall.lastArgs = args ?? null;
        return Promise.resolve(promptCall.reply);
      case "list_participant_context_readings":
        readingsCall.lastArgs = args ?? null;
        return Promise.resolve(readingsCall.rows);
      case "get_session_runtime":
        return Promise.resolve(roster.live ? [{ session_id: "s1", activity: "idle" }] : []);
      case "get_session":
        return Promise.resolve({
          id: "s1",
          title: "Subtab test session",
          working_repo_path: null,
          base_repo_path: null,
          archived: false,
          created_at: "2026-07-18T00:00:00Z",
          closed_at: null,
          slot0_model_at_spawn: null,
          slot1_model_at_spawn: null,
          multi_participant: true,
        });
      case "get_session_phase":
        return Promise.resolve(phaseFixture.value);
      case "advance_session_phase":
        advanceCall.args = args ?? null;
        if (advanceCall.reject) return Promise.reject(advanceCall.reject);
        return Promise.resolve(null);
      case "list_session_participants":
        return Promise.resolve(roster.rows);
      case "get_staged_response":
        return Promise.resolve(stage.slot);
      case "list_session_tray":
        return Promise.resolve(tray.rows);
      case "rename_session":
        renamed.asked.push(args ?? {});
        return renamed.answer;
      case "check_session_dirty":
        return Promise.resolve(closing.of[args!["sessionId"] as string] ?? closing.seen);
      case "close_session":
        closing.asked.push(args ?? {});
        return Promise.resolve(closing.changed);
      default:
        return Promise.resolve([]);
    }
  }),
}));

// Records each subscribed handler by event name so a test can DELIVER an
// event. The old mock resolved to a no-op unlisten and captured nothing, which
// made every event-driven path in this view — 19 distinct event names across
// the frontend — unreachable from here.
//
// Keyed by NAME, which is only sound because each name has exactly one
// subscriber today. A second subscriber would silently replace the first and a
// test asserting "the handler exists" would then be exercising the wrong one —
// so that assumption throws instead of degrading. React runs an effect's
// cleanup before re-running it, so a legitimate re-subscribe unlistens first
// and does not trip this.
vi.mock("@tauri-apps/api/event", () => {
  const listeners = new Map<string, (e: { payload: unknown }) => void>();
  return {
    listen: vi.fn((name: string, handler: (e: { payload: unknown }) => void) => {
      if (listeners.has(name)) {
        throw new Error(
          `two live subscribers to "${name}" — this mock keys handlers by name, ` +
            `so the second would hide the first and any "the handler exists" ` +
            `assertion would silently exercise the wrong one`,
        );
      }
      listeners.set(name, handler);
      return Promise.resolve(() => listeners.delete(name));
    }),
    __listeners: listeners,
  };
});

/** Goes to another session's page, as a link does: the view stays. */
let goTo: (path: string) => void;
/** Runs once the page of another path stands, before any effect of the view. */
let onArrival = () => {};
function Elsewhere() {
  goTo = useNavigate();
  const { pathname } = useLocation();
  useLayoutEffect(() => onArrival(), [pathname]);
  return null;
}

const newClient = () => new QueryClient({ defaultOptions: { queries: { retry: false } } });

function renderSessionView(qc = newClient()) {
  return render(
    <QueryClientProvider client={qc}>
      <StageDeliverySync />
      <MemoryRouter initialEntries={["/session/s1"]}>
        <Elsewhere />
        <Routes>
          <Route path="/session/:sessionId" element={<SessionView />} />
        </Routes>
      </MemoryRouter>
    </QueryClientProvider>,
  );
}

// The zustand runtime stores are module-global — reset between tests so a
// seeded slot/slug key cannot leak into a test that assumes nothing reported.
beforeEach(() => {
  useActivityStore.setState({ bySession: {}, busyBySession: {} });
  useHealthStore.setState({ bySession: {} });
  useContextStore.setState({ bySession: {} });
  roster.rows = roster.default;
  roster.live = true;
  promptCall.reply = {};
  promptCall.lastArgs = null;
  readingsCall.rows = [];
  readingsCall.lastArgs = null;
  phaseFixture.value = null;
  advanceCall.args = null;
  tray.rows = [];
  stage.slot = null;
  localStorage.clear();
});

/** The worker's own line in the turn-status row: `<label> is working`. */
function workerLine(): string {
  // The name + verb only: the turn-age/tool-count span (feedback #44/#45) is
  // pinned by ChatInput's own test, not by these rc3 D10 naming checks.
  const line = screen.getByText("is working").parentElement!;
  const age = line.querySelector('[data-testid="turn-age"]')?.textContent ?? "";
  return line.textContent!.replace(age, "");
}

describe("SessionView phase control (round 4)", () => {
  /**
   * **The affordance the harness had already promised.** `bridge/tray.rs`
   * documented `request_phase_advance`'s first response path as "Click the phase
   * chip -> AppState::advance_phase", and `protocol.rs` shipped that to every
   * agent — while no Tauri command wrote the phase and this header rendered
   * plain text. The tool could only ever be declined.
   *
   * Asserted as the WIRE: the control is rendered AND changing it invokes the
   * command with the picked target. A test that only queried for the control
   * would pass over a `<select>` wired to nothing, which is the same shape as
   * the false documentation it replaces.
   */
  it("invokes advance_session_phase when the user picks a phase", async () => {
    roster.rows = roster.default;
    phaseFixture.value = "investigate";
    renderSessionView();
    const control = await screen.findByLabelText("Session phase");
    fireEvent.change(control, { target: { value: "apply" } });
    await waitFor(() =>
      expect(advanceCall.args).toEqual({ sessionId: "s1", target: "apply" }),
    );
  });

  /**
   * A REFUSED advance says so (round 8). The select snapped back with no
   * message — the backend's reason (an open gate, unresolved findings) was
   * caught and dropped, so a refusal looked like a mis-click.
   */
  it("shows the backend's reason when the advance is refused", async () => {
    roster.rows = roster.default;
    phaseFixture.value = "investigate";
    // The shape a Tauri command rejects with (`AppError`), as mapError passes it through.
    advanceCall.reject = { kind: "Internal", message: "an approval gate is open" };
    try {
      renderSessionView();
      const control = await screen.findByLabelText("Session phase");
      fireEvent.change(control, { target: { value: "apply" } });
      const alert = await screen.findByRole("alert");
      expect(alert.textContent).toContain("an approval gate is open");
    } finally {
      advanceCall.reject = null;
    }
  });
});

describe("SessionView roster — what a participant was spawned with (0061)", () => {
  /**
   * **The MOUNT, not the component.** `SpawnBadge.test.tsx` pins what the badge
   * renders for a given row; it says nothing about whether SessionView renders
   * it at all. Deleting the `<SpawnBadge/>` line left the whole suite green
   * until this test existed — the reviewer predicted exactly that, on the
   * grounds that a change which looks like rendering is where the wire check
   * gets skipped.
   *
   * It also has to run through `list_session_participants`, because the fields
   * only reach the badge if the roster query carries them.
   */
  it("renders the recorded spawn knobs on the roster row", async () => {
    roster.rows = [
      {
        ...(roster.default[0] as Record<string, unknown>),
        effort: "high",
        ultracode: null,
        effort_at_spawn: "high",
        ultracode_at_spawn: null,
        spawn_knobs_recorded: true,
        account_dir_at_spawn: null,
        account_email_at_spawn: null,
      },
      {
        ...(roster.default[1] as Record<string, unknown>),
        effort: null,
        ultracode: null,
        effort_at_spawn: null,
        ultracode_at_spawn: null,
        spawn_knobs_recorded: false,
        account_dir_at_spawn: null,
        account_email_at_spawn: null,
      },
    ];
    renderSessionView();
    // The recorded row shows its value...
    expect(await screen.findByText("high")).toBeInTheDocument();
    // ...and the unrecorded one shows nothing rather than guessing "default",
    // which is the distinction `spawn_knobs_recorded` exists to carry.
    expect(screen.queryByText("default")).not.toBeInTheDocument();
  });
});

describe("SessionView roster — which account a participant bills (0090)", () => {
  /**
   * The same mount argument as the 0061 test above: the chip reads the SPAWN
   * SNAPSHOT fields off the roster query, so it only exists if SessionView
   * renders it and the query carries them. Two rows on the same model id
   * are told apart by it; a row with no snapshot (pre-0090, or a gateway
   * participant) shows nothing rather than guessing.
   */
  it("shows the snapshot's email, else the dir, else nothing", async () => {
    roster.rows = [
      {
        ...(roster.default[0] as Record<string, unknown>),
        spawn_knobs_recorded: false,
        account_dir_at_spawn: "/Users/me/.claude-acct-2",
        account_email_at_spawn: "two@example.com",
      },
      {
        ...(roster.default[1] as Record<string, unknown>),
        spawn_knobs_recorded: false,
        account_dir_at_spawn: null,
        account_email_at_spawn: null,
      },
    ];
    renderSessionView();
    // The two do not bill one known account, so each chip carries a SHORT
    // tag (the visual pass, S4), the full account in its title.
    const chip = await screen.findByTestId("participant-account-eyes");
    expect(chip).toHaveTextContent("acct-2");
    expect(chip).toHaveAttribute("title", "Bills two@example.com (/Users/me/.claude-acct-2)");
    expect(screen.queryByTestId("participant-account-eyes-2")).not.toBeInTheDocument();
    expect(screen.queryByTestId("session-account")).not.toBeInTheDocument();
  });

  it("names a shared account ONCE for the session, not on every chip", async () => {
    roster.rows = (roster.default as Record<string, unknown>[]).map((r) => ({
      ...r,
      spawn_knobs_recorded: false,
      account_dir_at_spawn: "/Users/me/.claude-acct-2",
      account_email_at_spawn: "two@example.com",
    }));
    renderSessionView();
    const shared = await screen.findByTestId("session-account");
    expect(shared).toHaveTextContent("two@example.com");
    expect(shared).toHaveAttribute("title", "Bills two@example.com (/Users/me/.claude-acct-2)");
    expect(screen.queryByTestId("participant-account-eyes")).not.toBeInTheDocument();
  });
});

describe("SessionView turn-status line (rc3 D10)", () => {
  it("names the working participant as ROLE · Model, resolved through the roster", async () => {
    // Tested as ONE chain: the busy map's key goes through
    // `list_session_participants` and comes out as the rendered status line.
    // Pinning `ChatInput`'s rendering and the roster lookup separately would
    // not catch a SessionView that stops handing the resolver down — which is
    // exactly the state this test was written against (the whole `busyLabel`
    // prop could be deleted with the suite still green).
    //
    // The key is a SLOT key because that is what `session:activity` produces:
    // `slot0_busy` / `slot1_busy` are frozen wire naming turn slots 0 and 1
    // (`src/core/activity.rs` fills them from `slugs.get(0)` / `.get(1)`).
    useActivityStore.setState({
      bySession: { s1: "busy" },
      busyBySession: { s1: { [slotKey(0)]: true } },
    });
    renderSessionView();
    await screen.findByLabelText("Workspace");

    expect(workerLine()).toBe("EYES · Claude Opus 5is working");
  });

  it("says the participant is unknown rather than printing the internal key", async () => {
    // A busy flag for a slot the roster cannot account for. Printing the raw
    // key here is what put "brian is working" on screen, because the frontend
    // used to unpack the frozen pair under the literal slugs `brian` / `rain`.
    useActivityStore.setState({
      bySession: { s1: "busy" },
      busyBySession: { s1: { brian: true } },
    });
    renderSessionView();
    await screen.findByLabelText("Workspace");

    expect(workerLine()).toBe("Unknown participantis working");
    expect(workerLine()).not.toMatch(/brian/i);
  });
});

describe("SessionView health dots + context meters (rc3 D10)", () => {
  it("finds a participant's runtime state under EITHER key the backend emits", async () => {
    // The two halves disagreed silently. `get_session_runtime`'s
    // `slot0_health` / `slot1_health` are SLOT-shaped (filled from
    // `handle.participants.get(0)` / `.get(1)`), while the live
    // `session:agent_health` event keys by the participant's own slug. A
    // lookup keyed to one space alone leaves the other blank — and a blank dot
    // renders as a healthy one, so nothing looks wrong.
    useHealthStore.setState({
      // Slot-keyed, as the mount backfill seeds it.
      // Slug-keyed, as the live event seeds it.
      bySession: { s1: { [slotKey(0)]: "stalled", "eyes-2": "dead" } },
    });
    useContextStore.setState({
      bySession: {
        s1: {
          // Slug-keyed, as the live event seeds it.
          eyes: { usedTokens: 620_000, contextWindow: 1_000_000 },
          // Slot-keyed, as the backfill seeds it — and the SECOND slot, so
          // resolving it needs this row's place in the roster, not the row.
          [slotKey(1)]: { usedTokens: 310_000, contextWindow: 1_000_000 },
        },
      },
    });
    renderSessionView();
    await screen.findByLabelText("Workspace");

    expect(
      screen.getByLabelText(
        "EYES · Claude Opus 5 stalled — no response, possibly hung",
      ),
    ).toBeInTheDocument();
    expect(
      screen.getByLabelText("EYES-2 · DeepSeek R2 stopped — gave up after errors"),
    ).toBeInTheDocument();
    expect(
      screen.getByLabelText("EYES · Claude Opus 5 context 62 percent used"),
    ).toBeInTheDocument();
    expect(
      screen.getByLabelText("EYES-2 · DeepSeek R2 context 31 percent used"),
    ).toBeInTheDocument();
  });

  it("shows a grey dot only for enabled participants without a runtime and updates on start", async () => {
    roster.live = false;
    roster.rows = [roster.default[0], { ...(roster.default[1] as object), enabled: false }];
    renderSessionView();
    expect(await screen.findByLabelText("EYES · Claude Opus 5 not running")).toHaveClass("bg-muted");
    expect(screen.getAllByText("not running")).toHaveLength(1);
    roster.live = true;
    act(() => useActivityStore.getState().setActivity("s1", "idle", {}));
    expect(await screen.findByLabelText("EYES · Claude Opus 5 running")).toHaveClass("bg-success");
    expect(screen.queryByText("not running")).toBeNull();
  });

  it("leaves a participant nothing reported for reading as healthy, not as another's state", async () => {
    // Slot 1 has no entry in either space; it must not inherit slot 0's.
    useHealthStore.setState({ bySession: { s1: { [slotKey(0)]: "dead" } } });
    renderSessionView();
    await screen.findByLabelText("Workspace");

    expect(
      screen.getByLabelText("EYES · Claude Opus 5 stopped — gave up after errors"),
    ).toBeInTheDocument();
    expect(
      screen.getByLabelText("EYES-2 · DeepSeek R2 running"),
    ).toBeInTheDocument();
  });

  it("attributes a slot to the row that RUNS in it, not the row at that turn position", async () => {
    // `get_session_runtime` fills its pair from `handle.participants.get(0)`,
    // and `handle.participants` is `spawnable(roster)` — the enabled,
    // non-on-demand rows. A disabled row still holds turn position 0, so slot 0
    // here belongs to the row at turn position 1. Keying the lookup off
    // `turn_position` showed the running participant's health on the row that
    // is not running, and left the running one blank.
    roster.rows = [
      { ...(roster.default[0] as object), enabled: false },
      roster.default[1],
    ];
    useHealthStore.setState({ bySession: { s1: { [slotKey(0)]: "dead" } } });
    renderSessionView();
    await screen.findByLabelText("Workspace");

    expect(
      screen.getByLabelText("EYES-2 · DeepSeek R2 stopped — gave up after errors"),
    ).toBeInTheDocument();
    expect(
      screen.getByLabelText("EYES · Claude Opus 5 running"),
    ).toBeInTheDocument();
  });
});

describe("SessionView header roster (rc3 D10)", () => {
  it("names every participant as ROLE · Model while the session runs", async () => {
    // The user's live complaint: "I accidentally set the two agents to EYES +
    // EYES, there's no way for me to know that until they explicitly said in
    // the session, so I forced closed the session." The composition has to be
    // legible from the header, not inferred from what the agents say.
    renderSessionView();
    await screen.findByLabelText("Workspace");

    const header = screen.getByRole("banner");
    expect(header).toHaveTextContent("EYES · Claude Opus 5");
    expect(header).toHaveTextContent("EYES-2 · DeepSeek R2");
    // Slugs are internal keys — the header must not print them.
    expect(header.textContent).not.toMatch(/eyes-2/);
    // …and no participant is named after an agent (rc3 D10).
    expect(header.textContent).not.toMatch(/\bbrian\b/i);
    expect(header.textContent).not.toMatch(/\brain\b/i);
  });
});

describe("SessionView without subtabs", () => {
  // The Context and Terminal subtabs were removed (2026-12): the workspace is
  // the whole view, with no subtab row above it.
  it("shows the workspace with no subtab row", async () => {
    renderSessionView();
    expect(await screen.findByPlaceholderText("Broadcast to every participant…")).toBeInTheDocument();
    expect(screen.getByRole("separator")).toBeInTheDocument();
    expect(screen.queryByRole("tablist", { name: "Session tabs" })).toBeNull();
    for (const gone of ["Workspace", "Context", "Terminal"]) {
      expect(screen.queryByRole("tab", { name: gone })).toBeNull();
    }
  });
});

describe("SessionView composed system prompt (rc3 P1)", () => {
  it("opens the prompt of the participant whose chip was clicked", async () => {
    // The defect P1 closes is that ~48 KB of standing instruction — appended
    // to claude-code's own system prompt — was visible to nobody. Asserted as
    // ONE chain: the chip's slug goes out on the invoke and the answer comes
    // back under that participant's heading. Two participants share a ROLE
    // here, which is exactly the roster where showing the wrong one would look
    // right.
    promptCall.reply = {
      slug: "eyes-2",
      content: "SENTINEL_PROMPT_BODY_Q4\n\n## Capabilities",
      bytes: 41,
      unavailable: null,
    };
    renderSessionView();
    fireEvent.click(
      await screen.findByRole("button", { name: "EYES-2 · DeepSeek R2" }),
    );

    const dialog = await screen.findByRole("dialog", {
      name: "EYES-2 · DeepSeek R2 — composed system prompt",
    });
    expect(promptCall.lastArgs).toEqual({ sessionId: "s1", slug: "eyes-2" });
    expect(dialog).toHaveTextContent("SENTINEL_PROMPT_BODY_Q4");
    // The append caveat is stated every time, and NOT inside the prompt body:
    // pasted into the text it would read as one more instruction the agent got.
    expect(dialog).toHaveTextContent(/APPENDS this to claude-code's own system prompt/);
    expect(
      dialog.querySelector("pre")?.textContent,
    ).not.toMatch(/APPENDS/);
  });

  it("shows why a prompt is missing instead of an empty pane", async () => {
    // A blank viewer teaches the user that the prompt is empty, which is the
    // opposite of what this view exists to show.
    promptCall.reply = {
      slug: "eyes",
      content: null,
      bytes: 0,
      unavailable: "This session has no live agents.",
    };
    renderSessionView();
    fireEvent.click(
      await screen.findByRole("button", { name: "EYES · Claude Opus 5" }),
    );

    const dialog = await screen.findByRole("dialog", {
      name: "EYES · Claude Opus 5 — composed system prompt",
    });
    expect(dialog).toHaveTextContent("This session has no live agents.");
    // No byte count and no append caveat: there is no prompt to describe.
    expect(dialog).not.toHaveTextContent(/APPENDS/);
  });
});

describe("SessionView context readings (rc3 P7)", () => {
  it("offers the recorded readings even when no meter is showing", async () => {
    // The state the 2026-08-12 death happened in: a provider that reports no
    // `contextWindow`, so the meter renders nothing and nobody could have been
    // warned. The badge is still reachable, and the history explains WHY there
    // is no percentage — that is the whole point of persisting the absences.
    readingsCall.rows = [
      {
        model: null,
        used_tokens: null,
        reported_window: null,
        verdict: "no_window",
        created_at: "2026-08-13T00:10:00Z",
      },
      {
        model: "claude-opus-5",
        used_tokens: 620000,
        reported_window: 1000000,
        verdict: "usable",
        created_at: "2026-08-13T00:11:00Z",
      },
    ];
    renderSessionView();
    // No context store state is seeded, so no participant has a live meter.
    fireEvent.click(
      await screen.findByRole("button", {
        name: "EYES-2 · DeepSeek R2 context history",
      }),
    );

    const dialog = await screen.findByRole("dialog", {
      name: "EYES-2 · DeepSeek R2 — context readings",
    });
    expect(readingsCall.lastArgs).toEqual({ sessionId: "s1", slug: "eyes-2" });
    expect(dialog).toHaveTextContent("no_window");
    // A missing operand is printed as a dash, never as a substituted figure —
    // the meter's denominator must not be quietly back-filled from config.
    expect(dialog.querySelector("pre")?.textContent).toContain("— / —");
    expect(dialog.querySelector("pre")?.textContent).toContain(
      "620,000 / 1,000,000 (62%)",
    );
  });

  it("says so when a participant has no recorded readings", async () => {
    readingsCall.rows = [];
    renderSessionView();
    fireEvent.click(
      await screen.findByRole("button", {
        name: "EYES · Claude Opus 5 context history",
      }),
    );
    const dialog = await screen.findByRole("dialog", {
      name: "EYES · Claude Opus 5 — context readings",
    });
    expect(dialog).toHaveTextContent("No readings recorded");
  });

  /// **The wire: a staged delivery clears the PERSISTED draft.**
  ///
  /// Lives here rather than in `ChatInput.test.tsx` because the production line
  /// is in the window's `session:stage_delivered` handler, and that file
  /// imports only `ChatInput`. Two tests written there first could not execute
  /// it — one performed the `removeItem` itself and asserted the result — so
  /// deleting the production call left both green (round 6, EYES `98391847`).
  ///
  /// **And a first attempt HERE was green too**, for a different reason worth
  /// recording: with `ChatInput` mounted, its own `deliveredTick` effect calls
  /// `updateValue("")`, which removes the same key. Two mechanisms, one
  /// observation — round 4's lesson verbatim. The only state that isolates the
  /// `SessionView` line is the one the bug actually needs: an approval holding
  /// the input slot, so `ChatInput` is UNMOUNTED and cannot do the clearing.
  it("clears the persisted draft even with the composer unmounted", async () => {
    tray.rows = [APPROVAL_ROW];
    const client = newClient();
    const key = ["get_staged_response", { sessionId: "s1" }];
    stage.slot = { id: "A", text: "queued while they work", picks: [] };
    localStorage.setItem(draftKeyFor("s1"), stage.slot.text);
    renderSessionView(client);
    await screen.findByLabelText("Workspace");
    await waitFor(() => expect(client.getQueryData(key)).toEqual(stage.slot));
    // The gate has the slot, so there is no COMPOSER to hear the tick. The
    // property is the composer's absence, not a textbox-free page — the gate
    // legitimately carries its own small <input> now (the Batch-8
    // rejection-reason field). The composer is the page's one <textarea>, so
    // that structural fact is the query; a role+name match would be vacuous
    // here (the textarea has no aria-label).
    await waitFor(() =>
      expect(document.querySelector("textarea")).toBeNull(),
    );

    const events = (await import("@tauri-apps/api/event")) as unknown as {
      __listeners: Map<string, (e: { payload: unknown }) => void>;
    };
    const deliver = events.__listeners.get("session:stage_delivered");
    expect(deliver, "the window must subscribe to session:stage_delivered").toBeTruthy();
    stage.slot = null;
    await act(async () => deliver!({ payload: { session_id: "s1", id: "A" } }));
    expect(client.getQueryData(key)).toBeNull();

    expect(
      localStorage.getItem(draftKeyFor("s1")),
      "with the composer unmounted, nothing else can clear this key — the sent \
       message stays in localStorage and the box re-seeds from it on remount",
    ).toBeNull();
  });

  it("leaves another session's draft alone", async () => {
    tray.rows = [APPROVAL_ROW];
    localStorage.setItem(draftKeyFor("s2"), "someone else's draft");
    renderSessionView();
    await screen.findByLabelText("Workspace");
    const events = (await import("@tauri-apps/api/event")) as unknown as {
      __listeners: Map<string, (e: { payload: unknown }) => void>;
    };
    await act(async () =>
      events.__listeners.get("session:stage_delivered")!({
        payload: { session_id: "s1" },
      }),
    );
    expect(localStorage.getItem(draftKeyFor("s2"))).toBe("someone else's draft");
  });
});

describe("SessionView close", () => {
  it("names what stays and what goes, and deletes the kept files only by the second button", async () => {
    closing.asked = [];
    closing.seen = {
      has_repo: true,
      dirty_count: 0,
      worktree: {
        kept_whole: null,
        files: [{ name: "REPORT.md", size: "12 bytes" }],
        build: [{ name: "target/", size: "3.0 GB" }],
        digest: "d1",
      },
    };
    for (const [button, word] of [["Force-close", {}], ["Close and delete these too", { deleteShown: "d1" }]] as const) {
      const { unmount } = renderSessionView();
      fireEvent.click(await screen.findByRole("button", { name: "Close session" }));
      expect(await screen.findByText("REPORT.md (12 bytes)")).toBeInTheDocument();
      expect(screen.getByText("Kept in its worktree:")).toBeInTheDocument();
      expect(screen.getByText("Deleted as build output:")).toBeInTheDocument();
      expect(screen.getByText("target/ (3.0 GB)")).toBeInTheDocument();
      fireEvent.click(screen.getByRole("button", { name: button }));
      await waitFor(() => expect(closing.asked.at(-1)).toEqual({ sessionId: "s1", archive: true, ...word }));
      unmount();
    }
    expect(closing.asked).toHaveLength(2);
  });

  it("asks again with the new list when the files changed since they were shown", async () => {
    const list = (name: string, digest: string) => ({
      has_repo: true,
      dirty_count: 0,
      worktree: { kept_whole: null, files: [{ name, size: "12 bytes" }], build: [], digest },
    });
    closing.asked = [];
    closing.seen = list("REPORT.md", "d1");
    closing.changed = list("late.log", "d2");
    renderSessionView();
    fireEvent.click(await screen.findByRole("button", { name: "Close session" }));
    fireEvent.click(await screen.findByRole("button", { name: "Close and delete these too" }));
    expect(await screen.findByText("late.log (12 bytes)")).toBeInTheDocument();
    expect(screen.getByText(/have changed since they were listed here\. Nothing was deleted, and the session is still open\./)).toBeInTheDocument();
    expect(screen.queryByText("REPORT.md (12 bytes)")).toBeNull();
    closing.changed = null;
    fireEvent.click(screen.getByRole("button", { name: "Close and delete these too" }));
    await waitFor(() => expect(closing.asked.map((a) => a.deleteShown)).toEqual(["d1", "d2"]));
  });

  describe("when another session is shown meanwhile", () => {
    const list = (name: string, digest: string) => ({
      has_repo: true,
      dirty_count: 0,
      worktree: { kept_whole: null, files: [{ name, size: "12 bytes" }], build: [], digest },
    });
    const ask = async () => fireEvent.click(await screen.findByRole("button", { name: "Close session" }));
    const settled = () => act(() => new Promise((r) => setTimeout(r, 20)));
    beforeEach(() => {
      closing.asked = [];
      closing.changed = null;
      closing.of = { s2: list("second.log", "d2") };
    });
    afterEach(() => {
      closing.of = {};
    });

    it("gives it neither the title typed for the one before nor the error of its rename", async () => {
      renamed.asked = [];
      let fail = () => {};
      renamed.answer = new Promise((_, no) => (fail = () => no({ kind: "Internal", message: "busy" })));
      const box = () => screen.queryByRole("textbox", { name: "Session title" });
      const type = async (value: string) => {
        fireEvent.click(await screen.findByRole("button", { name: "Rename session" }));
        fireEvent.change(box()!, { target: { value } });
      };
      try {
        // The other one was read before: its page stands at once.
        const client = newClient();
        await client.prefetchQuery({ queryKey: ["get_session", { sessionId: "s2" }], queryFn: () => invoke("get_session") });
        renderSessionView(client);
        await type("fix the lexer");
        fireEvent.keyDown(box()!, { key: "Enter" });
        await type("fix the parser");
        // The field loses the focus as the other page comes, before any effect.
        let there: HTMLElement | null | undefined;
        onArrival = () => {
          there = box();
          if (there) fireEvent.blur(there);
        };
        act(() => goTo("/session/s2"));
        onArrival = () => {};
        expect([there, box()]).toEqual([null, null]);
        fail();
        await settled();
        expect(box()).toBeNull();
        expect(screen.queryByText("Rename failed:")).toBeNull();
        expect(renamed.asked).toEqual([{ sessionId: "s1", title: "fix the lexer" }]);
        // One of its own is said, until another session is shown.
        await type("fix the emitter");
        fireEvent.keyDown(box()!, { key: "Enter" });
        expect(await screen.findByText("Rename failed:")).toBeInTheDocument();
        act(() => goTo("/session/s1"));
        expect(screen.queryByText("Rename failed:")).toBeNull();
      } finally {
        onArrival = () => {};
        renamed.answer = Promise.resolve();
      }
    });

    it("drops the list of the one before that comes late", async () => {
      let answer = () => {};
      closing.of["s1"] = new Promise((done) => (answer = () => done(list("first.log", "d1"))));
      renderSessionView();
      await ask();
      act(() => goTo("/session/s2"));
      await settled();
      answer();
      await settled();
      expect(screen.queryByRole("dialog")).toBeNull();
      expect(screen.queryByText(/first\.log/)).toBeNull();
      await ask();
      expect(await screen.findByText("second.log (12 bytes)")).toBeInTheDocument();
      fireEvent.click(screen.getByRole("button", { name: "Close and delete these too" }));
      await waitFor(() => expect(closing.asked).toEqual([{ sessionId: "s2", archive: true, deleteShown: "d2" }]));
    });

    it("puts the question of the one before away", async () => {
      closing.of["s1"] = list("first.log", "d1");
      renderSessionView();
      await ask();
      expect(await screen.findByText("first.log (12 bytes)")).toBeInTheDocument();
      act(() => goTo("/session/s2"));
      await settled();
      expect(screen.queryByRole("dialog")).toBeNull();
      act(() => goTo("/session/s1"));
      await settled();
      expect(screen.queryByRole("dialog")).toBeNull();
      expect(closing.asked).toEqual([]);
    });

    it("drops the new list of the one before, and leaves the other's Close free", async () => {
      closing.of["s1"] = list("first.log", "d1");
      let answer = () => {};
      closing.changed = new Promise((done) => (answer = () => done(list("late.log", "d3"))));
      renderSessionView();
      await ask();
      fireEvent.click(await screen.findByRole("button", { name: "Close and delete these too" }));
      act(() => goTo("/session/s2"));
      await settled();
      expect(screen.getByRole("button", { name: "Close session" })).toBeEnabled();
      answer();
      await settled();
      expect(screen.queryByRole("dialog")).toBeNull();
      expect(closing.asked).toEqual([{ sessionId: "s1", archive: true, deleteShown: "d1" }]);
    });
  });

  it("keeps the old dialog where nothing is ignored", async () => {
    closing.seen = { has_repo: true, dirty_count: 2, worktree: { kept_whole: "2 uncommitted changes", files: [], build: [], digest: "" } };
    renderSessionView();
    fireEvent.click(await screen.findByRole("button", { name: "Close session" }));
    expect(await screen.findByText(/2 uncommitted changes in this session's working tree will be kept/)).toBeInTheDocument();
    expect(screen.queryByText(/kept whole/)).toBeNull();
    expect(screen.queryByRole("button", { name: "Close and delete these too" })).toBeNull();
  });
});

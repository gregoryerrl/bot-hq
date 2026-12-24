import { render, screen, fireEvent, waitFor } from "@testing-library/react";
import { describe, it, expect, vi, beforeEach } from "vitest";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { MemoryRouter } from "react-router-dom";
import { Settings } from "./Settings";
import { invoke } from "@tauri-apps/api/core";
import { sendNotification } from "@tauri-apps/plugin-notification";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn() }));
const mockInvoke = vi.mocked(invoke);
vi.mock("@tauri-apps/plugin-notification", () => ({
  isPermissionGranted: vi.fn(async () => true),
  requestPermission: vi.fn(async () => "granted"),
  sendNotification: vi.fn(),
}));
const mockSend = vi.mocked(sendNotification);

/**
 * `get_app_setting` is keyed, so the stub answers per key — otherwise the two
 * Session-defaults checkboxes would read each other's value and a test could
 * pass while the component asked for the wrong setting.
 */
function mockBackend(settings: Record<string, string | null> = {}) {
  mockInvoke.mockImplementation(async (cmd: string, args?: unknown) => {
    if (cmd === "list_roles") return [];
    if (cmd === "list_models") return [];
    if (cmd === "list_capabilities") return [];
    if (cmd === "get_general_policy") return {};
    if (cmd === "get_app_setting") {
      const key = (args as { key?: string } | undefined)?.key ?? "";
      return settings[key] ?? null;
    }
    if (cmd === "set_app_setting") return null;
    return undefined;
  });
}

function renderSettings(entry = "/", rail?: "classic" | "relay") {
  const qc = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  return render(
    <QueryClientProvider client={qc}>
      <MemoryRouter initialEntries={[entry]}>
        <Settings rail={rail} />
      </MemoryRouter>
    </QueryClientProvider>,
  );
}

const subtab = (name: RegExp) => screen.queryByRole("tab", { name });

/** Opens Policy, where the session-create defaults live since rc3 D8. */
async function openPolicy() {
  fireEvent.click(screen.getByRole("tab", { name: /^policy$/i }));
  return screen.findByRole("heading", { name: /session defaults/i });
}

describe("Settings", () => {
  beforeEach(() => mockInvoke.mockReset());

  // macOS drops bot-hq's notifications while its permission there is off,
  // and the plugin cannot see that, so a test reads as sent (2026-12). What
  // the panel says after a test names where to allow it.
  it("after a test notification, says where macOS may be blocking it", async () => {
    mockBackend();
    renderSettings();
    fireEvent.click(await screen.findByRole("tab", { name: /^notifications$/i }));
    fireEvent.click(await screen.findByRole("button", { name: /send test notification/i }));
    expect(
      await screen.findByText(/Test notification requested.*cannot see whether it was shown.*System Settings → Notifications → bot-hq/),
    ).toBeInTheDocument();
    expect(mockSend).toHaveBeenCalledTimes(1);
  });

  it("has no Agents subtab", async () => {
    mockBackend();
    renderSettings();

    // rc3 D8: the tab is gone, not merely empty. Waiting on Roles first so the
    // absence is asserted against a rendered tab row, not an empty one.
    expect(await screen.findByRole("heading", { name: /^roles$/i, level: 2 }))
      .toBeInTheDocument();
    expect(subtab(/^agents$/i)).not.toBeInTheDocument();
  });

  it("lands on Roles", async () => {
    mockBackend();
    renderSettings();

    // The inactive panels are hidden by a Tailwind class, and jsdom loads no
    // stylesheet — so "which panel is visible" is not observable here. The
    // active pill's own styling is, and it is what the user sees.
    await screen.findByRole("heading", { name: /^roles$/i, level: 2 });
    expect(subtab(/^roles$/i)).toHaveClass("text-primary");
    expect(subtab(/^models$/i)).not.toHaveClass("text-primary");
  });

  // Worktrees seeded OFF, against the opt-out default, so a box that ignores
  // the seed reads the wrong state and fails. The solo-by-default seed is
  // still supplied: rc3 D13 deleted the toggle, and the test below proves
  // Settings no longer reaches for the key even when it would answer.
  const SEEDS = { worktree_default: "0", rain_disabled_default: "1" };

  it("keeps the worktree session default reachable, under Policy", async () => {
    mockBackend(SEEDS);
    renderSettings();
    await openPolicy();

    const box = screen.getByRole("checkbox", {
      name: /isolated git worktrees/i,
    });
    // The heading renders before `get_app_setting` resolves, so the seeded
    // state has to be waited for — asserting straight away would only see the
    // pre-load default and pass whatever the box is wired to.
    await waitFor(() => expect(box).not.toBeChecked());

    fireEvent.click(box);
    await waitFor(() =>
      expect(mockInvoke).toHaveBeenCalledWith("set_app_setting", {
        key: "worktree_default",
        value: "1",
      }),
    );
  });

  it("no longer offers a solo-by-default toggle, or reads its key (D13)", async () => {
    // The user: "There's no 'disable rain by default' on rc3, thats moot. Just
    // don't add the role to your session creation." It was a toggle only while
    // the roster was fixed at two; now the New-session dialog picks the roster,
    // so starting solo is just not adding a second participant.
    mockBackend(SEEDS);
    renderSettings();
    await openPolicy();
    // The sibling toggle is the render probe — waiting on it means the block
    // finished, so a missing checkbox below is absence, not a slow load.
    await waitFor(() =>
      expect(
        screen.getByRole("checkbox", { name: /isolated git worktrees/i }),
      ).not.toBeChecked(),
    );

    expect(
      screen.queryByRole("checkbox", { name: /one participant/i }),
    ).toBeNull();
    // Stronger than the missing box: nothing in Settings reaches for the key
    // at all, so a re-added hidden reader fails here too.
    expect(mockInvoke).not.toHaveBeenCalledWith("get_app_setting", {
      key: "rain_disabled_default",
    });
  });

  it("shows worktrees on when the setting was never written", async () => {
    // Opt-OUT: only the literal "0" turns worktrees off, so an unset row has
    // to read as checked.
    mockBackend({});
    renderSettings();
    await openPolicy();

    expect(
      screen.getByRole("checkbox", { name: /isolated git worktrees/i }),
    ).toBeChecked();
  });

  it("offers the adherence-nudges opt-out, keyed on its own setting (round 8)", async () => {
    // `adherence_nudges` was read in four places (three since round 12) and settable nowhere but
    // SQLite. Opt-OUT like worktrees: unset reads as on, "0" as off, and the
    // write goes to ITS key, not the worktree one.
    mockBackend({ adherence_nudges: "0" });
    renderSettings();
    await openPolicy();
    const box = screen.getByRole("checkbox", { name: /adherence nudges/i });
    await waitFor(() => expect(box).not.toBeChecked());
    fireEvent.click(box);
    await waitFor(() =>
      expect(mockInvoke).toHaveBeenCalledWith("set_app_setting", {
        key: "adherence_nudges",
        value: "1",
      }),
    );
  });
  it("has an Interface tab with the classic / Relay choice, and Policy no longer carries it", async () => {
    mockBackend({ ui_shell: "classic" });
    renderSettings();
    fireEvent.click(screen.getByRole("tab", { name: /^interface$/i }));
    const relay = await screen.findByRole("radio", { name: /^Relay/ });
    expect(screen.getByRole("radio", { name: /^Classic/ })).toBeChecked();
    fireEvent.click(relay);
    await waitFor(() =>
      expect(mockInvoke).toHaveBeenCalledWith("set_app_setting", { key: "ui_shell", value: "relay" }),
    );
    await openPolicy();
    expect(screen.getAllByRole("radio", { name: /^Relay/ })).toHaveLength(1);
  });

  it("heads the Tool Gate page with its name in Relay only", async () => {
    mockBackend();
    const { unmount } = renderSettings("/?tab=toolgate");
    expect((await screen.findByRole("heading", { name: "Gated Bash Keywords" })).closest("section")).toHaveClass("mt-10");
    expect(screen.queryByRole("heading", { name: "Tool Gate" })).not.toBeInTheDocument();
    unmount();
    renderSettings("/?tab=toolgate", "relay");
    expect(await screen.findByRole("heading", { name: "Tool Gate" })).toBeInTheDocument();
    expect(screen.getByRole("heading", { name: "Gated Bash Keywords" }).closest("section")).not.toHaveClass("mt-10");
  });

  it("opens the Interface tab from ?tab=interface", async () => {
    mockBackend({ ui_shell: "relay" });
    renderSettings("/?tab=interface");
    expect(subtab(/^interface$/i)).toHaveAttribute("aria-selected", "true");
    await waitFor(() => expect(screen.getByRole("radio", { name: /^Relay/ })).toBeChecked());
  });
});

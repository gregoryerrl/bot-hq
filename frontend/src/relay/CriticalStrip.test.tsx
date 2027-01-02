import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { act, cleanup, fireEvent, render, renderHook, screen, within } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";
import { CriticalStrip } from "./CriticalStrip";
import { be, calls, fire, msg, renderRelay, tray, view } from "./relayHarness";
import { useStuckDrivers } from "./useRelayData";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn() }));
vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn() }));
vi.mock("@tauri-apps/plugin-notification", () => ({
  isPermissionGranted: vi.fn(async () => true),
  requestPermission: vi.fn(async () => "granted"),
  sendNotification: vi.fn(),
}));

describe("what is critical", () => {
  it("names what is critical first, each with the way to it", async () => {
    be.pending = [{ ...tray("s-1", "approval", "Stop the job?"), urgent_reason: "it overruns" }];
    be.stuck = [{ session_id: "s-drv", kind: "provider_limit", why: "provider limit until later" }];
    be.runtime = [{ session_id: "s-b", activity: "idle", slot0_busy: false, slot1_busy: false, busy_slots: [], pause_detail: null, slot0_health: "dead", slot1_health: null, attention: null }];
    const router = renderRelay("/relay");
    const strip = within(await screen.findByRole("region", { name: "Critical" }));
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
    fireEvent.click(strip.getByRole("link", { name: "Open the card" }));
    expect(await view().findByRole("region", { name: /approval from/i })).toBeInTheDocument();
    expect(router.state.location.pathname).toBe("/relay/projects/alpha/queue");
    await act(() => router.navigate(-1));
    fireEvent.click(await screen.findByRole("button", { name: /^3 critical/ }));
    fireEvent.click(screen.getByRole("link", { name: "Open its chat" }));
    expect(await view().findByRole("textbox", { name: "Message this Driver" })).toBeInTheDocument();
    expect(router.state.location.pathname).toBe("/relay/projects/alpha");
  });

  it("closes its list with Escape", async () => {
    be.stuck = [{ session_id: "s-drv", kind: "provider_limit", why: "provider limit until later" }];
    renderRelay("/relay");
    const strip = within(await screen.findByRole("region", { name: "Critical" }));
    const head = await strip.findByRole("button", { name: /^1 critical/ });
    fireEvent.click(head);
    expect(strip.getByRole("listitem")).toBeInTheDocument();
    fireEvent.keyDown(head, { key: "Escape" });
    expect(strip.queryByRole("listitem")).toBeNull();
  });

  it("never opens the critical list by itself: one that emptied is closed for the next row", () => {
    const row = { key: "d", title: "a Driver", what: "at its provider's limit", counted: true, step: null, of: ["d"] };
    const strip = (rows: (typeof row)[]) => <CriticalStrip critical={{ rows, unread: [], pending: false }} />;
    const { rerender } = render(strip([row]));
    fireEvent.click(screen.getByRole("button"));
    expect(screen.getByRole("listitem")).toBeInTheDocument();
    rerender(strip([]));
    rerender(strip([row]));
    expect(screen.queryByRole("listitem")).toBeNull();
  });

  it("keeps its critical line while nothing is, and says when a read behind it gave no answer", async () => {
    renderRelay("/relay");
    const strip = () => within(screen.getByRole("region", { name: "Critical" }));
    expect(await strip().findByRole("button", { name: "Nothing critical" })).toBeDisabled();
    cleanup();
    be.stuckFail = true;
    renderRelay("/relay");
    fireEvent.click(await strip().findByRole("button", { name: "Not everything could be read" }, { timeout: 4000 }));
    expect(strip().getByRole("alert")).toHaveTextContent(
      "Could not be read: which Driver can go on. Something critical may be missing here.",
    );
  });

  it("asks again soon, and a few times, while the backend could not tell of a Driver", async () => {
    vi.useFakeTimers();
    try {
      const unread = [{ session_id: "s-drv", kind: "unread", why: "unknown" }];
      be.stuck = unread;
      const client = new QueryClient();
      const { unmount } = renderHook(useStuckDrivers, {
        wrapper: ({ children }) => <QueryClientProvider client={client}>{children}</QueryClientProvider>,
      });
      const after = async (seconds: number) => {
        await act(() => vi.advanceTimersByTimeAsync(seconds * 1000));
        return calls("list_stuck_drivers").length;
      };
      expect(await after(0.5)).toBe(1);
      expect(await after(3)).toBe(2);
      // Five times, then as often as ever.
      expect(await after(12)).toBe(6);
      expect(await after(28)).toBe(6);
      expect(await after(2)).toBe(7);
      // An answer ends it, and the next one that is none begins it anew.
      be.stuck = [];
      expect(await after(30)).toBe(8);
      expect(await after(20)).toBe(8);
      be.stuck = unread;
      expect(await after(10)).toBe(9);
      expect(await after(3)).toBe(10);
      unmount();
    } finally {
      vi.useRealTimers();
    }
  });

  it("counts no failing session as undriven while it cannot be read who directs it, and says so", async () => {
    const failing = [{ agent: "hands", since: "2026-12-21T09:00:00Z", on: "other", line: "it broke", account: "claude ~/.claude", row: null }];
    be.runtime = [{ session_id: "s-b", activity: "idle", slot0_busy: false, slot1_busy: false, busy_slots: [], slot0_health: null, slot1_health: null, attention: null, failing }];
    be.drivers = [];
    renderRelay("/relay");
    const strip = () => within(screen.getByRole("region", { name: "Critical" }));
    expect(await strip().findByRole("button", { name: /^1 critical its turns fail since .* — beta chore$/ })).toBeInTheDocument();
    // A later read that fails leaves the old answer, which counts no more.
    be.driversFail = true;
    act(() => fire("agent:messages:batch", [msg(10, "driver", "text", "a line")]));
    const unsure = { name: /^1 to look at · not everything could be read/ };
    expect(await strip().findByRole("button", unsure, { timeout: 4000 })).toBeInTheDocument();
    cleanup();
    renderRelay("/relay");
    fireEvent.click(await strip().findByRole("button", unsure, { timeout: 4000 }));
    expect(strip().getByRole("alert")).toHaveTextContent("Could not be read: which Driver directs each session.");
  });
});

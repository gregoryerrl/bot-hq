import { render, screen, fireEvent, waitFor } from "@testing-library/react";
import { describe, it, expect, vi, beforeEach } from "vitest";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { invoke } from "@tauri-apps/api/core";
import { WorkHoldBanner, type MeetingHoldView } from "./WorkHoldBanner";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn() }));
vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn(() => Promise.resolve(() => {})) }));
const mockInvoke = vi.mocked(invoke);

function view(over: Partial<MeetingHoldView["hold"]> = {}, rest: Partial<MeetingHoldView> = {}): MeetingHoldView {
  return {
    hold: { active: true, since: "2026-11-01T00:00:00Z", state_error: null, ...over },
    busy: [],
    running_gate: false,
    ...rest,
  };
}

function renderBanner(initial: MeetingHoldView, busyLabels: string[] = []) {
  mockInvoke.mockImplementation((cmd: string) => {
    if (cmd === "meeting_hold_get") return Promise.resolve(initial);
    if (cmd === "meeting_hold_set") return Promise.resolve(view({ active: false, since: null }));
    return Promise.resolve(null);
  });
  const qc = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  return render(
    <QueryClientProvider client={qc}>
      <WorkHoldBanner sessionId="s1" busyLabels={busyLabels} />
    </QueryClientProvider>,
  );
}

describe("WorkHoldBanner", () => {
  beforeEach(() => mockInvoke.mockReset());

  it("renders nothing when the work is not held", async () => {
    renderBanner(view({ active: false, since: null }));
    await waitFor(() => expect(mockInvoke).toHaveBeenCalledWith("meeting_hold_get", { sessionId: "s1" }));
    expect(screen.queryByRole("status", { name: "Work hold" })).toBeNull();
  });

  it("says the hold is requested while a participant finishes its turn, then held", async () => {
    const { rerender } = renderBanner(view(), ["HANDS"]);
    expect(await screen.findByText("Hold requested")).toBeInTheDocument();
    expect(screen.getByText(/HANDS is finishing a turn/)).toBeInTheDocument();
    rerender(
      <QueryClientProvider client={new QueryClient({ defaultOptions: { queries: { retry: false } } })}>
        <WorkHoldBanner sessionId="s1" busyLabels={[]} />
      </QueryClientProvider>,
    );
    expect(await screen.findByText("Work held for your meeting")).toBeInTheDocument();
  });

  it("names a running approved command and an unreadable state", async () => {
    renderBanner(view({ state_error: "parsing state.json: EOF" }, { running_gate: true }));
    expect(await screen.findByText(/An approved command is still running/)).toBeInTheDocument();
    expect(screen.getByRole("alert")).toHaveTextContent(/could not be read — work is held/);
  });

  it("keeps a warning visible when the session did not take the resume in time", async () => {
    mockInvoke.mockImplementation((cmd: string) => {
      if (cmd === "meeting_hold_get") return Promise.resolve(view());
      if (cmd === "meeting_hold_set")
        return Promise.resolve({ ...view({ active: false, since: null }), warning: "send a message to continue" });
      return Promise.resolve(null);
    });
    const qc = new QueryClient({ defaultOptions: { queries: { retry: false } } });
    render(
      <QueryClientProvider client={qc}>
        <WorkHoldBanner sessionId="s1" busyLabels={[]} />
      </QueryClientProvider>,
    );
    fireEvent.click(await screen.findByRole("button", { name: "Resume work" }));
    expect(await screen.findByRole("alert")).toHaveTextContent("send a message to continue");
  });

  it("Resume work is the release: it asks the backend to turn the hold off", async () => {
    renderBanner(view());
    fireEvent.click(await screen.findByRole("button", { name: "Resume work" }));
    await waitFor(() =>
      expect(mockInvoke).toHaveBeenCalledWith("meeting_hold_set", { sessionId: "s1", on: false }),
    );
    await waitFor(() => expect(screen.queryByRole("status", { name: "Work hold" })).toBeNull());
  });
});

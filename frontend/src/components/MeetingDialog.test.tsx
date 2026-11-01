import { render, screen, fireEvent, waitFor, act } from "@testing-library/react";
import { describe, it, expect, vi, beforeEach } from "vitest";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { invoke } from "@tauri-apps/api/core";
import { MeetingDialog } from "./MeetingDialog";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn() }));
const listeners = new Map<string, (e: { payload: unknown }) => void>();
vi.mock("@tauri-apps/api/event", () => ({
  listen: vi.fn((name: string, handler: (e: { payload: unknown }) => void) => {
    listeners.set(name, handler);
    return Promise.resolve(() => listeners.delete(name));
  }),
}));
const mockInvoke = vi.mocked(invoke);

class FakePC {
  static last: FakePC | null = null;
  iceGatheringState = "complete";
  localDescription: { sdp: string } | null = null;
  remote: unknown = null;
  closed = false;
  ontrack: ((e: unknown) => void) | null = null;
  constructor() {
    FakePC.last = this;
  }
  addTrack() {}
  addTransceiver() {}
  createDataChannel() {
    return {};
  }
  async createOffer() {
    return { type: "offer", sdp: "v=0 offer" };
  }
  async setLocalDescription(d: { sdp: string }) {
    this.localDescription = d;
  }
  async setRemoteDescription(d: unknown) {
    this.remote = d;
  }
  addEventListener() {}
  removeEventListener() {}
  close() {
    this.closed = true;
  }
}

const track = { enabled: true, stopped: false, stop() { this.stopped = true; } };

beforeEach(() => {
  mockInvoke.mockReset();
  listeners.clear();
  FakePC.last = null;
  track.enabled = true;
  track.stopped = false;
  (globalThis as unknown as { RTCPeerConnection: unknown }).RTCPeerConnection = FakePC;
  Object.defineProperty(globalThis.navigator, "mediaDevices", {
    configurable: true,
    value: { getUserMedia: vi.fn(async () => ({ getAudioTracks: () => [track], getTracks: () => [track] })) },
  });
  // jsdom implements no media playback; the dialog only starts and stops it.
  window.HTMLMediaElement.prototype.play = vi.fn(() => Promise.resolve());
  window.HTMLMediaElement.prototype.pause = vi.fn();
});

function setup(connect: () => Promise<string> = () => Promise.resolve("v=0 answer")) {
  mockInvoke.mockImplementation((cmd: string) => {
    switch (cmd) {
      case "meeting_models":
        return Promise.resolve([{ id: "m1", display_name: "Astra (OpenAI)", model_name: "gpt-6-astra" }]);
      case "meeting_get":
        return Promise.resolve({
          hold: { hold: { active: false, since: null, state_error: null }, busy: [], running_gate: false },
          run_id: null, phase: null, model_id: null,
          transcript: [{ meeting_no: 1, run_id: 1, role: "assistant", source: "speech", text: "earlier answer", at: "2026-11-01T00:00:00Z" }],
        });
      case "meeting_start":
        return Promise.resolve({ run_id: 2, meeting_no: 2 });
      case "meeting_connect":
        return connect();
      default:
        return Promise.resolve(null);
    }
  });
  const qc = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  return render(
    <QueryClientProvider client={qc}>
      <MeetingDialog sessionId="s1" open onClose={() => {}} />
    </QueryClientProvider>,
  );
}

/** Click Start once the model list has loaded (the button waits for a model). */
async function clickStart() {
  const button = await screen.findByRole("button", { name: "Start meeting" });
  await waitFor(() => expect(button).toBeEnabled());
  fireEvent.click(button);
}

describe("MeetingDialog", () => {
  it("shows the saved transcript and starts with a hold by default", async () => {
    setup();
    expect(await screen.findByText("earlier answer")).toBeInTheDocument();
    await clickStart();
    await waitFor(() =>
      expect(mockInvoke).toHaveBeenCalledWith("meeting_start", { sessionId: "s1", modelId: "m1", holdWork: true }),
    );
    await waitFor(() =>
      expect(mockInvoke).toHaveBeenCalledWith("meeting_connect", { sessionId: "s1", runId: 2, offerSdp: "v=0 offer" }),
    );
    await waitFor(() => expect(FakePC.last?.remote).toEqual({ type: "answer", sdp: "v=0 answer" }));
    expect(await screen.findByText("Live")).toBeInTheDocument();
  });

  it("shows events of its own run only: rows, checks and the live partial line", async () => {
    setup();
    await clickStart();
    await screen.findByText("Live");
    const emit = (payload: unknown) => act(() => listeners.get("meeting:event")?.({ payload }));
    emit({ session_id: "s1", run_id: 2, kind: "final", role: "assistant", text: "DNS turns names into addresses." });
    emit({ session_id: "s1", run_id: 2, kind: "check", role: "check", text: "Checking: session_doc_read" });
    emit({ session_id: "s1", run_id: 1, kind: "final", role: "assistant", text: "a stale run's line" });
    emit({ session_id: "s2", run_id: 2, kind: "final", role: "assistant", text: "another session's line" });
    expect(await screen.findByText("DNS turns names into addresses.")).toBeInTheDocument();
    expect(screen.getByText("Checking: session_doc_read")).toBeInTheDocument();
    expect(screen.queryByText("a stale run's line")).toBeNull();
    expect(screen.queryByText("another session's line")).toBeNull();
  });

  it("an End while connecting abandons the attempt: no answer is applied and the microphone stops", async () => {
    let resolve: (s: string) => void = () => {};
    setup(() => new Promise((r) => (resolve = r)));
    await clickStart();
    fireEvent.click(await screen.findByRole("button", { name: "End meeting" }));
    await waitFor(() => expect(mockInvoke).toHaveBeenCalledWith("meeting_end", { sessionId: "s1", runId: 2 }));
    resolve("v=0 late answer");
    await waitFor(() => expect(track.stopped).toBe(true));
    expect(FakePC.last?.remote).toBeNull();
  });

  it("an End while Start is pending ends that run and never opens the microphone", async () => {
    let resolveStart: (v: unknown) => void = () => {};
    setup();
    const base = mockInvoke.getMockImplementation()!;
    mockInvoke.mockImplementation((cmd: string, args?: unknown) =>
      cmd === "meeting_start" ? new Promise((r) => (resolveStart = r)) : base(cmd, args as never),
    );
    await clickStart();
    fireEvent.click(await screen.findByRole("button", { name: "End meeting" }));
    resolveStart({ run_id: 7, meeting_no: 7 });
    await waitFor(() => expect(mockInvoke).toHaveBeenCalledWith("meeting_end", { sessionId: "s1", runId: 7 }));
    expect(navigator.mediaDevices.getUserMedia).not.toHaveBeenCalled();
    expect(mockInvoke).not.toHaveBeenCalledWith("meeting_connect", expect.anything());
  });

  it("closing the dialog while Start is pending cancels it: no microphone afterwards", async () => {
    let resolveStart: (v: unknown) => void = () => {};
    const { rerender } = setup();
    const base = mockInvoke.getMockImplementation()!;
    mockInvoke.mockImplementation((cmd: string, args?: unknown) =>
      cmd === "meeting_start" ? new Promise((r) => (resolveStart = r)) : base(cmd, args as never),
    );
    await clickStart();
    rerender(
      <QueryClientProvider client={new QueryClient()}>
        <MeetingDialog sessionId="s1" open={false} onClose={() => {}} />
      </QueryClientProvider>,
    );
    resolveStart({ run_id: 9, meeting_no: 9 });
    await waitFor(() => expect(mockInvoke).toHaveBeenCalledWith("meeting_end", { sessionId: "s1", runId: 9 }));
    expect(navigator.mediaDevices.getUserMedia).not.toHaveBeenCalled();
  });

  it("a cancelled Start whose reply comes first does not end the run a newer Start adopts", async () => {
    const replies: ((v: unknown) => void)[] = [];
    setup();
    const base = mockInvoke.getMockImplementation()!;
    mockInvoke.mockImplementation((cmd: string, args?: unknown) =>
      cmd === "meeting_start" ? new Promise((r) => replies.push(r)) : base(cmd, args as never),
    );
    await clickStart();
    fireEvent.click(await screen.findByRole("button", { name: "End meeting" }));
    await clickStart();
    replies[0]({ run_id: 7, meeting_no: 7 });
    replies[1]({ run_id: 7, meeting_no: 7 });
    await waitFor(() => expect(mockInvoke).toHaveBeenCalledWith("meeting_connect", expect.objectContaining({ runId: 7 })));
    expect(mockInvoke).not.toHaveBeenCalledWith("meeting_end", { sessionId: "s1", runId: 7 });
  });

  it("switching sessions ends the old session's meeting", async () => {
    const { rerender } = setup();
    await clickStart();
    await screen.findByText("Live");
    rerender(
      <QueryClientProvider client={new QueryClient()}>
        <MeetingDialog sessionId="s2" open onClose={() => {}} />
      </QueryClientProvider>,
    );
    await waitFor(() => expect(mockInvoke).toHaveBeenCalledWith("meeting_end", { sessionId: "s1", runId: 2 }));
    expect(track.stopped).toBe(true);
  });

  it("a session switch during a pending microphone request cannot take over the new call", async () => {
    let grant: (v: unknown) => void = () => {};
    const { rerender } = setup();
    (navigator.mediaDevices.getUserMedia as ReturnType<typeof vi.fn>).mockImplementationOnce(
      () => new Promise((r) => (grant = r)),
    );
    await clickStart();
    await waitFor(() => expect(navigator.mediaDevices.getUserMedia).toHaveBeenCalled());
    rerender(
      <QueryClientProvider client={new QueryClient()}>
        <MeetingDialog sessionId="s2" open onClose={() => {}} />
      </QueryClientProvider>,
    );
    const late = { enabled: true, stopped: false, stop() { this.stopped = true; } };
    grant({ getAudioTracks: () => [late], getTracks: () => [late] });
    await waitFor(() => expect(late.stopped).toBe(true));
    expect(mockInvoke).not.toHaveBeenCalledWith("meeting_connect", expect.objectContaining({ sessionId: "s1" }));
  });

  it("a setup failure after the microphone opened releases it", async () => {
    setup();
    FakePC.prototype.createOffer = async () => {
      throw new Error("no offer");
    };
    try {
      await clickStart();
      expect(await screen.findByRole("alert")).toHaveTextContent("no offer");
      expect(track.stopped).toBe(true);
    } finally {
      FakePC.prototype.createOffer = async () => ({ type: "offer", sdp: "v=0 offer" });
    }
  });

  it("typing asks the meeting through meeting_send_text", async () => {
    setup();
    await clickStart();
    await screen.findByText("Live");
    fireEvent.change(screen.getByLabelText("Ask the meeting"), { target: { value: "What did Tom ask?" } });
    fireEvent.click(screen.getByRole("button", { name: "Ask" }));
    await waitFor(() =>
      expect(mockInvoke).toHaveBeenCalledWith("meeting_send_text", { sessionId: "s1", runId: 2, text: "What did Tom ask?" }),
    );
  });
});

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
  static all: FakePC[] = [];
  iceGatheringState = "complete";
  localDescription: { sdp: string } | null = null;
  remote: unknown = null;
  closed = false;
  dc: { onmessage: ((e: { data: unknown }) => void) | null } | null = null;
  ontrack: ((e: unknown) => void) | null = null;
  constructor() {
    FakePC.last = this;
    FakePC.all.push(this);
  }
  addTrack() {}
  addTransceiver() {}
  createDataChannel() {
    this.dc = { onmessage: null };
    return this.dc;
  }
  async getStats() {
    return new Map<string, Record<string, unknown>>([
      ["out", { type: "outbound-rtp", kind: "audio", packetsSent: 50, bytesSent: 4096 }],
      ["src", { type: "media-source", kind: "audio", totalAudioEnergy: 0.002, totalSamplesDuration: 2 }],
    ]);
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

function makeTrack() {
  return { enabled: true, stopped: false, stop() { this.stopped = true; } };
}
const stream = (t: ReturnType<typeof makeTrack>) => ({ getAudioTracks: () => [t], getTracks: () => [t] });
let track = makeTrack();

beforeEach(() => {
  mockInvoke.mockReset();
  listeners.clear();
  FakePC.last = null;
  FakePC.all = [];
  track = makeTrack();
  (globalThis as unknown as { RTCPeerConnection: unknown }).RTCPeerConnection = FakePC;
  Object.defineProperty(globalThis.navigator, "mediaDevices", {
    configurable: true,
    value: { getUserMedia: vi.fn(async () => stream(track)) },
  });
  // jsdom implements no media playback; the dialog only starts and stops it.
  window.HTMLMediaElement.prototype.play = vi.fn(() => Promise.resolve());
  window.HTMLMediaElement.prototype.pause = vi.fn();
});

type Args = Record<string, unknown>;
const callsOf = (cmd: string) => mockInvoke.mock.calls.filter(([c]) => c === cmd).map(([, a]) => a as Args);
const getUserMedia = () => navigator.mediaDevices.getUserMedia as ReturnType<typeof vi.fn>;

/** A Start the test answers by hand. */
interface PendingStart {
  args: Args;
  resolve: (v: unknown) => void;
  reject: (e: unknown) => void;
}

function backend(opts: { connect?: () => Promise<unknown>; start?: (args: Args) => Promise<unknown> } = {}) {
  mockInvoke.mockImplementation((cmd: string, args?: unknown) => {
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
        return opts.start ? opts.start(args as Args) : Promise.resolve({ run_id: 2, meeting_no: 2 });
      case "meeting_connect":
        return opts.connect ? opts.connect() : Promise.resolve({ sdp: "v=0 answer", conn: 1 });
      default:
        return Promise.resolve(null);
    }
  });
}

/** Starts that wait until the test answers them, in call order. */
function manualStarts() {
  const pending: PendingStart[] = [];
  const start = (args: Args) => new Promise((resolve, reject) => pending.push({ args, resolve, reject }));
  return { pending, start };
}

function dialog(sessionId: string, open = true) {
  return (
    <QueryClientProvider client={new QueryClient({ defaultOptions: { queries: { retry: false } } })}>
      <MeetingDialog sessionId={sessionId} open={open} onClose={() => {}} />
    </QueryClientProvider>
  );
}

function setup(connect?: () => Promise<unknown>) {
  backend({ connect });
  return render(dialog("s1"));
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
      expect(mockInvoke).toHaveBeenCalledWith("meeting_start", { sessionId: "s1", modelId: "m1", holdWork: true, attempt: expect.any(String) }),
    );
    const attempt = callsOf("meeting_start")[0].attempt;
    await waitFor(() =>
      expect(mockInvoke).toHaveBeenCalledWith("meeting_connect", { sessionId: "s1", runId: 2, attempt, offerSdp: "v=0 offer" }),
    );
    await waitFor(() => expect(FakePC.last?.remote).toEqual({ type: "answer", sdp: "v=0 answer" }));
    expect(await screen.findByText("Live")).toBeInTheDocument();
  });

  it("shows events of its own run only: rows, checks and the live partial line", async () => {
    setup();
    await clickStart();
    await screen.findByText("Live");
    const emit = (payload: unknown) => act(() => listeners.get("meeting:event")?.({ payload }));
    emit({ session_id: "s1", run_id: 2, conn: 1, kind: "final", role: "assistant", text: "DNS turns names into addresses." });
    emit({ session_id: "s1", run_id: 2, conn: null, kind: "check", role: "check", text: "Checking: session_doc_read" });
    emit({ session_id: "s1", run_id: 1, conn: 1, kind: "final", role: "assistant", text: "a stale run's line" });
    emit({ session_id: "s2", run_id: 2, conn: 1, kind: "final", role: "assistant", text: "another session's line" });
    emit({ session_id: "s1", run_id: 2, conn: 7, kind: "final", role: "assistant", text: "another connection's line" });
    expect(await screen.findByText("DNS turns names into addresses.")).toBeInTheDocument();
    expect(screen.getByText("Checking: session_doc_read")).toBeInTheDocument();
    expect(screen.queryByText("a stale run's line")).toBeNull();
    expect(screen.queryByText("another session's line")).toBeNull();
    expect(screen.queryByText("another connection's line")).toBeNull();
  });

  it("an End while connecting abandons the attempt: no answer is applied and the microphone stops", async () => {
    let resolve: (v: unknown) => void = () => {};
    setup(() => new Promise((r) => (resolve = r)));
    await clickStart();
    fireEvent.click(await screen.findByRole("button", { name: "End meeting" }));
    const attempt = callsOf("meeting_start")[0].attempt;
    await waitFor(() => expect(mockInvoke).toHaveBeenCalledWith("meeting_end", { sessionId: "s1", runId: 2, attempt }));
    resolve({ sdp: "v=0 late answer", conn: 1 });
    await waitFor(() => expect(track.stopped).toBe(true));
    expect(FakePC.last?.remote).toBeNull();
  });

  it("an End while Start is pending withdraws the request, ends its run and never opens the microphone", async () => {
    const starts = manualStarts();
    backend({ start: starts.start });
    render(dialog("s1"));
    await clickStart();
    fireEvent.click(await screen.findByRole("button", { name: "End meeting" }));
    const attempt = starts.pending[0].args.attempt;
    // At once, before the reply: the backend stops a start still in progress.
    expect(mockInvoke).toHaveBeenCalledWith("meeting_end", { sessionId: "s1", runId: null, attempt });
    starts.pending[0].resolve({ run_id: 7, meeting_no: 7 });
    await waitFor(() => expect(mockInvoke).toHaveBeenCalledWith("meeting_end", { sessionId: "s1", runId: 7, attempt }));
    expect(getUserMedia()).not.toHaveBeenCalled();
    expect(mockInvoke).not.toHaveBeenCalledWith("meeting_connect", expect.anything());
  });

  it("closing the dialog while Start is pending cancels it: no microphone afterwards", async () => {
    const starts = manualStarts();
    backend({ start: starts.start });
    const { rerender } = render(dialog("s1"));
    await clickStart();
    rerender(dialog("s1", false));
    const attempt = starts.pending[0].args.attempt;
    starts.pending[0].resolve({ run_id: 9, meeting_no: 9 });
    await waitFor(() => expect(mockInvoke).toHaveBeenCalledWith("meeting_end", { sessionId: "s1", runId: 9, attempt }));
    expect(getUserMedia()).not.toHaveBeenCalled();
  });

  it("a cancelled Start's late reply ends only its own request, even when the numbers match", async () => {
    const starts = manualStarts();
    backend({ start: starts.start });
    render(dialog("s1"));
    await clickStart();
    fireEvent.click(await screen.findByRole("button", { name: "End meeting" }));
    await clickStart();
    const [first, second] = starts.pending;
    expect(first.args.attempt).not.toEqual(second.args.attempt);
    first.resolve({ run_id: 7, meeting_no: 7 });
    second.resolve({ run_id: 7, meeting_no: 7 });
    await screen.findByText("Live");
    expect(mockInvoke).toHaveBeenCalledWith("meeting_connect", expect.objectContaining({ runId: 7, attempt: second.args.attempt }));
    expect(mockInvoke).toHaveBeenCalledWith("meeting_end", { sessionId: "s1", runId: 7, attempt: first.args.attempt });
    expect(callsOf("meeting_end").every((a) => a.attempt === first.args.attempt)).toBe(true);
  });

  // EYES-2 2b389712: ownership must survive the dialog unmounting and a new
  // one mounting for the SAME session while the first Start is pending.
  it("a remounted dialog's meeting cannot be stopped by the first dialog's late reply", async () => {
    const starts = manualStarts();
    backend({ start: starts.start });
    const first = render(dialog("s1"));
    await clickStart();
    first.unmount();
    const a1 = starts.pending[0].args.attempt;
    expect(mockInvoke).toHaveBeenCalledWith("meeting_end", { sessionId: "s1", runId: null, attempt: a1 });

    render(dialog("s1"));
    await clickStart();
    const a2 = starts.pending[1].args.attempt;
    expect(a2).not.toEqual(a1);
    // Even if the backend handed out the same number, the requests differ.
    starts.pending[1].resolve({ run_id: 7, meeting_no: 7 });
    await screen.findByText("Live");
    starts.pending[0].resolve({ run_id: 7, meeting_no: 7 });
    await waitFor(() => expect(mockInvoke).toHaveBeenCalledWith("meeting_end", { sessionId: "s1", runId: 7, attempt: a1 }));
    expect(callsOf("meeting_end").some((a) => a.attempt === a2)).toBe(false);
    expect(screen.getByText("Live")).toBeInTheDocument();
    expect(track.stopped).toBe(false);
    expect(getUserMedia()).toHaveBeenCalledTimes(1);
  });

  it("a cancelled Start followed by a newer Start that fails still ends the cancelled run", async () => {
    const starts = manualStarts();
    backend({ start: starts.start });
    render(dialog("s1"));
    await clickStart();
    fireEvent.click(await screen.findByRole("button", { name: "End meeting" }));
    await clickStart();
    const [first, second] = starts.pending;
    second.reject("the meeting needs a Codex model row");
    expect(await screen.findByRole("alert")).toHaveTextContent("Codex model row");
    first.resolve({ run_id: 4, meeting_no: 4 });
    await waitFor(() =>
      expect(mockInvoke).toHaveBeenCalledWith("meeting_end", { sessionId: "s1", runId: 4, attempt: first.args.attempt }),
    );
    expect(getUserMedia()).not.toHaveBeenCalled();
  });

  it("after an unmount, a cancelled run is ended when the remounted dialog's Start fails", async () => {
    const starts = manualStarts();
    backend({ start: starts.start });
    const first = render(dialog("s1"));
    await clickStart();
    first.unmount();
    render(dialog("s1"));
    await clickStart();
    const [old, replacement] = starts.pending;
    replacement.reject("no Codex home");
    expect(await screen.findByRole("alert")).toHaveTextContent("no Codex home");
    old.resolve({ run_id: 5, meeting_no: 5 });
    await waitFor(() =>
      expect(mockInvoke).toHaveBeenCalledWith("meeting_end", { sessionId: "s1", runId: 5, attempt: old.args.attempt }),
    );
  });

  it("switching sessions ends the old session's meeting", async () => {
    const { rerender } = setup();
    await clickStart();
    await screen.findByText("Live");
    rerender(dialog("s2"));
    const attempt = callsOf("meeting_start")[0].attempt;
    await waitFor(() => expect(mockInvoke).toHaveBeenCalledWith("meeting_end", { sessionId: "s1", runId: 2, attempt }));
    expect(track.stopped).toBe(true);
  });

  // EYES-2 7d75c6f5 / 2b389712: two sessions whose runs share a number, each
  // with its own microphone stream and connection.
  it("a late microphone grant for the old session cannot touch the new session's live call", async () => {
    backend({ start: () => Promise.resolve({ run_id: 1, meeting_no: 1 }) });
    let grantOld: (v: unknown) => void = () => {};
    const oldTrack = makeTrack();
    const newTrack = makeTrack();
    getUserMedia()
      .mockImplementationOnce(() => new Promise((r) => (grantOld = r)))
      .mockImplementationOnce(async () => stream(newTrack));
    const { rerender } = render(dialog("s1"));
    await clickStart();
    await waitFor(() => expect(getUserMedia()).toHaveBeenCalledTimes(1));
    const oldAttempt = callsOf("meeting_start")[0].attempt;

    rerender(dialog("s2"));
    await waitFor(() => expect(mockInvoke).toHaveBeenCalledWith("meeting_end", { sessionId: "s1", runId: 1, attempt: oldAttempt }));
    await clickStart();
    await screen.findByText("Live");
    const newAttempt = callsOf("meeting_start")[1].attempt;
    expect(mockInvoke).toHaveBeenCalledWith("meeting_connect", { sessionId: "s2", runId: 1, attempt: newAttempt, offerSdp: "v=0 offer" });
    const newPc = FakePC.all[0];

    grantOld(stream(oldTrack));
    await waitFor(() => expect(oldTrack.stopped).toBe(true));
    const oldPc = FakePC.all[1];
    expect(oldPc.closed).toBe(true);
    expect(newTrack.stopped).toBe(false);
    expect(newPc.closed).toBe(false);
    expect(screen.getByText("Live")).toBeInTheDocument();
    expect(mockInvoke).not.toHaveBeenCalledWith("meeting_connect", expect.objectContaining({ sessionId: "s1" }));
    expect(callsOf("meeting_end").some((a) => a.attempt === newAttempt)).toBe(false);

    fireEvent.click(screen.getByRole("button", { name: "End meeting" }));
    expect(newTrack.stopped).toBe(true);
    expect(newPc.closed).toBe(true);
    expect(mockInvoke).toHaveBeenCalledWith("meeting_end", { sessionId: "s2", runId: 1, attempt: newAttempt });
  });

  it("shows the microphone diagnostics and samples them as typed metadata for its own connection", async () => {
    setup();
    await clickStart();
    await screen.findByText("Live");
    const attempt = callsOf("meeting_start")[0].attempt;
    const line = await screen.findByLabelText("Microphone diagnostics");
    // jsdom runs no AudioContext: the meter is reported unavailable, not as silence.
    expect(line).toHaveTextContent("meter unavailable");
    await waitFor(() => expect(line).toHaveTextContent("sent 4 kB"));
    const dc = FakePC.last!.dc!;
    act(() => {
      dc.onmessage?.({ data: JSON.stringify({ type: "session.started", session: { id: "rtc_1" } }) });
      dc.onmessage?.({ data: JSON.stringify({ type: "turn.created", turn: { role: "user", transcript: "a private sentence" } }) });
      dc.onmessage?.({ data: JSON.stringify({ type: "turn.created", turn: { role: "assistant" } }) });
      dc.onmessage?.({ data: JSON.stringify({ type: "session.usage.updated", usage: { audio_duration_ms: 2800 } }) });
      dc.onmessage?.({ data: "not json" });
    });
    await waitFor(() => expect(line).toHaveTextContent("Service input turns: 1"), { timeout: 3000 });
    await waitFor(
      () =>
        expect(callsOf("meeting_diag").some((c) => (c.sample as { service: { user_turns: number } }).service.user_turns === 1)).toBe(true),
      { timeout: 3500 },
    );
    const sent = callsOf("meeting_diag");
    for (const c of sent) {
      expect(c).toMatchObject({ sessionId: "s1", runId: 2, attempt, conn: 1 });
      expect(JSON.stringify(c)).not.toContain("a private sentence");
      expect(Object.keys(c.sample as object).sort()).toEqual(
        ["audio_energy_milli", "bytes_sent", "level_pct", "mic", "packets_sent", "samples_ms", "service", "source_muted", "usage_audio_ms"],
      );
    }
    const withTurn = sent.find((c) => (c.sample as { service: { user_turns: number } }).service.user_turns === 1)!;
    expect(withTurn.sample).toMatchObject({
      mic: "meter_unavailable",
      bytes_sent: 4096,
      packets_sent: 50,
      audio_energy_milli: 2,
      samples_ms: 2000,
      usage_audio_ms: 2800,
      service: { session_started: 1, user_turns: 1, assistant_turns: 1, other: 1 },
    });
    // Its timers stop with the meeting: no sample after End.
    fireEvent.click(screen.getByRole("button", { name: "End meeting" }));
    const count = callsOf("meeting_diag").length;
    await new Promise((r) => setTimeout(r, 2300));
    expect(callsOf("meeting_diag").length).toBe(count);
  }, 10000);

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
    const attempt = callsOf("meeting_start")[0].attempt;
    await waitFor(() =>
      expect(mockInvoke).toHaveBeenCalledWith("meeting_send_text", { sessionId: "s1", runId: 2, attempt, text: "What did Tom ask?" }),
    );
  });
});

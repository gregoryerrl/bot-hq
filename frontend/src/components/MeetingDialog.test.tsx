import { useLayoutEffect } from "react";
import { render, screen, fireEvent, waitFor, act, within } from "@testing-library/react";
import { describe, it, expect, vi, beforeEach } from "vitest";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { invoke } from "@tauri-apps/api/core";
import { answerHiding, resetHideGuards, runHideGuards } from "../lib/hideGuards";
import { CAPTION_HOLD_MS, captionParts, MeetingDialog, resetMeetingFormStashes } from "./MeetingDialog";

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
  resetMeetingFormStashes();
  resetHideGuards();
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

interface BackendOpts {
  connect?: () => Promise<unknown>;
  orient?: () => Promise<unknown>;
  start?: (args: Args) => Promise<unknown>;
  /** The run meeting_get reports (a paused meeting to resume). */
  view?: { run_id: number; phase: string; epoch: number; model_id?: string };
  notesDraft?: unknown;
  transcript?: unknown[];
  /** Extra fields of the Resume answer (build 1: `deep`, `lookup`). */
  resumeAnswer?: Args;
}

function backend(opts: BackendOpts = {}) {
  mockInvoke.mockImplementation((cmd: string, args?: unknown) => {
    switch (cmd) {
      case "meeting_models":
        return Promise.resolve([
          { id: "m1", display_name: "Astra (OpenAI)", model_name: "gpt-6-astra" },
          { id: "m2", display_name: "Sol 6 (OpenAI)", model_name: "gpt-6-sol" },
        ]);
      case "meeting_get":
        return Promise.resolve({
          hold: { hold: { active: false, since: null, state_error: null }, busy: [], running_gate: false },
          run_id: opts.view?.run_id ?? null, phase: opts.view?.phase ?? null, epoch: opts.view?.epoch ?? null,
          model_id: opts.view?.model_id ?? null,
          notes_draft: opts.notesDraft ?? null,
          transcript: opts.transcript ?? [
            { meeting_no: 1, run_id: 1, role: "assistant", source: "speech", text: "earlier answer", at: "2026-11-01T00:00:00Z" },
          ],
        });
      case "meeting_start":
        return opts.start ? opts.start(args as Args) : Promise.resolve({ run_id: 2, meeting_no: 2 });
      case "meeting_resume":
        return Promise.resolve({ run_id: opts.view?.run_id ?? 2, meeting_no: opts.view?.run_id ?? 2, ...opts.resumeAnswer });
      case "meeting_connect":
        return opts.connect ? opts.connect() : Promise.resolve({ sdp: "v=0 answer", conn: 1, restored: 0, shortened: 0 });
      case "meeting_orient":
        return opts.orient ? opts.orient() : Promise.resolve({ status: "complete", checks: 4, briefing_chars: 900, gaps: [] });
      case "meeting_notes_save":
        return Promise.resolve({ slug: "meeting-2-notes", saved_at: "2026-11-03T06:40:00Z", already: false });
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
    expect(await screen.findByText("Live · Listening")).toBeInTheDocument();
  });

  it("shows events of its own run only: rows and checks", async () => {
    setup();
    await clickStart();
    await screen.findByText("Live · Listening");
    const emit = (payload: unknown) => act(() => listeners.get("meeting:event")?.({ payload }));
    emit({ session_id: "s1", run_id: 2, conn: 1, kind: "final", role: "assistant", text: "DNS turns names into addresses." });
    emit({ session_id: "s1", run_id: 2, conn: null, kind: "check", role: "check", text: "Checking: session_doc_read" });
    emit({ session_id: "s1", run_id: 1, conn: 1, kind: "final", role: "assistant", text: "a stale run's line" });
    emit({ session_id: "s2", run_id: 2, conn: 1, kind: "final", role: "assistant", text: "another session's line" });
    emit({ session_id: "s1", run_id: 2, conn: 7, kind: "final", role: "assistant", text: "another connection's line" });
    // In the transcript (the caption shows the finished line too).
    expect(await within(screen.getByRole("log", { name: "Meeting transcript" })).findByText("DNS turns names into addresses.")).toBeInTheDocument();
    // A check folds into a closed research line; opened, it lists the check.
    const fold = screen.getByRole("button", { name: "Research · 1 check · no recorded answer" });
    expect(fold).toHaveAttribute("aria-expanded", "false");
    fireEvent.click(fold);
    expect(screen.getByText("session_doc_read")).toBeInTheDocument();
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
    resolve({ sdp: "v=0 late answer", conn: 1, restored: 0, shortened: 0 });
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
    await screen.findByText("Live · Listening");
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
    await screen.findByText("Live · Listening");
    starts.pending[0].resolve({ run_id: 7, meeting_no: 7 });
    await waitFor(() => expect(mockInvoke).toHaveBeenCalledWith("meeting_end", { sessionId: "s1", runId: 7, attempt: a1 }));
    expect(callsOf("meeting_end").some((a) => a.attempt === a2)).toBe(false);
    expect(screen.getByText("Live · Listening")).toBeInTheDocument();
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

  it("switching sessions pauses the old session's meeting", async () => {
    const { rerender } = setup();
    await clickStart();
    await screen.findByText("Live · Listening");
    rerender(dialog("s2"));
    const attempt = callsOf("meeting_start")[0].attempt;
    await waitFor(() => expect(mockInvoke).toHaveBeenCalledWith("meeting_pause", { sessionId: "s1", runId: 2, attempt }));
    expect(callsOf("meeting_end")).toHaveLength(0);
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
    await waitFor(() => expect(mockInvoke).toHaveBeenCalledWith("meeting_pause", { sessionId: "s1", runId: 1, attempt: oldAttempt }));
    await clickStart();
    await screen.findByText("Live · Listening");
    const newAttempt = callsOf("meeting_start")[1].attempt;
    expect(mockInvoke).toHaveBeenCalledWith("meeting_connect", { sessionId: "s2", runId: 1, attempt: newAttempt, offerSdp: "v=0 offer" });
    const newPc = FakePC.all[0];

    grantOld(stream(oldTrack));
    await waitFor(() => expect(oldTrack.stopped).toBe(true));
    const oldPc = FakePC.all[1];
    expect(oldPc.closed).toBe(true);
    expect(newTrack.stopped).toBe(false);
    expect(newPc.closed).toBe(false);
    expect(screen.getByText("Live · Listening")).toBeInTheDocument();
    expect(mockInvoke).not.toHaveBeenCalledWith("meeting_connect", expect.objectContaining({ sessionId: "s1" }));
    expect(callsOf("meeting_end").some((a) => a.attempt === newAttempt)).toBe(false);
    // The old session's meeting stays paused: nothing ends it.
    expect(callsOf("meeting_end").some((a) => a.attempt === oldAttempt)).toBe(false);

    fireEvent.click(screen.getByRole("button", { name: "End meeting" }));
    expect(newTrack.stopped).toBe(true);
    expect(newPc.closed).toBe(true);
    expect(mockInvoke).toHaveBeenCalledWith("meeting_end", { sessionId: "s2", runId: 1, attempt: newAttempt });
  });

  it("shows the microphone diagnostics and samples them as typed metadata for its own connection", async () => {
    setup();
    await clickStart();
    await screen.findByText("Live · Listening");
    const attempt = callsOf("meeting_start")[0].attempt;
    // The figures sit behind Details (slice 1b I).
    expect(screen.queryByLabelText("Microphone diagnostics")).toBeNull();
    fireEvent.click(screen.getByRole("button", { name: "Details" }));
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
        ["audio_energy_micro", "bytes_sent", "level_pct", "marks", "mic", "packets_sent", "samples_ms", "service", "source_muted", "usage_audio_ms"],
      );
    }
    const withTurn = sent.find((c) => (c.sample as { service: { user_turns: number } }).service.user_turns === 1)!;
    const kinds = (withTurn.sample as { marks: { kind: string; at_ms: number }[] }).marks.map((m) => m.kind);
    expect(kinds).toEqual(["user_turn_started", "assistant_turn_started"]);
    expect(withTurn.sample).toMatchObject({
      mic: "meter_unavailable",
      bytes_sent: 4096,
      packets_sent: 50,
      audio_energy_micro: 2000,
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

  // Slice 1b B: closing pauses, Resume continues, End ends; the voice's
  // restored history is shown, meetings are divided.
  it("closing the dialog pauses a live meeting instead of ending it", async () => {
    const { rerender } = setup();
    await clickStart();
    await screen.findByText("Live · Listening");
    const attempt = callsOf("meeting_start")[0].attempt;
    rerender(dialog("s1", false));
    await waitFor(() => expect(mockInvoke).toHaveBeenCalledWith("meeting_pause", { sessionId: "s1", runId: 2, attempt }));
    expect(callsOf("meeting_end")).toHaveLength(0);
    expect(track.stopped).toBe(true);
  });

  // The window is to be hidden to the menu bar (the app's opt-in preference):
  // the app asks first, and hides the window only when the page's hide guards
  // have run (`lib/hideGuards.ts`). The dialog's guard is a close of the
  // dialog: a meeting does not go on, with its microphone, behind a window
  // that is not there. (Finding 1202ec95.)
  const shown = (onClose: () => void, open = true) => (
    <QueryClientProvider client={new QueryClient({ defaultOptions: { queries: { retry: false } } })}>
      <MeetingDialog sessionId="s1" open={open} onClose={onClose} />
    </QueryClientProvider>
  );

  it("pauses a live meeting and lets go of its microphone before the window may be hidden", async () => {
    const onClose = vi.fn();
    backend({});
    render(shown(onClose));
    await clickStart();
    await screen.findByText("Live · Listening");
    const attempt = callsOf("meeting_start")[0].attempt;
    expect(track.stopped).toBe(false);
    await act(() => runHideGuards());
    // By the time the guards are done: the microphone is let go of and the pause is asked for,
    // whatever the dialog's owner does with the asking to close.
    expect(track.stopped).toBe(true);
    expect(mockInvoke).toHaveBeenCalledWith("meeting_pause", { sessionId: "s1", runId: 2, attempt });
    expect(callsOf("meeting_end")).toHaveLength(0);
    expect(onClose).toHaveBeenCalledTimes(1);
  });

  it("holds the window until a microphone that was being asked for has been let go of", async () => {
    let give!: (s: unknown) => void;
    const asked = new Promise((res) => {
      give = res;
    });
    backend({});
    getUserMedia().mockImplementationOnce(() => asked);
    render(shown(() => {}));
    await clickStart();
    await waitFor(() => expect(getUserMedia()).toHaveBeenCalledTimes(1));
    // The microphone is being asked for, and has not been given yet.
    let done = false;
    let run!: Promise<void>;
    act(() => {
      run = runHideGuards().then(() => {
        done = true;
      });
    });
    await act(async () => void (await new Promise((r) => setTimeout(r, 20))));
    expect(done).toBe(false);
    // It is given now, to a meeting that was left: it is let go of at once, and only then are the guards done.
    const late = makeTrack();
    await act(async () => {
      give(stream(late));
      await run;
    });
    expect(done).toBe(true);
    expect(late.stopped).toBe(true);
  });

  // Finding a8ec526f. The dialog goes (another session is opened) while its microphone is
  // still being asked for. Nothing can take that asking back, and no guard of the dialog
  // is left: the page waits for it all the same, and lets go of what is given.
  it("holds the window for a microphone that was being asked for by a dialog that has gone", async () => {
    let give!: (s: unknown) => void;
    backend({});
    getUserMedia().mockImplementationOnce(() => new Promise((res) => (give = res)));
    const { unmount } = render(shown(() => {}));
    await clickStart();
    await waitFor(() => expect(getUserMedia()).toHaveBeenCalledTimes(1));
    unmount();
    let done = false;
    const run = runHideGuards().then(() => void (done = true));
    await new Promise((r) => setTimeout(r, 20));
    expect(done).toBe(false);
    const late = makeTrack();
    give(stream(late));
    await run;
    expect(late.stopped).toBe(true);
  });

  it("holds the window for every microphone that is being asked for, an earlier meeting's and a later one's", async () => {
    const gives: Array<(s: unknown) => void> = [];
    backend({});
    getUserMedia().mockImplementation(() => new Promise((res) => gives.push(res)));
    const first = render(shown(() => {}));
    await clickStart();
    await waitFor(() => expect(gives).toHaveLength(1));
    first.unmount();
    render(shown(() => {}));
    await clickStart();
    await waitFor(() => expect(gives).toHaveLength(2));
    let done = false;
    let run!: Promise<void>;
    act(() => {
      run = runHideGuards().then(() => void (done = true));
    });
    const [a, b] = [makeTrack(), makeTrack()];
    await act(async () => {
      gives[1](stream(b));
      await new Promise((r) => setTimeout(r, 20));
    });
    expect(done).toBe(false);
    await act(async () => {
      gives[0](stream(a));
      await run;
    });
    expect([a.stopped, b.stopped]).toEqual([true, true]);
  });

  // Finding 441f1592. From the app's asking to the app's word on the page's answer, no meeting
  // is started: the window would go with its microphone. First while an earlier meeting's
  // microphone, which its dialog's guard could not take back, still holds the window; then
  // while the app is being answered.
  it("starts no meeting while the window is being hidden, and says why", async () => {
    let give!: (s: unknown) => void;
    let told!: () => void;
    let answered = 0;
    backend({});
    getUserMedia().mockImplementationOnce(() => new Promise((res) => (give = res)));
    render(shown(() => {}));
    await clickStart();
    await waitFor(() => expect(getUserMedia()).toHaveBeenCalledTimes(1));
    let answering!: Promise<void>;
    act(() => {
      answering = answerHiding(() => {
        answered += 1;
        return new Promise<void>((res) => (told = res));
      });
    });
    // The guard has paused the first meeting. Its microphone is still being asked for.
    await clickStart();
    expect(await screen.findByText(/The window is being hidden to the menu bar/)).toBeInTheDocument();
    expect([callsOf("meeting_start").length, getUserMedia().mock.calls.length, answered]).toEqual([1, 1, 0]);
    // That microphone is given, and let go of: only now is the app answered.
    const late = makeTrack();
    await act(async () => {
      give(stream(late));
      await new Promise((r) => setTimeout(r, 20));
    });
    expect([late.stopped, answered]).toEqual([true, 1]);
    // The app has not said its word yet: still no meeting.
    fireEvent.click(screen.getByRole("button", { name: "Start meeting" }));
    expect([callsOf("meeting_start").length, getUserMedia().mock.calls.length]).toEqual([1, 1]);
    // It has: a meeting can be started again.
    await act(async () => {
      told();
      await answering;
    });
    fireEvent.click(screen.getByRole("button", { name: "Start meeting" }));
    await waitFor(() => expect(callsOf("meeting_start")).toHaveLength(2));
  });

  // The same finding, for a start that was let in before the app's asking and comes to its
  // microphone during it. Its dialog's guard would have put it away; here that guard is taken
  // away by hand, as if it had not acted (a dialog its owner has just closed, before the
  // dialog itself has caught up). The microphone step holds the rule by itself.
  it("asks for no microphone while the window is being hidden, for a start that nothing had put away", async () => {
    let oriented!: (v: unknown) => void;
    let told!: () => void;
    // The sound the click started (jsdom has none of its own): it is let go of too.
    const soundClosed = vi.fn(() => Promise.resolve());
    const page = window as unknown as { AudioContext?: unknown };
    page.AudioContext = class {
      resume = () => Promise.resolve();
      close = soundClosed;
    };
    try {
      backend({ orient: () => new Promise((res) => (oriented = res)) });
      render(shown(() => {}));
      await clickStart();
      await waitFor(() => expect(callsOf("meeting_orient")).toHaveLength(1));
      resetHideGuards();
      let answering!: Promise<void>;
      act(() => {
        answering = answerHiding(() => new Promise<void>((res) => (told = res)));
      });
      await act(async () => {
        oriented({ status: "complete", checks: 4, briefing_chars: 900, gaps: [] });
        await new Promise((r) => setTimeout(r, 20));
      });
      expect(getUserMedia()).not.toHaveBeenCalled();
      // Its meeting is paused, as by a close of the dialog, and the dialog says why.
      expect(callsOf("meeting_pause").map((call) => call.runId)).toEqual([2]);
      expect(callsOf("meeting_end")).toHaveLength(0);
      expect(screen.getByText(/was paused before its microphone was asked for/)).toBeInTheDocument();
      expect(screen.queryByText(/Preparing/)).toBeNull();
      expect(soundClosed).toHaveBeenCalledTimes(1);
      await act(async () => {
        told();
        await answering;
      });
      expect(getUserMedia()).not.toHaveBeenCalled();
    } finally {
      delete page.AudioContext;
    }
  });

  it("asks for no microphone once the window may be hidden, for a meeting that was still being started", async () => {
    const starts = manualStarts();
    backend({ start: starts.start });
    render(shown(() => {}));
    await clickStart();
    await waitFor(() => expect(starts.pending).toHaveLength(1));
    // The start has not answered yet: nothing is being asked of the microphone, so the guards are done at once.
    await act(() => runHideGuards());
    // The request was withdrawn at once. It answers now, to a meeting that was left: its
    // own run is ended, and no microphone is asked for.
    await act(async () => {
      starts.pending[0].resolve({ run_id: 2, meeting_no: 2 });
      await new Promise((r) => setTimeout(r, 30));
    });
    expect(callsOf("meeting_end").map((call) => call.runId)).toEqual([null, 2]);
    expect(getUserMedia()).not.toHaveBeenCalled();
  });

  // Its owner has just closed the dialog, and the dialog has not caught up yet: it pauses its
  // meeting in an effect, which runs a moment after what its owner did. The app's asking can
  // fall into that moment. (Here it does, every time: the owner asks the guards from a layout
  // effect, which runs before the dialog's own.) The guard puts the microphone away itself.
  it("lets go of a live microphone itself when its owner has only just closed the dialog", async () => {
    let stoppedAtTheGuards: boolean | null = null;
    function Owner({ open }: { open: boolean }) {
      useLayoutEffect(() => {
        if (open) return;
        void runHideGuards();
        stoppedAtTheGuards = track.stopped;
      }, [open]);
      return shown(() => {}, open);
    }
    backend({});
    const { rerender } = render(<Owner open />);
    await clickStart();
    await screen.findByText("Live · Listening");
    expect(track.stopped).toBe(false);
    rerender(<Owner open={false} />);
    expect(stoppedAtTheGuards).toBe(true);
    await waitFor(() => expect(callsOf("meeting_pause")).toHaveLength(1));
  });

  // Its owner hands it a new `onClose` at every render: the dialog's one guard does not
  // follow that. One guard while it is there, none once it is gone.
  it("has one guard while it is mounted, however often it is rendered, and none afterwards", async () => {
    const onClose = vi.fn();
    backend({});
    const { rerender, unmount } = render(shown(() => onClose(0)));
    for (const n of [1, 2, 3]) rerender(shown(() => onClose(n)));
    await screen.findByRole("button", { name: "Start meeting" });
    await act(() => runHideGuards());
    // Once, and through the close function it was handed last.
    expect(onClose.mock.calls).toEqual([[3]]);
    unmount();
    await act(() => runHideGuards());
    expect(onClose).toHaveBeenCalledTimes(1);
  });

  it("asks for nothing when the window is to be hidden while no meeting dialog is open", async () => {
    const onClose = vi.fn();
    backend({});
    render(shown(onClose, false));
    await act(() => runHideGuards());
    expect(onClose).not.toHaveBeenCalled();
    expect(callsOf("meeting_pause")).toHaveLength(0);
  });

  it("a reopened dialog resumes the paused meeting with a new request and shows what the voice was given", async () => {
    backend({
      view: { run_id: 2, phase: "ready", epoch: 4 },
      connect: () => Promise.resolve({ sdp: "v=0 answer", conn: 2, restored: 6, shortened: 1 }),
    });
    render(dialog("s1"));
    const resume = await screen.findByRole("button", { name: "Resume meeting" });
    expect(screen.queryByRole("button", { name: "Start meeting" })).toBeNull();
    fireEvent.click(resume);
    await waitFor(() =>
      expect(mockInvoke).toHaveBeenCalledWith("meeting_resume", { sessionId: "s1", runId: 2, epoch: 4, holdWork: true, attempt: expect.any(String) }),
    );
    const attempt = callsOf("meeting_resume")[0].attempt;
    await waitFor(() => expect(mockInvoke).toHaveBeenCalledWith("meeting_connect", { sessionId: "s1", runId: 2, attempt, offerSdp: "v=0 offer" }));
    await screen.findByText("Live · Listening");
    expect(screen.getByText(/given the last 6 lines of earlier conversation \(1 shortened/)).toBeInTheDocument();
    expect(callsOf("meeting_start")).toHaveLength(0);
  });

  it("closing the dialog while a Resume is pending pauses that meeting and never ends it", async () => {
    let answer: (v: unknown) => void = () => {};
    backend({ view: { run_id: 2, phase: "ready", epoch: 4 } });
    const base = mockInvoke.getMockImplementation()!;
    mockInvoke.mockImplementation((cmd: string, args?: unknown) =>
      cmd === "meeting_resume" ? new Promise((r) => (answer = r)) : base(cmd, args as never),
    );
    const { rerender } = render(dialog("s1"));
    fireEvent.click(await screen.findByRole("button", { name: "Resume meeting" }));
    await waitFor(() => expect(callsOf("meeting_resume")).toHaveLength(1));
    const attempt = callsOf("meeting_resume")[0].attempt;
    rerender(dialog("s1", false));
    await waitFor(() => expect(mockInvoke).toHaveBeenCalledWith("meeting_pause", { sessionId: "s1", runId: 2, attempt }));
    answer({ run_id: 2, meeting_no: 2 });
    await new Promise((r) => setTimeout(r, 50));
    expect(callsOf("meeting_end")).toHaveLength(0);
    expect(getUserMedia()).not.toHaveBeenCalled();
  });

  it("End meeting on a reopened dialog ends the paused meeting by the epoch it saw", async () => {
    backend({ view: { run_id: 2, phase: "ready", epoch: 4 } });
    render(dialog("s1"));
    await screen.findByRole("button", { name: "Resume meeting" });
    fireEvent.click(screen.getByRole("button", { name: "End meeting" }));
    await waitFor(() => expect(mockInvoke).toHaveBeenCalledWith("meeting_end_paused", { sessionId: "s1", runId: 2, epoch: 4 }));
    expect(callsOf("meeting_end")).toHaveLength(0);
  });

  it("a call that closes by itself leaves the meeting paused, not ended", async () => {
    setup();
    await clickStart();
    await screen.findByText("Live · Listening");
    const attempt = callsOf("meeting_start")[0].attempt;
    act(() => listeners.get("meeting:event")?.({ payload: { session_id: "s1", run_id: 2, conn: 1, kind: "closed", role: null, text: "transport_closed" } }));
    await waitFor(() => expect(mockInvoke).toHaveBeenCalledWith("meeting_pause", { sessionId: "s1", runId: 2, attempt }));
    expect(callsOf("meeting_end")).toHaveLength(0);
    // Said once, with its reason (slice 1b I).
    expect(screen.getByText(/^The voice connection closed \(transport_closed\) at/)).toBeInTheDocument();
  });

  it("divides the transcript by meeting", async () => {
    backend({
      transcript: [
        { meeting_no: 1, run_id: 1, role: "user", source: "typed", text: "first meeting line", at: "2026-11-02T00:52:33Z" },
        { meeting_no: 2, run_id: 2, role: "user", source: "typed", text: "second meeting line", at: "2026-11-02T01:01:37Z" },
      ],
    });
    render(dialog("s1"));
    await screen.findByText("second meeting line");
    const dividers = screen.getAllByRole("separator").map((d) => d.textContent ?? "");
    expect(dividers).toHaveLength(2);
    expect(dividers[0]).toMatch(/^Meeting 1/);
    expect(dividers[1]).toMatch(/^Meeting 2/);
  });

  /** The playback elements the dialog creates (in Start's click). */
  function ownAudio(): HTMLAudioElement[] {
    const created: HTMLAudioElement[] = [];
    const RealAudio = globalThis.Audio;
    vi.stubGlobal("Audio", function (src?: string) {
      const el = new RealAudio(src);
      created.push(el);
      return el;
    });
    return created;
  }
  const turn = (role: string) =>
    act(() => FakePC.last!.dc!.onmessage?.({ data: JSON.stringify({ type: "turn.created", turn: { role } }) }));

  // Slice 1b D1: Stop silences the dialog's own playback element and tells
  // the backend; only the voice's answer to fresh input is heard again — not
  // what it went on to say, nor a reply to the note (EYES-1 c780f25d,
  // 177c2250).
  it("Stop silences the voice's own audio until it answers fresh input", async () => {
    const created = ownAudio();
    try {
      setup();
      await clickStart();
      await screen.findByText("Live · Listening");
      expect(created).toHaveLength(1);
      const audio = created[0];
      const attempt = callsOf("meeting_start")[0].attempt;
      expect(audio.muted).toBe(false);
      fireEvent.click(screen.getByRole("button", { name: "Stop talking" }));
      expect(audio.muted).toBe(true);
      expect(callsOf("meeting_stop_talking")).toEqual([{ sessionId: "s1", runId: 2, attempt, conn: 1 }]);
      expect(await screen.findByText("Live · Silenced until you speak or type")).toBeInTheDocument();
      expect(screen.getByRole("button", { name: "Stop talking" })).toBeDisabled();
      turn("assistant");
      expect(audio.muted).toBe(true);
      turn("user");
      expect(audio.muted).toBe(true);
      turn("assistant");
      expect(audio.muted).toBe(false);
      // Its answer's turn is running: the status says so (slice 1b I).
      expect(await screen.findByText("Live · Speaking…")).toBeInTheDocument();
      expect(screen.getByRole("button", { name: "Stop talking" })).toBeEnabled();
    } finally {
      vi.unstubAllGlobals();
    }
  });

  it("after a Stop, the answer to a typed question is heard", async () => {
    const created = ownAudio();
    try {
      setup();
      await clickStart();
      await screen.findByText("Live · Listening");
      fireEvent.click(screen.getByRole("button", { name: "Stop talking" }));
      expect(created[0].muted).toBe(true);
      fireEvent.change(screen.getByLabelText("Ask the meeting"), { target: { value: "What is DNS?" } });
      fireEvent.click(screen.getByRole("button", { name: "Ask" }));
      await waitFor(() => expect(callsOf("meeting_send_text")).toHaveLength(1));
      turn("assistant");
      expect(created[0].muted).toBe(false);
    } finally {
      vi.unstubAllGlobals();
    }
  });

  // EYES-1 36924a66: S again while silenced is no second Stop (one note, one
  // row); never while typing, never with a modifier.
  it("the S key stops the voice once, and not while typing a question", async () => {
    setup();
    await clickStart();
    await screen.findByText("Live · Listening");
    fireEvent.keyDown(screen.getByLabelText("Ask the meeting"), { key: "s" });
    fireEvent.keyDown(window, { key: "s", metaKey: true });
    expect(callsOf("meeting_stop_talking")).toHaveLength(0);
    fireEvent.keyDown(window, { key: "s" });
    fireEvent.keyDown(window, { key: "S" });
    fireEvent.keyDown(window, { key: "s" });
    expect(callsOf("meeting_stop_talking")).toHaveLength(1);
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

  // Slice 1b F1 (the user, 00:45Z): a meeting orients before the microphone
  // opens or the voice connects, visibly; a Resume orients too (the backend
  // returns at once); an End while it orients opens nothing.
  it("orients before it opens the microphone, and says when preparation is incomplete", async () => {
    let finish: (v: unknown) => void = () => {};
    backend({ orient: () => new Promise((r) => (finish = r)) });
    render(dialog("s1"));
    await clickStart();
    expect(await screen.findByText("Preparing…")).toBeInTheDocument();
    const attempt = callsOf("meeting_start")[0].attempt;
    await waitFor(() => expect(callsOf("meeting_orient")).toEqual([{ sessionId: "s1", runId: 2, attempt }]));
    expect(getUserMedia()).not.toHaveBeenCalled();
    expect(callsOf("meeting_connect")).toHaveLength(0);
    await act(async () => finish({ status: "partial", checks: 2, briefing_chars: 0, gaps: ["no code was read"] }));
    expect(await screen.findByText("Live · Listening")).toBeInTheDocument();
    expect(getUserMedia()).toHaveBeenCalledTimes(1);
    expect(screen.getByText(/preparation is incomplete \(no code was read\)/)).toBeInTheDocument();
  });

  // Slice 1b G (the user, 06:11Z): a draft shows editable with its
  // destination; only Save writes, and it sends exactly the shown text.
  it("shows a notes draft and saves exactly the text the user confirms", async () => {
    backend({
      notesDraft: { draft_id: "d1", meeting_no: 2, slug: "meeting-2-notes", body: "Decided: ship Friday.", lines_covered: 25,
        expected: { updated_at: "2026-11-03T06:00:00Z", last_writer: "hands" }, saved_at: null },
    });
    render(dialog("s1"));
    const box = (await screen.findByLabelText("Meeting notes")) as HTMLTextAreaElement;
    expect(box.value).toBe("Decided: ship Friday.");
    expect(screen.getByText("meeting-2-notes").tagName).toBe("CODE");
    expect(screen.getByText(/replacing the version last changed by hands/)).toBeInTheDocument();
    expect(screen.getByText("Edit it if you like; only Save writes it.")).toBeInTheDocument();
    expect(callsOf("meeting_notes_save")).toHaveLength(0);
    fireEvent.change(box, { target: { value: "Decided: ship Friday.\nOpen: who tells QA?" } });
    fireEvent.click(screen.getByRole("button", { name: "Save to this session" }));
    await waitFor(() =>
      expect(callsOf("meeting_notes_save")).toEqual([{ sessionId: "s1", draftId: "d1", body: "Decided: ship Friday.\nOpen: who tells QA?" }]),
    );
    expect(await screen.findByText("Saved to this session as meeting-2-notes.")).toBeInTheDocument();
  });

  it("Prepare notes asks the live meeting's researcher", async () => {
    setup();
    await clickStart();
    await screen.findByText("Live · Listening");
    fireEvent.click(screen.getByRole("button", { name: "Prepare notes" }));
    const attempt = callsOf("meeting_start")[0].attempt;
    await waitFor(() => expect(callsOf("meeting_prepare_notes")).toEqual([{ sessionId: "s1", runId: 2, attempt }]));
  });

  it("an End while it orients opens no microphone and connects nothing", async () => {
    let finish: (v: unknown) => void = () => {};
    backend({ orient: () => new Promise((r) => (finish = r)) });
    render(dialog("s1"));
    await clickStart();
    await screen.findByText(/^Preparing…/);
    fireEvent.click(screen.getByRole("button", { name: "End meeting" }));
    await act(async () => finish({ status: "complete", checks: 4, briefing_chars: 900 }));
    expect(getUserMedia()).not.toHaveBeenCalled();
    expect(callsOf("meeting_connect")).toHaveLength(0);
  });

  it("a resumed meeting asks for its orientation before it connects", async () => {
    backend({ view: { run_id: 2, phase: "ready", epoch: 4 } });
    render(dialog("s1"));
    fireEvent.click(await screen.findByRole("button", { name: "Resume meeting" }));
    await screen.findByText("Live · Listening");
    const order = mockInvoke.mock.calls.map(([c]) => c).filter((c) => ["meeting_resume", "meeting_orient", "meeting_connect"].includes(c as string));
    expect(order).toEqual(["meeting_resume", "meeting_orient", "meeting_connect"]);
  });

  // Slice 1b E2: the researcher's turn shows while it runs, from the
  // backend's own turn events — not from what the voice says.
  it("shows a lookup only while the researcher's turn runs", async () => {
    setup();
    await clickStart();
    await screen.findByText("Live · Listening");
    const emit = (text: string) =>
      act(() => listeners.get("meeting:event")?.({ payload: { session_id: "s1", run_id: 2, conn: null, kind: "researching", role: null, text } }));
    emit("started");
    expect(await screen.findByText("Live · Researching…")).toBeInTheDocument();
    emit("finished");
    expect(await screen.findByText("Live · Listening")).toBeInTheDocument();
  });

  // Advisory 1b34d654: Resume keeps the meeting's researcher, so the picker
  // is fixed to it and says how to change it.
  it("a paused meeting's research model is shown fixed", async () => {
    backend({ view: { run_id: 2, phase: "ready", epoch: 4, model_id: "m2" } });
    render(dialog("s1"));
    await screen.findByRole("button", { name: "Resume meeting" });
    const picker = screen.getByLabelText("Research model") as HTMLSelectElement;
    await waitFor(() => expect(picker.value).toBe("m2"));
    expect(picker).toBeDisabled();
    expect(screen.getByText("End the meeting to choose another model.")).toBeInTheDocument();
  });

  // Slice 1b I (the user, 09:39Z: "It's confusing to look at the 'Found'
  // and 'Meeting' messages"): one conversation — You and Assistant — and the
  // researcher's work as one closed card per research turn, grouped by the
  // turn id the backend saved, with its exact answer and checks inside.
  it("shows the researcher's turn as one card with its checks, answer and duration", async () => {
    setup();
    await clickStart();
    await screen.findByText("Live · Listening");
    const emit = (payload: unknown) => act(() => listeners.get("meeting:event")?.({ payload }));
    const row = (over: Record<string, unknown>) => ({ meeting_no: 2, run_id: 2, at: "2026-11-04T08:35:00Z", ...over });
    emit({ session_id: "s1", run_id: 2, conn: 1, kind: "final", role: "user", text: "Rate slide 18",
      row: row({ role: "user", source: "typed", text: "Rate slide 18" }) });
    for (const t of ['Checking: cl_read {"path":"talk.md"}', "Checking: session_doc_read {}"]) {
      emit({ session_id: "s1", run_id: 2, conn: null, kind: "check", role: "check", text: t,
        row: row({ role: "check", source: "tool", text: t, turn: "t9" }) });
    }
    emit({ session_id: "s1", run_id: 2, conn: null, kind: "research", role: "research", text: "For slide **18**, scale the columns.",
      row: row({ role: "research", source: "tool", text: "For slide **18**, scale the columns.", turn: "t9", ms: 9400 }) });
    emit({ session_id: "s1", run_id: 2, conn: 1, kind: "final", role: "assistant", text: "For slide fifteen, scale the columns.",
      row: row({ role: "assistant", source: "speech", text: "For slide fifteen, scale the columns." }) });
    expect(await screen.findByText("You · typed")).toBeInTheDocument();
    expect(screen.getAllByText("Assistant").length).toBeGreaterThan(0);
    expect(screen.queryByText("Found")).toBeNull();
    expect(screen.queryByText("Meeting", { selector: "span" })).toBeNull();
    const card = screen.getByRole("button", { name: "Research · 2 checks · 9 s" });
    expect(card).toHaveAttribute("aria-expanded", "false");
    expect(screen.queryByText(/scale the columns\.$/, { selector: "p" })).toBeNull();
    fireEvent.click(card);
    expect(card).toHaveAttribute("aria-expanded", "true");
    // The researcher's exact words sit beside the voice's own.
    expect(screen.getByText("18").tagName).toBe("STRONG");
    expect(screen.getByText('cl_read {"path":"talk.md"}')).toBeInTheDocument();
    expect(screen.getByRole("log", { name: "Meeting transcript" })).toBeInTheDocument();
  });

  it("says what the voice service is doing from its own turn events", async () => {
    setup();
    await clickStart();
    await screen.findByText("Live · Listening");
    const dc = (type: string, role?: string) =>
      act(() => FakePC.last!.dc!.onmessage?.({ data: JSON.stringify(role ? { type, turn: { role } } : { type }) }));
    dc("turn.created", "user");
    expect(await screen.findByText("Live · Hearing you…")).toBeInTheDocument();
    dc("turn.done", "user");
    expect(await screen.findByText("Live · Listening")).toBeInTheDocument();
    dc("turn.created", "assistant");
    expect(await screen.findByText("Live · Speaking…")).toBeInTheDocument();
    dc("turn.done", "assistant");
    expect(await screen.findByText("Live · Listening")).toBeInTheDocument();
    expect(screen.getByText("Mic on")).toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: "Mute" }));
    expect(screen.getByText("Mic muted")).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Unmute" })).toHaveAttribute("aria-pressed", "true");
  });

  it("keeps a typed question when its send fails", async () => {
    backend();
    const base = mockInvoke.getMockImplementation()!;
    mockInvoke.mockImplementation((cmd: string, args?: unknown) =>
      cmd === "meeting_send_text" ? Promise.reject("the meeting is busy ending a lookup") : base(cmd, args as Parameters<typeof invoke>[1]),
    );
    render(dialog("s1"));
    await clickStart();
    await screen.findByText("Live · Listening");
    const box = screen.getByLabelText("Ask the meeting") as HTMLInputElement;
    fireEvent.change(box, { target: { value: "What did Tom ask?" } });
    fireEvent.click(screen.getByRole("button", { name: "Ask" }));
    expect(await screen.findByRole("alert")).toHaveTextContent("busy ending a lookup");
    expect(box.value).toBe("What did Tom ask?");
  });

  it("follows the newest line only while you are at the bottom", async () => {
    setup();
    await clickStart();
    await screen.findByText("Live · Listening");
    const log = screen.getByRole("log", { name: "Meeting transcript" });
    Object.defineProperty(log, "scrollHeight", { configurable: true, value: 1000 });
    Object.defineProperty(log, "clientHeight", { configurable: true, value: 200 });
    log.scrollTop = 100;
    fireEvent.scroll(log);
    const emit = (text: string) =>
      act(() => listeners.get("meeting:event")?.({ payload: { session_id: "s1", run_id: 2, conn: 1, kind: "final", role: "assistant", text } }));
    emit("one");
    emit("two");
    const jump = await screen.findByRole("button", { name: "Jump to latest (2 new)" });
    expect(log.scrollTop).toBe(100);
    fireEvent.click(jump);
    expect(log.scrollTop).toBe(1000);
    expect(screen.queryByRole("button", { name: /Jump to latest/ })).toBeNull();
    // Scrolled up again, then the content shrank until it all fits (a card
    // folded shut): nothing is below the view, so no button claims there is.
    log.scrollTop = 100;
    fireEvent.scroll(log);
    emit("three");
    expect(await screen.findByRole("button", { name: "Jump to latest (1 new)" })).toBeInTheDocument();
    Object.defineProperty(log, "scrollHeight", { configurable: true, value: 200 });
    emit("four");
    await waitFor(() => expect(screen.queryByRole("button", { name: /Jump to latest/ })).toBeNull());
  });

  it("marks exactly the research card whose turn is running", async () => {
    setup();
    await clickStart();
    await screen.findByText("Live · Listening");
    const emit = (payload: unknown) => act(() => listeners.get("meeting:event")?.({ payload }));
    const check = (turn: string) => ({ session_id: "s1", run_id: 2, conn: null, kind: "check", role: "check", text: "Checking: x",
      row: { meeting_no: 2, run_id: 2, role: "check", source: "tool", text: "Checking: x", at: "2026-11-04T14:30:00Z", turn } });
    emit(check("t1"));
    emit({ session_id: "s1", run_id: 2, conn: null, kind: "researching", role: null, text: "started", turn: "t2" });
    emit(check("t2"));
    expect(await screen.findByRole("button", { name: "Research · 1 check · running" })).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Research · 1 check · no recorded answer" })).toBeInTheDocument();
    emit({ session_id: "s1", run_id: 2, conn: null, kind: "researching", role: null, text: "finished", turn: "t2" });
    await waitFor(() => expect(screen.getAllByRole("button", { name: "Research · 1 check · no recorded answer" })).toHaveLength(2));
  });

  /** A dialog whose meeting_get answers with the CURRENT value of
   *  `drafts[sessionId]`, so a test can change a session's draft and refetch. */
  function notesBackend(drafts: Record<string, unknown>) {
    backend();
    const base = mockInvoke.getMockImplementation()!;
    mockInvoke.mockImplementation(async (cmd: string, args?: unknown) => {
      const out = await base(cmd, args as Parameters<typeof invoke>[1]);
      if (cmd !== "meeting_get") return out;
      const sid = (args as { sessionId: string }).sessionId;
      return { ...(out as object), notes_draft: drafts[sid] ?? null };
    });
    const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
    const ui = (sessionId: string) => (
      <QueryClientProvider client={client}>
        <MeetingDialog sessionId={sessionId} open onClose={() => {}} />
      </QueryClientProvider>
    );
    // As SessionView mounts it: one instance per session.
    const keyed = (sessionId: string) => (
      <QueryClientProvider client={client}>
        <MeetingDialog key={sessionId} sessionId={sessionId} open onClose={() => {}} />
      </QueryClientProvider>
    );
    const refetch = (sessionId: string) => act(() => client.invalidateQueries({ queryKey: ["meeting_get", { sessionId }] }));
    return { ui, keyed, refetch };
  }

  /** meeting_notes_save / meeting_notes_discard answered by hand, in order. */
  function heldNotes() {
    const held: { cmd: string; args: Args; resolve: (v: unknown) => void; reject: (e: unknown) => void }[] = [];
    const base = mockInvoke.getMockImplementation()!;
    mockInvoke.mockImplementation((cmd: string, args?: unknown) =>
      cmd === "meeting_notes_save" || cmd === "meeting_notes_discard"
        ? new Promise((resolve, reject) => held.push({ cmd, args: args as Args, resolve, reject }))
        : base(cmd, args as Parameters<typeof invoke>[1]),
    );
    return held;
  }

  // EYES-2 f494698c: a Save owns its own busy flag and freezes what it saves;
  // the next draft can be saved too, a failure can be retried, and Discard
  // behaves the same.
  it("saves draft after draft, freezes the text while it saves, and retries after a failure", async () => {
    const drafts: Record<string, unknown> = { s1: notesDraft("d1", 2, "One.") };
    const { ui, refetch } = notesBackend(drafts);
    const held = heldNotes();
    render(ui("s1"));
    const box = () => screen.getByLabelText("Meeting notes") as HTMLTextAreaElement;
    await waitFor(() => expect(box().value).toBe("One."));
    fireEvent.click(screen.getByRole("button", { name: "Save to this session" }));
    await waitFor(() => expect(held).toHaveLength(1));
    expect(box()).toHaveAttribute("readonly");
    expect(screen.getByRole("button", { name: "Saving…" })).toBeDisabled();
    await act(async () => held[0].reject("the disk is full"));
    expect(await screen.findByText("the disk is full")).toBeInTheDocument();
    expect(box()).not.toHaveAttribute("readonly");
    fireEvent.click(screen.getByRole("button", { name: "Save to this session" }));
    await waitFor(() => expect(held).toHaveLength(2));
    await act(async () => held[1].resolve({ slug: "meeting-2-notes", saved_at: "x", already: false }));
    expect(await screen.findByText("Saved to this session as meeting-2-notes.")).toBeInTheDocument();
    expect(screen.queryByLabelText("Meeting notes")).toBeNull();

    drafts.s1 = notesDraft("d2", 3, "Two.");
    await refetch("s1");
    await waitFor(() => expect(box().value).toBe("Two."));
    fireEvent.change(box(), { target: { value: "Two, edited." } });
    const save = screen.getByRole("button", { name: "Save to this session" });
    expect(save).toBeEnabled();
    fireEvent.click(save);
    await waitFor(() => expect(held).toHaveLength(3));
    expect(held[2].args).toEqual({ sessionId: "s1", draftId: "d2", body: "Two, edited." });
    await act(async () => held[2].resolve({ slug: "meeting-3-notes", saved_at: "y", already: false }));
    expect(await screen.findByText("Saved to this session as meeting-3-notes.")).toBeInTheDocument();

    drafts.s1 = notesDraft("d3", 4, "Three.");
    await refetch("s1");
    await waitFor(() => expect(box().value).toBe("Three."));
    fireEvent.click(screen.getByRole("button", { name: "Discard" }));
    await waitFor(() => expect(held).toHaveLength(4));
    expect(box()).toHaveAttribute("readonly");
    await act(async () => held[3].resolve(null));
    await waitFor(() => expect(screen.queryByLabelText("Meeting notes")).toBeNull());
  });

  it("keeps the text shown when the draft turns out to be saved already", async () => {
    const drafts: Record<string, unknown> = { s1: notesDraft("d1", 2, "One.") };
    const { ui } = notesBackend(drafts);
    const held = heldNotes();
    render(ui("s1"));
    const box = (await screen.findByLabelText("Meeting notes")) as HTMLTextAreaElement;
    await waitFor(() => expect(box.value).toBe("One."));
    fireEvent.change(box, { target: { value: "One, edited." } });
    fireEvent.click(screen.getByRole("button", { name: "Save to this session" }));
    await waitFor(() => expect(held).toHaveLength(1));
    await act(async () => held[0].resolve({ slug: "meeting-2-notes", saved_at: "x", already: true }));
    expect(await screen.findByText(/already saved as meeting-2-notes; the text shown was not written/)).toBeInTheDocument();
    expect((screen.getByLabelText("Meeting notes") as HTMLTextAreaElement).value).toBe("One, edited.");
    expect(screen.getByRole("button", { name: "Save to this session" })).toBeDisabled();
  });

  // EYES-2 96908478: an unresolved choice survives leaving the session and
  // coming back — the dialog is remounted per session, as SessionView does.
  it("brings back an unresolved notes choice after a session switch", async () => {
    for (const [newer, label] of [
      [notesDraft("d2", 2, "Second draft."), "Keep my edits"],
      [notesDraft("d9", 3, "Meeting 3 notes."), "Show meeting 3's draft"],
    ] as const) {
      resetMeetingFormStashes();
      const drafts: Record<string, unknown> = { s1: notesDraft("d1", 2, "First draft."), s2: notesDraft("b1", 5, "B.") };
      const { keyed, refetch } = notesBackend(drafts);
      const view = render(keyed("s1"));
      const box = () => screen.getByLabelText("Meeting notes") as HTMLTextAreaElement;
      await waitFor(() => expect(box().value).toBe("First draft."));
      fireEvent.change(box(), { target: { value: "First draft, my edit." } });
      drafts.s1 = newer;
      await refetch("s1");
      expect(await screen.findByRole("button", { name: label })).toBeInTheDocument();
      view.rerender(keyed("s2"));
      await waitFor(() => expect(box().value).toBe("B."));
      view.rerender(keyed("s1"));
      await waitFor(() => expect(box().value).toBe("First draft, my edit."));
      expect(screen.getByRole("button", { name: label })).toBeInTheDocument();
      expect(screen.getByText("meeting-2-notes")).toBeInTheDocument();
      view.unmount();
    }
  });
  const notesDraft = (id: string, meeting: number, body: string) => ({
    draft_id: id, meeting_no: meeting, slug: `meeting-${meeting}-notes`, body, lines_covered: 10, expected: null, saved_at: null,
  });

  // EYES-2 72e12de1: a newer draft of the same meeting never overwrites what
  // the user is typing; they choose, and Save waits for the choice.
  it("keeps the user's notes edits when a newer draft of the same meeting arrives, until they choose", async () => {
    const drafts: Record<string, unknown> = { s1: notesDraft("d1", 2, "First draft.") };
    const { ui, refetch } = notesBackend(drafts);
    render(ui("s1"));
    const box = (await screen.findByLabelText("Meeting notes")) as HTMLTextAreaElement;
    await waitFor(() => expect(box.value).toBe("First draft."));
    fireEvent.change(box, { target: { value: "First draft, with my edit." } });
    drafts.s1 = notesDraft("d2", 2, "Second draft.");
    await refetch("s1");
    expect(await screen.findByText(/A newer draft of these notes is ready/)).toBeInTheDocument();
    expect(box.value).toBe("First draft, with my edit.");
    expect(screen.getByRole("button", { name: "Save to this session" })).toBeDisabled();
    fireEvent.click(screen.getByRole("button", { name: "Keep my edits" }));
    expect(box.value).toBe("First draft, with my edit.");
    fireEvent.click(screen.getByRole("button", { name: "Save to this session" }));
    await waitFor(() =>
      expect(callsOf("meeting_notes_save")).toEqual([{ sessionId: "s1", draftId: "d2", body: "First draft, with my edit." }]),
    );
    expect(await screen.findByText("Saved to this session as meeting-2-notes.")).toBeInTheDocument();

    drafts.s1 = notesDraft("d3", 2, "Third draft.");
    await refetch("s1");
    const next = (await screen.findByLabelText("Meeting notes")) as HTMLTextAreaElement;
    await waitFor(() => expect(next.value).toBe("Third draft."));
    fireEvent.change(next, { target: { value: "Third, edited." } });
    drafts.s1 = notesDraft("d4", 2, "Fourth draft.");
    await refetch("s1");
    fireEvent.click(await screen.findByRole("button", { name: "Use the new draft" }));
    expect(next.value).toBe("Fourth draft.");
  });

  // EYES-2 3b8f8847: a draft of ANOTHER meeting is not a revision of the
  // edited one — its edits cannot be kept under it, and nothing saves.
  it("never saves one meeting's edited notes as another meeting's", async () => {
    const drafts: Record<string, unknown> = { s1: notesDraft("d1", 2, "Meeting 2 notes.") };
    const { ui, refetch } = notesBackend(drafts);
    render(ui("s1"));
    const box = (await screen.findByLabelText("Meeting notes")) as HTMLTextAreaElement;
    await waitFor(() => expect(box.value).toBe("Meeting 2 notes."));
    fireEvent.change(box, { target: { value: "Meeting 2 notes, edited." } });
    drafts.s1 = notesDraft("d9", 3, "Meeting 3 notes.");
    await refetch("s1");
    expect(await screen.findByText(/Meeting 3's notes draft replaced this one/)).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Keep my edits" })).toBeNull();
    expect(screen.getByRole("button", { name: "Save to this session" })).toBeDisabled();
    expect(screen.getByText("meeting-2-notes")).toBeInTheDocument();
    expect(box.value).toBe("Meeting 2 notes, edited.");
    fireEvent.click(screen.getByRole("button", { name: "Show meeting 3's draft" }));
    expect(box.value).toBe("Meeting 3 notes.");
    expect(screen.getByText("meeting-3-notes")).toBeInTheDocument();
    expect(callsOf("meeting_notes_save")).toHaveLength(0);
  });

  // EYES-2 3b8f8847: switching sessions neither carries one session's notes
  // into another's draft nor loses them — they come back with their session.
  it("keeps each session's notes edits and question to that session", async () => {
    const drafts: Record<string, unknown> = { s1: notesDraft("a1", 2, "A's draft."), s2: notesDraft("b1", 5, "B's draft.") };
    const { ui } = notesBackend(drafts);
    const view = render(ui("s1"));
    const box = () => screen.getByLabelText("Meeting notes") as HTMLTextAreaElement;
    await waitFor(() => expect(box().value).toBe("A's draft."));
    fireEvent.change(box(), { target: { value: "A's draft, edited." } });
    view.rerender(ui("s2"));
    await waitFor(() => expect(box().value).toBe("B's draft."));
    expect(screen.getByText("meeting-5-notes")).toBeInTheDocument();
    expect(screen.queryByText(/newer draft/)).toBeNull();
    fireEvent.click(screen.getByRole("button", { name: "Save to this session" }));
    await waitFor(() => expect(callsOf("meeting_notes_save")).toEqual([{ sessionId: "s2", draftId: "b1", body: "B's draft." }]));
    view.rerender(ui("s1"));
    await waitFor(() => expect(box().value).toBe("A's draft, edited."));
    expect(screen.getByText("meeting-2-notes")).toBeInTheDocument();
  });

  it("a send that finishes after a session switch leaves the new session's question alone", async () => {
    let finish: (v: unknown) => void = () => {};
    backend();
    const base = mockInvoke.getMockImplementation()!;
    mockInvoke.mockImplementation((cmd: string, args?: unknown) =>
      cmd === "meeting_send_text" ? new Promise((r) => (finish = r)) : base(cmd, args as Parameters<typeof invoke>[1]),
    );
    const view = render(dialog("s1"));
    await clickStart();
    await screen.findByText("Live · Listening");
    fireEvent.change(screen.getByLabelText("Ask the meeting"), { target: { value: "Same words" } });
    fireEvent.click(screen.getByRole("button", { name: "Ask" }));
    await waitFor(() => expect(callsOf("meeting_send_text")).toHaveLength(1));
    view.rerender(dialog("s2"));
    await clickStart();
    await screen.findByText("Live · Listening");
    const box = screen.getByLabelText("Ask the meeting") as HTMLInputElement;
    fireEvent.change(box, { target: { value: "Same words" } });
    await act(async () => finish(null));
    expect(box.value).toBe("Same words");
    expect(screen.getByRole("button", { name: "Ask" })).toBeEnabled();
  });

  // Slice 1b J (the user, 15:26Z: "see the caption WHILE the voice agent is
  // speaking"): the voice's line shows as it is spoken, the finished line
  // stays a few seconds, an older line never replaces a newer one.
  it("captions the voice's line while it speaks", async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    try {
      setup();
      await clickStart();
      await screen.findByText("Live · Listening");
      const caption = () => screen.getByTestId("live-caption");
      const emit = (payload: Record<string, unknown>) =>
        act(() => listeners.get("meeting:event")?.({ payload: { session_id: "s1", run_id: 2, conn: 1, role: "assistant", ...payload } }));
      emit({ kind: "caption", seq: 1, text: "Slide 18" });
      expect(caption()).toHaveTextContent("Slide 18");
      expect(screen.getByText("Assistant is saying")).toBeInTheDocument();
      emit({ kind: "caption", seq: 1, text: "Slide 18 is about scaling. The columns" });
      expect(caption()).toHaveTextContent("Slide 18 is about scaling. The columns");
      expect(screen.getByText("The columns").className).toContain("text-on-surface");
      emit({ kind: "caption", seq: 1, text: "stale" , conn: 7 });
      expect(caption()).not.toHaveTextContent("stale");
      emit({ kind: "final", text: "Slide 18 is about scaling. The columns share a scale.",
        row: { meeting_no: 2, run_id: 2, role: "assistant", source: "speech", text: "Slide 18 is about scaling. The columns share a scale.", at: "x" } });
      expect(await screen.findByText("Assistant said")).toBeInTheDocument();
      expect(caption()).toHaveTextContent("The columns share a scale.");
      emit({ kind: "caption", seq: 2, text: "Next" });
      emit({ kind: "caption", seq: 1, text: "older line" });
      expect(caption()).toHaveTextContent("Next");
      emit({ kind: "final", text: "Next.", row: { meeting_no: 2, run_id: 2, role: "assistant", source: "speech", text: "Next.", at: "y" } });
      await act(async () => {
        vi.advanceTimersByTime(CAPTION_HOLD_MS + 100);
      });
      await waitFor(() => expect(caption()).toHaveTextContent(""));
      expect(screen.getByText("Caption")).toBeInTheDocument();
      // Stop hides what the voice goes on to say.
      emit({ kind: "caption", seq: 3, text: "while silenced" });
      fireEvent.click(screen.getByRole("button", { name: "Stop talking" }));
      expect(caption()).not.toHaveTextContent("while silenced");
    } finally {
      vi.useRealTimers();
    }
  });

  it("keeps the caption size the user picked", async () => {
    window.localStorage.removeItem("bot-hq.meeting.captionSize");
    const first = setup();
    await clickStart();
    await screen.findByText("Live · Listening");
    expect(screen.getByRole("button", { name: "Medium captions" })).toHaveAttribute("aria-pressed", "true");
    fireEvent.click(screen.getByRole("button", { name: "Large captions" }));
    expect(screen.getByTestId("live-caption").style.fontSize).toBe("26px");
    first.unmount();
    setup();
    await clickStart();
    await screen.findByText("Live · Listening");
    expect(screen.getByRole("button", { name: "Large captions" })).toHaveAttribute("aria-pressed", "true");
    window.localStorage.removeItem("bot-hq.meeting.captionSize");
  });

  it("shows a long caption's tail from a word start and splits the sentence being said", () => {
    expect(captionParts("One. Two three", 100)).toEqual({ earlier: "One. ", current: "Two three" });
    expect(captionParts("No end yet", 100)).toEqual({ earlier: "", current: "No end yet" });
    const long = captionParts("alpha beta gamma delta epsilon", 14);
    expect(long.current.startsWith("…")).toBe(true);
    expect(long.current).toBe("…delta epsilon");
  });

  // Build 1: each lookup shows its question; a running one can be cancelled;
  // Quick or Deep is chosen for the meeting.
  it("lists the question being researched with a Cancel, and switches Quick and Deep", async () => {
    setup();
    await clickStart();
    await screen.findByText("Live · Listening");
    const attempt = callsOf("meeting_start")[0].attempt;
    expect(screen.getByRole("button", { name: "Quick" })).toHaveAttribute("aria-pressed", "true");
    fireEvent.click(screen.getByRole("button", { name: "Deep" }));
    await waitFor(() => expect(callsOf("meeting_set_depth")).toEqual([{ sessionId: "s1", runId: 2, attempt, deep: true }]));
    expect(await screen.findByText("thorough, up to 10 minutes a question")).toBeInTheDocument();
    const emit = (payload: Record<string, unknown>) =>
      act(() => listeners.get("meeting:event")?.({ payload: { session_id: "s1", run_id: 2, conn: null, ...payload } }));
    emit({ kind: "researching", role: null, text: "started", turn: "h1" });
    emit({ kind: "check", role: "ask", text: "Rate slide 18",
      row: { meeting_no: 2, run_id: 2, role: "ask", source: "voice", text: "Rate slide 18", at: "x", turn: "h1" } });
    expect(await screen.findByText("Researching: Rate slide 18")).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Research: Rate slide 18 · running" })).toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: "Cancel" }));
    await waitFor(() => expect(callsOf("meeting_cancel_research")).toEqual([{ sessionId: "s1", runId: 2, attempt, turn: "h1" }]));
    emit({ kind: "researching", role: null, text: "finished", turn: "h1" });
    await waitFor(() => expect(screen.queryByText("Researching: Rate slide 18")).toBeNull());
  });

  // EYES-2 9a32b716: a resumed meeting shows the backend's depth and the
  // lookup still running, so Quick reaches the backend.
  it("a resumed meeting shows the backend's depth and the lookup still running", async () => {
    backend({
      view: { run_id: 2, phase: "ready", epoch: 4 },
      resumeAnswer: { deep: true, lookup: { turn: "h1", ms: 5000 } },
      transcript: [{ meeting_no: 2, run_id: 2, role: "ask", source: "voice", text: "Rate slide 18", at: "2026-11-05T01:00:00Z", turn: "h1" }],
    });
    render(dialog("s1"));
    fireEvent.click(await screen.findByRole("button", { name: "Resume meeting" }));
    await screen.findByText("Live · Listening");
    const attempt = callsOf("meeting_resume")[0].attempt;
    expect(screen.getByRole("button", { name: "Deep" })).toHaveAttribute("aria-pressed", "true");
    expect(screen.getByText("Researching: Rate slide 18")).toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: "Quick" }));
    await waitFor(() => expect(callsOf("meeting_set_depth")).toEqual([{ sessionId: "s1", runId: 2, attempt, deep: false }]));
    await waitFor(() => expect(screen.getByRole("button", { name: "Quick" })).toHaveAttribute("aria-pressed", "true"));
  });

  it("changes the depth one request at a time", async () => {
    let answer: (v: unknown) => void = () => {};
    backend();
    const base = mockInvoke.getMockImplementation()!;
    mockInvoke.mockImplementation((cmd: string, args?: unknown) =>
      cmd === "meeting_set_depth" ? new Promise((r) => (answer = r)) : base(cmd, args as never),
    );
    render(dialog("s1"));
    await clickStart();
    await screen.findByText("Live · Listening");
    fireEvent.click(screen.getByRole("button", { name: "Deep" }));
    await waitFor(() => expect(screen.getByRole("button", { name: "Quick" })).toBeDisabled());
    fireEvent.click(screen.getByRole("button", { name: "Quick" }));
    expect(callsOf("meeting_set_depth")).toHaveLength(1);
    await act(async () => answer(null));
    await waitFor(() => expect(screen.getByRole("button", { name: "Deep" })).toHaveAttribute("aria-pressed", "true"));
    expect(screen.getByRole("button", { name: "Quick" })).toBeEnabled();
    fireEvent.click(screen.getByRole("button", { name: "Quick" }));
    await waitFor(() => expect(callsOf("meeting_set_depth").map((c) => c.deep)).toEqual([true, false]));
  });

  // Build 1: every question of a lookup is listed; a lookup that ended with
  // no answer stays open, to ask again (into the box, for the user to send)
  // or dismiss.
  it("keeps a lookup that ended without an answer open until asked again or dismissed", async () => {
    setup();
    await clickStart();
    await screen.findByText("Live · Listening");
    const emit = (payload: Record<string, unknown>) =>
      act(() => listeners.get("meeting:event")?.({ payload: { session_id: "s1", run_id: 2, conn: null, ...payload } }));
    const row = (role: string, source: string, text: string) =>
      emit({ kind: "check", role, text, row: { meeting_no: 2, run_id: 2, role, source, text, at: "x", turn: "h1" } });
    emit({ kind: "researching", role: null, text: "started", turn: "h1" });
    row("ask", "voice", "Rate slide 18");
    row("ask", "voice", "Answer please");
    expect(await screen.findByText("Researching: Rate slide 18")).toBeInTheDocument();
    expect(screen.getByText("and: Answer please")).toBeInTheDocument();
    row("unanswered", "host", "This lookup ended without an answer.");
    emit({ kind: "researching", role: null, text: "finished", turn: "h1" });
    expect(await screen.findByText("Not answered: Rate slide 18 · Answer please")).toBeInTheDocument();
    expect(screen.queryByText("Researching: Rate slide 18")).toBeNull();
    expect(screen.getByRole("button", { name: "Research: Rate slide 18 (+1 more) · not answered" })).toBeInTheDocument();
    expect(screen.queryByText("This lookup ended without an answer.")).toBeNull();
    fireEvent.click(screen.getByRole("button", { name: "Ask again" }));
    expect(screen.getByLabelText("Ask the meeting")).toHaveValue("Rate slide 18 Answer please");
    expect(callsOf("meeting_send_text")).toHaveLength(0);
    fireEvent.click(screen.getByRole("button", { name: "Dismiss" }));
    await waitFor(() => expect(screen.queryByText(/^Not answered:/)).toBeNull());
  });

  // EYES-2 5fab5f49: only the backend's "no longer running" takes a lookup
  // off the strip; any other failure keeps it, with its Cancel.
  it("a Cancel takes a lookup off the strip only when the backend says it had ended", async () => {
    const answers: Array<() => Promise<unknown>> = [
      () => Promise.reject("the app-server did not answer"),
      () => Promise.resolve(false),
    ];
    backend();
    const base = mockInvoke.getMockImplementation()!;
    mockInvoke.mockImplementation((cmd: string, args?: unknown) =>
      cmd === "meeting_cancel_research" ? answers.shift()!() : base(cmd, args as never),
    );
    render(dialog("s1"));
    await clickStart();
    await screen.findByText("Live · Listening");
    const emit = (payload: Record<string, unknown>) =>
      act(() => listeners.get("meeting:event")?.({ payload: { session_id: "s1", run_id: 2, conn: null, ...payload } }));
    emit({ kind: "researching", role: null, text: "started", turn: "h1" });
    emit({ kind: "check", role: "ask", text: "Rate slide 18",
      row: { meeting_no: 2, run_id: 2, role: "ask", source: "voice", text: "Rate slide 18", at: "x", turn: "h1" } });
    fireEvent.click(await screen.findByRole("button", { name: "Cancel" }));
    expect(await screen.findByText("the app-server did not answer")).toBeInTheDocument();
    expect(screen.getByText("Researching: Rate slide 18")).toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: "Cancel" }));
    await waitFor(() => expect(screen.queryByText("Researching: Rate slide 18")).toBeNull());
    expect(callsOf("meeting_cancel_research")).toHaveLength(2);
  });

  // EYES-2 5fab5f49: a saved end wins over a running mark that came late.
  it("a lookup whose end is saved shows as not answered even if the Resume still reports it running", async () => {
    backend({
      view: { run_id: 2, phase: "ready", epoch: 4 },
      resumeAnswer: { lookup: { turn: "h1", ms: 9000 } },
      transcript: [
        { meeting_no: 2, run_id: 2, role: "ask", source: "voice", text: "Rate slide 18", at: "2026-11-05T01:00:00Z", turn: "h1" },
        { meeting_no: 2, run_id: 2, role: "unanswered", source: "host", text: "This lookup ended without an answer.", at: "2026-11-05T01:01:00Z", turn: "h1" },
      ],
    });
    render(dialog("s1"));
    fireEvent.click(await screen.findByRole("button", { name: "Resume meeting" }));
    await screen.findByText("Live · Listening");
    expect(screen.getByText("Not answered: Rate slide 18")).toBeInTheDocument();
    expect(screen.queryByText("Researching: Rate slide 18")).toBeNull();
  });

  it("Ask again never replaces an unsent question, and a dismissal outlasts a remount", async () => {
    const opts = {
      view: { run_id: 2, phase: "ready", epoch: 4 },
      transcript: [
        { meeting_no: 2, run_id: 2, role: "ask", source: "voice", text: "Rate slide 18", at: "2026-11-05T01:00:00Z", turn: "h1" },
        { meeting_no: 2, run_id: 2, role: "unanswered", source: "host", text: "This lookup ended without an answer.", at: "2026-11-05T01:01:00Z", turn: "h1" },
      ],
    };
    backend(opts);
    const first = render(dialog("s1"));
    fireEvent.click(await screen.findByRole("button", { name: "Resume meeting" }));
    await screen.findByText("Live · Listening");
    fireEvent.change(screen.getByLabelText("Ask the meeting"), { target: { value: "my own draft" } });
    fireEvent.click(screen.getByRole("button", { name: "Ask again" }));
    expect(screen.getByLabelText("Ask the meeting")).toHaveValue("my own draft");
    expect(screen.getByText("Your unsent question is still in the box: send or clear it first.")).toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: "Dismiss" }));
    await waitFor(() => expect(screen.queryByText(/^Not answered:/)).toBeNull());
    first.unmount();
    backend(opts);
    render(dialog("s1"));
    fireEvent.click(await screen.findByRole("button", { name: "Resume meeting" }));
    await screen.findByText("Live · Listening");
    expect(screen.queryByText(/^Not answered:/)).toBeNull();
  });

  it("typing asks the meeting through meeting_send_text", async () => {
    setup();
    await clickStart();
    await screen.findByText("Live · Listening");
    fireEvent.change(screen.getByLabelText("Ask the meeting"), { target: { value: "What did Tom ask?" } });
    fireEvent.click(screen.getByRole("button", { name: "Ask" }));
    const attempt = callsOf("meeting_start")[0].attempt;
    await waitFor(() =>
      expect(mockInvoke).toHaveBeenCalledWith("meeting_send_text", { sessionId: "s1", runId: 2, attempt, text: "What did Tom ask?" }),
    );
  });
});

import { describe, it, expect, vi, beforeEach } from "vitest";
import { ServiceTally, SpeechOnset, closeLink, openLink, outboundStats, type MeetingLink } from "./meetingRtc";

class FakePC {
  iceGatheringState = "complete";
  localDescription: { sdp: string } | null = null;
  ontrack: unknown = null;
  closed = false;
  dc = { onmessage: null as ((e: { data: unknown }) => void) | null };
  addTrack() {}
  addTransceiver() {}
  createDataChannel() {
    return this.dc;
  }
  async createOffer() {
    return { type: "offer", sdp: "v=0 offer" };
  }
  async setLocalDescription(d: { sdp: string }) {
    this.localDescription = d;
  }
  addEventListener() {}
  removeEventListener() {}
  close() {
    this.closed = true;
  }
}

/** An AudioContext whose analyser hears a steady sine of the given amplitude. */
function fakeContext(amplitude: number, state = "running") {
  const closed = vi.fn(() => Promise.resolve());
  const disconnect = vi.fn();
  const ctx = {
    state,
    createMediaStreamSource: () => ({ connect: () => {}, disconnect }),
    createAnalyser: () => ({
      fftSize: 0,
      getFloatTimeDomainData(buf: Float32Array) {
        for (let i = 0; i < buf.length; i += 1) buf[i] = amplitude * Math.sin((2 * Math.PI * i) / 32);
      },
    }),
    close: closed,
  };
  return { ctx: ctx as unknown as AudioContext, closed, disconnect };
}

const track = { enabled: true, stop: vi.fn(), readyState: "live", muted: false, label: "Built-in" };

beforeEach(() => {
  track.stop.mockClear();
  (globalThis as unknown as { RTCPeerConnection: unknown }).RTCPeerConnection = FakePC;
  Object.defineProperty(globalThis.navigator, "mediaDevices", {
    configurable: true,
    value: { getUserMedia: vi.fn(async () => ({ getAudioTracks: () => [track], getTracks: () => [track] })) },
  });
});

describe("meeting audio link diagnostics", () => {
  it("meters the microphone in dBFS and closes the meter and the context with the link", async () => {
    const loud = fakeContext(0.1);
    const link = await openLink(new Audio(), loud.ctx);
    // A 0.1 sine is about −23 dBFS → about 62 %.
    expect(link.meter?.level()).toBeGreaterThan(55);
    expect(link.meter?.level()).toBeLessThan(70);
    closeLink(link, null);
    expect(track.stop).toHaveBeenCalled();
    expect(loud.disconnect).toHaveBeenCalled();
    expect(loud.closed).toHaveBeenCalled();
    expect(link.dc.onmessage).toBeNull();

    const silent = await openLink(new Audio(), fakeContext(0).ctx);
    expect(silent.meter?.level()).toBe(0);
    const suspended = await openLink(new Audio(), fakeContext(0.1, "suspended").ctx);
    expect(suspended.meter?.level()).toBeNull();
    const none = await openLink(new Audio(), null);
    expect(none.meter).toBeNull();
  });

  it("counts service events by category and keeps no text", () => {
    const tally = new ServiceTally();
    for (const e of [
      { type: "session.started", session: { id: "rtc_1" } },
      { type: "turn.created", turn: { role: "user", transcript: "my password is hunter2" } },
      { type: "turn.created", turn: { role: "assistant", transcript: "hello" } },
      { type: "turn.created", turn: { role: "system" } },
      { type: "input_transcript.added", item: { text: "hunter2" } },
      { type: "output_transcript.added", item: { text: "hi" } },
      { type: "delegation.created", item: { content: [{ text: "look this up" }] } },
      { type: "session.usage.updated", usage: { audio_duration_ms: 2800 } },
      { type: "error", error: { message: "secret detail" } },
      { type: "turn.delta", delta: "x" },
    ]) {
      tally.add(JSON.stringify(e));
    }
    tally.add("{not json");
    const counts = tally.take();
    expect(counts).toEqual({
      session_started: 1,
      user_turns: 1,
      assistant_turns: 1,
      input_transcript: 1,
      output_transcript: 1,
      delegations: 1,
      errors: 1,
      other: 3,
    });
    expect(tally.userTurns).toBe(1);
    expect(tally.usageAudioMs).toBe(2800);
    expect(JSON.stringify(tally)).not.toContain("hunter2");
    expect(tally.take().user_turns).toBe(0);
    expect(tally.userTurns).toBe(1);
  });

  it("records timed turn marks, calls back on each turn and keeps only the newest marks", () => {
    const tally = new ServiceTally();
    const turns: string[] = [];
    tally.onTurn = (role) => turns.push(role);
    tally.mark("local_speech_started", 1000);
    tally.add(JSON.stringify({ type: "turn.created", turn: { role: "user" } }));
    tally.add(JSON.stringify({ type: "turn.done", turn: { role: "user" } }));
    tally.add(JSON.stringify({ type: "turn.created", turn: { role: "assistant" } }));
    tally.add(JSON.stringify({ type: "turn.done", turn: { role: "assistant", transcript: "secret words" } }));
    tally.mark("stop_pressed", 1500);
    expect(turns).toEqual(["user", "assistant"]);
    const marks = tally.takeMarks(900);
    expect(marks.map((m) => m.kind)).toEqual([
      "local_speech_started",
      "user_turn_started",
      "user_turn_done",
      "assistant_turn_started",
      "assistant_turn_done",
      "stop_pressed",
    ]);
    expect(marks[0].at_ms).toBe(100);
    expect(marks[5].at_ms).toBe(600);
    expect(JSON.stringify(marks)).not.toContain("secret");
    expect(tally.takeMarks(0)).toEqual([]);
    for (let i = 0; i < 40; i += 1) tally.mark("stop_pressed", i);
    expect(tally.takeMarks(0)).toHaveLength(32);
  });

  it("finds the local speech onset only after a quiet spell", () => {
    const onset = new SpeechOnset(30, 300);
    expect(onset.feed(null, 0)).toBe(false);
    expect(onset.feed(10, 0)).toBe(false);
    expect(onset.feed(50, 100)).toBe(true);
    expect(onset.feed(60, 150)).toBe(false);
    expect(onset.feed(5, 200)).toBe(false);
    expect(onset.feed(55, 350)).toBe(false); // a gap shorter than 300 ms is one utterance
    expect(onset.feed(5, 400)).toBe(false);
    expect(onset.feed(5, 750)).toBe(false);
    expect(onset.feed(55, 800)).toBe(true);
  });

  it("reads the outgoing audio counters, and nothing when the webview reports none", async () => {
    const pc = {
      getStats: async () =>
        new Map<string, Record<string, unknown>>([
          ["a", { type: "outbound-rtp", kind: "audio", packetsSent: 7, bytesSent: 900 }],
          ["b", { type: "media-source", kind: "audio", totalAudioEnergy: 0.5, totalSamplesDuration: 3 }],
          ["c", { type: "outbound-rtp", kind: "video", packetsSent: 99 }],
        ]),
    };
    expect(await outboundStats({ pc } as unknown as MeetingLink)).toEqual({
      packetsSent: 7,
      bytesSent: 900,
      audioEnergy: 0.5,
      samplesDuration: 3,
    });
    expect(await outboundStats({ pc: {} } as unknown as MeetingLink)).toEqual({
      packetsSent: null,
      bytesSent: null,
      audioEnergy: null,
      samplesDuration: null,
    });
  });
});

/**
 * The meeting's audio link: the microphone (when allowed), one
 * RTCPeerConnection with the `oai-events` data channel Codex's realtime start
 * expects, and the remote voice on an <audio> element.
 *
 * Audio flows directly between this webview and the voice service; bot-hq's
 * backend only relays the offer and the answer SDP (`meeting_connect`), and
 * keeps the transcript from the app-server's events.
 */

/** What an open link exposes to the dialog. */
export interface MeetingLink {
  pc: RTCPeerConnection;
  /** Null when the microphone was refused: the meeting still listens and the
   *  user can type, but nothing is heard from them. */
  mic: MediaStream | null;
  /** Why the microphone is unavailable, when it is. */
  micError: string | null;
  offerSdp: string;
  /** The `oai-events` channel; its messages are counted, never kept. */
  dc: RTCDataChannel;
  /** The microphone's level meter, when an AudioContext could run one. */
  meter: Meter | null;
  /** The service's events by category (EYES-2 db1c0d8c: metadata only). */
  service: ServiceTally;
  /** Owned by the link from here on: `closeLink` closes it. */
  ctx: AudioContext | null;
}

/** The service's event categories counted between two diagnostics samples
 *  (field names match the backend's `ServiceCounts`). */
export interface ServiceCounts {
  session_started: number;
  user_turns: number;
  assistant_turns: number;
  input_transcript: number;
  output_transcript: number;
  delegations: number;
  errors: number;
  other: number;
}

function emptyCounts(): ServiceCounts {
  return {
    session_started: 0,
    user_turns: 0,
    assistant_turns: 0,
    input_transcript: 0,
    output_transcript: 0,
    delegations: 0,
    errors: 0,
    other: 0,
  };
}

/**
 * What the dialog reads from the service's event channel: counts by
 * category and the latest usage figure, never text. `userTurns` counts
 * `turn.created` with role `user` — a provider-side user turn, not proof
 * that it came from the microphone (EYES-2).
 */
/** A timed event kind (slice 1b D2; matches the backend's `DiagMarkKind`). */
export type MarkKind =
  | "user_turn_started"
  | "user_turn_done"
  | "assistant_turn_started"
  | "assistant_turn_done"
  | "local_speech_started"
  | "stop_pressed";

/** Marks per sample (the backend refuses more). */
export const MAX_MARKS = 32;

/** What the dialog's status line follows (slice 1b I): the service's own turn
 *  boundaries and hand-offs, as they arrive — an observation, never a guess
 *  from silence. A `turn.created` is not proof that sound was heard or
 *  played. */
export type ServiceSignal = "user_started" | "user_done" | "assistant_started" | "assistant_done" | "delegated";

export class ServiceTally {
  private pending = emptyCounts();
  private marks: { kind: MarkKind; at: number }[] = [];
  userTurns = 0;
  usageAudioMs: number | null = null;
  /** Called as each service turn starts (the dialog's Stop recovery). */
  onTurn: ((role: "user" | "assistant") => void) | null = null;
  /** Called on each turn boundary and hand-off (the dialog's status line). */
  onSignal: ((signal: ServiceSignal) => void) | null = null;

  /** Record a timed event (monotonic clock); only the newest are kept. */
  mark(kind: MarkKind, at: number = performance.now()) {
    this.marks.push({ kind, at });
    if (this.marks.length > MAX_MARKS) this.marks.splice(0, this.marks.length - MAX_MARKS);
  }

  /** The marks since the previous take, as offsets into the window that
   *  opened at `windowStart`; resets them. */
  takeMarks(windowStart: number): { kind: MarkKind; at_ms: number }[] {
    const out = this.marks.map((m) => ({ kind: m.kind, at_ms: Math.max(0, Math.min(10_000, Math.round(m.at - windowStart))) }));
    this.marks = [];
    return out;
  }

  add(raw: unknown) {
    let event: { type?: unknown; turn?: { role?: unknown }; usage?: { audio_duration_ms?: unknown } };
    try {
      event = JSON.parse(String(raw));
    } catch {
      this.pending.other += 1;
      return;
    }
    const type = typeof event?.type === "string" ? event.type : "";
    if (type === "session.started") this.pending.session_started += 1;
    else if (type === "turn.created") {
      const role = event.turn?.role;
      if (role === "user") {
        this.pending.user_turns += 1;
        this.userTurns += 1;
        this.mark("user_turn_started");
        this.onTurn?.("user");
        this.onSignal?.("user_started");
      } else if (role === "assistant") {
        this.pending.assistant_turns += 1;
        this.mark("assistant_turn_started");
        this.onTurn?.("assistant");
        this.onSignal?.("assistant_started");
      } else this.pending.other += 1;
    } else if (type === "turn.done") {
      const role = event.turn?.role;
      if (role === "user") {
        this.mark("user_turn_done");
        this.onSignal?.("user_done");
      } else if (role === "assistant") {
        this.mark("assistant_turn_done");
        this.onSignal?.("assistant_done");
      } else this.pending.other += 1;
    } else if (type === "input_transcript.added") this.pending.input_transcript += 1;
    else if (type === "output_transcript.added") this.pending.output_transcript += 1;
    else if (type === "delegation.created") {
      this.pending.delegations += 1;
      this.onSignal?.("delegated");
    }
    else if (type === "session.usage.updated") {
      const ms = event.usage?.audio_duration_ms;
      if (typeof ms === "number" && Number.isFinite(ms) && ms >= 0) this.usageAudioMs = Math.round(ms);
    } else if (type.includes("error")) this.pending.errors += 1;
    else this.pending.other += 1;
  }

  /** The counts since the previous take; resets them. */
  take(): ServiceCounts {
    const counts = this.pending;
    this.pending = emptyCounts();
    return counts;
  }
}

/**
 * The local speech onset (slice 1b D2): the level rising to `threshold` after
 * at least `quietMs` below it. A measurement for the interruption retest —
 * never used to mute anything (EYES-2: volume cannot tell the user from echo
 * or noise).
 */
export class SpeechOnset {
  private quietSince: number | null = null;
  private speaking = false;
  constructor(
    private threshold = 30,
    private quietMs = 300,
  ) {}

  /** Feed one level (0–100, or null with no meter); true at an onset. */
  feed(level: number | null, now: number = performance.now()): boolean {
    if (level === null) return false;
    if (level < this.threshold) {
      if (this.quietSince === null) this.quietSince = now;
      if (now - this.quietSince >= this.quietMs) this.speaking = false;
      return false;
    }
    this.quietSince = null;
    if (this.speaking) return false;
    this.speaking = true;
    return true;
  }
}

/** A microphone level meter. */
export interface Meter {
  /** 0–100 (−60 dBFS and below is 0), or null while the context is not running. */
  level(): number | null;
  close(): void;
}

function startMeter(ctx: AudioContext | null, mic: MediaStream | null): Meter | null {
  if (!ctx || !mic) return null;
  try {
    const source = ctx.createMediaStreamSource(mic);
    const analyser = ctx.createAnalyser();
    analyser.fftSize = 1024;
    source.connect(analyser);
    const buf = new Float32Array(analyser.fftSize);
    return {
      level() {
        if (ctx.state !== "running") return null;
        analyser.getFloatTimeDomainData(buf);
        let sum = 0;
        for (let i = 0; i < buf.length; i += 1) sum += buf[i] * buf[i];
        const rms = Math.sqrt(sum / buf.length);
        if (!(rms > 0)) return 0;
        return Math.max(0, Math.min(100, Math.round(((20 * Math.log10(rms) + 60) / 60) * 100)));
      },
      close() {
        try {
          source.disconnect();
        } catch {
          // already disconnected
        }
      },
    };
  } catch {
    return null;
  }
}

/** An AudioContext for the meter, created inside the user's click so it may
 *  run; null where the webview has none. */
export function newAudioContext(): AudioContext | null {
  try {
    const Ctor = window.AudioContext ?? (window as unknown as { webkitAudioContext?: typeof AudioContext }).webkitAudioContext;
    if (!Ctor) return null;
    const ctx = new Ctor();
    void ctx.resume().catch(() => {});
    return ctx;
  } catch {
    return null;
  }
}

/** Close a context no link took over. */
export function closeContext(ctx: AudioContext | null) {
  if (ctx) void ctx.close().catch(() => {});
}

/** The outgoing audio's counters, as far as the webview reports them. */
export interface OutboundStats {
  packetsSent: number | null;
  bytesSent: number | null;
  /** `totalAudioEnergy` of the microphone source. */
  audioEnergy: number | null;
  /** `totalSamplesDuration` in seconds. */
  samplesDuration: number | null;
}

const num = (v: unknown): number | null => (typeof v === "number" && Number.isFinite(v) && v >= 0 ? v : null);

export async function outboundStats(link: MeetingLink): Promise<OutboundStats> {
  const out: OutboundStats = { packetsSent: null, bytesSent: null, audioEnergy: null, samplesDuration: null };
  try {
    const report = await link.pc.getStats();
    report.forEach((stat) => {
      const s = stat as Record<string, unknown>;
      if (s.type === "outbound-rtp" && s.kind === "audio") {
        out.packetsSent = num(s.packetsSent);
        out.bytesSent = num(s.bytesSent);
      } else if (s.type === "media-source" && s.kind === "audio") {
        out.audioEnergy = num(s.totalAudioEnergy);
        out.samplesDuration = num(s.totalSamplesDuration);
      }
    });
  } catch {
    // The webview reports no statistics.
  }
  return out;
}

/** Wait until ICE gathering completes, or `ms` passes (the voice service
 *  accepts an offer without every candidate). */
function gathered(pc: RTCPeerConnection, ms: number): Promise<void> {
  if (pc.iceGatheringState === "complete") return Promise.resolve();
  return new Promise((resolve) => {
    const done = () => {
      clearTimeout(timer);
      pc.removeEventListener("icegatheringstatechange", check);
      resolve();
    };
    const check = () => {
      if (pc.iceGatheringState === "complete") done();
    };
    const timer = setTimeout(done, ms);
    pc.addEventListener("icegatheringstatechange", check);
  });
}

/**
 * Open the microphone and build the offer. `audio` and `ctx` must already
 * exist and have been started inside the user's click, so the remote voice
 * may play and the meter may run. The returned link owns `ctx`; when this
 * throws, the caller still owns it.
 */
export async function openLink(audio: HTMLAudioElement, ctx: AudioContext | null = null, retryInput = false): Promise<MeetingLink> {
  let mic: MediaStream | null = null;
  let micError: string | null = null;
  try {
    mic = await navigator.mediaDevices.getUserMedia({ audio: true });
  } catch (err) {
    micError = err instanceof Error ? `${err.name}: ${err.message}` : String(err);
  }
  let pc: RTCPeerConnection | null = null;
  try {
    pc = new RTCPeerConnection();
    const link = await offer(pc, mic, micError, audio, retryInput);
    return { ...link, meter: startMeter(ctx, mic), ctx };
  } catch (err) {
    // Setup failed after the microphone opened — the connection's own
    // constructor included: release it (EYES-1 e09530bc, EYES-2).
    for (const track of mic?.getTracks() ?? []) track.stop();
    pc?.close();
    throw err;
  }
}

async function offer(
  pc: RTCPeerConnection,
  mic: MediaStream | null,
  micError: string | null,
  audio: HTMLAudioElement,
  retryInput: boolean,
): Promise<Omit<MeetingLink, "meter" | "ctx">> {
  if (mic) {
    for (const track of mic.getAudioTracks()) pc.addTrack(track, mic);
  } else {
    pc.addTransceiver("audio", { direction: retryInput ? "sendrecv" : "recvonly" });
  }
  const dc = pc.createDataChannel("oai-events");
  const service = new ServiceTally();
  dc.onmessage = (e) => service.add(e.data);
  pc.ontrack = (e) => {
    audio.srcObject = e.streams[0] ?? new MediaStream([e.track]);
    void audio.play().catch(() => {});
  };
  const offer = await pc.createOffer();
  await pc.setLocalDescription(offer);
  await gathered(pc, 2000);
  return { pc, mic, micError, offerSdp: pc.localDescription?.sdp ?? offer.sdp ?? "", dc, service };
}

/** Mute or unmute the microphone (also push-to-talk). */
export function setMicEnabled(link: MeetingLink | null, enabled: boolean) {
  for (const track of link?.mic?.getAudioTracks() ?? []) track.enabled = enabled;
}

/** Stop the microphone, the meter and the event counting, close the
 *  connection, silence the voice. */
export function closeLink(link: MeetingLink | null, audio: HTMLAudioElement | null) {
  for (const track of link?.mic?.getTracks() ?? []) track.stop();
  link?.meter?.close();
  if (link) link.dc.onmessage = null;
  link?.pc.close();
  closeContext(link?.ctx ?? null);
  if (audio) {
    audio.pause();
    audio.srcObject = null;
  }
}

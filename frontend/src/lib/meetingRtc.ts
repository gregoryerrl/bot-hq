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
 * Open the microphone and build the offer. `audio` must already exist and
 * have been started inside the user's click, so the remote voice may play.
 */
export async function openLink(audio: HTMLAudioElement): Promise<MeetingLink> {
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
    return await offer(pc, mic, micError, audio);
  } catch (err) {
    // Setup failed after the microphone opened — the connection's own
    // constructor included: release it (EYES-1 e09530bc, EYES-2).
    for (const track of mic?.getTracks() ?? []) track.stop();
    pc?.close();
    throw err;
  }
}

async function offer(pc: RTCPeerConnection, mic: MediaStream | null, micError: string | null, audio: HTMLAudioElement): Promise<MeetingLink> {
  if (mic) {
    for (const track of mic.getAudioTracks()) pc.addTrack(track, mic);
  } else {
    pc.addTransceiver("audio", { direction: "recvonly" });
  }
  pc.createDataChannel("oai-events");
  pc.ontrack = (e) => {
    audio.srcObject = e.streams[0] ?? new MediaStream([e.track]);
    void audio.play().catch(() => {});
  };
  const offer = await pc.createOffer();
  await pc.setLocalDescription(offer);
  await gathered(pc, 2000);
  return { pc, mic, micError, offerSdp: pc.localDescription?.sdp ?? offer.sdp ?? "" };
}

/** Mute or unmute the microphone (also push-to-talk). */
export function setMicEnabled(link: MeetingLink | null, enabled: boolean) {
  for (const track of link?.mic?.getAudioTracks() ?? []) track.enabled = enabled;
}

/** Stop the microphone, close the connection, silence the voice. */
export function closeLink(link: MeetingLink | null, audio: HTMLAudioElement | null) {
  for (const track of link?.mic?.getTracks() ?? []) track.stop();
  link?.pc.close();
  if (audio) {
    audio.pause();
    audio.srcObject = null;
  }
}

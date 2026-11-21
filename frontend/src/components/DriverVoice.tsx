import { useEffect, useRef, useState } from "react";
import { useTauriEvent } from "../hooks/useTauriEvent";
import { invoke } from "@tauri-apps/api/core";
import { errorMessage } from "../hooks/useInvoke";
import type { DriverStatusView } from "../lib/bindings";
import { registerHideGuard, holdWindowFor } from "../lib/hideGuards";
import { closeLink, openLink, setMicEnabled, type MeetingLink } from "../lib/meetingRtc";
import { Button } from "./ui/Button";

export function DriverVoice({ project, status }: { project: string; status: DriverStatusView }) {
  const activeCaption = useRef<{attempt: string; conversation: string; revision: number} | null>(null);
  const [caption, setCaption] = useState("");
  useTauriEvent<{project:string; conversation:string; attempt:string; revision:number; text:string}>("native:driver-caption", entry => {
    const active = activeCaption.current;
    if (active && entry.project === project && entry.conversation === active.conversation && entry.attempt === active.attempt && entry.revision > active.revision) {
      active.revision = entry.revision;
      setCaption(entry.text);
    }
  }, [project]);
  const audio = useRef<HTMLAudioElement>(null);
  const live = useRef<MeetingLink | null>(null);
  const [mic, setMic] = useState(true);
  const [muted, setMuted] = useState(false);
  const [volume, setVolume] = useState(1);
  const [state, setState] = useState("Connecting voice…");
  const [retry, setRetry] = useState(0);
  const [failed, setFailed] = useState(false);
  const [visible, setVisible] = useState(!document.hidden);
  const micOn = useRef(mic);
  const current = useRef(status);
  current.current = status;
  const ended = status.standing.kind === "ending" || status.standing.kind === "lost";
  useEffect(() => {
    const changed = () => setVisible(!document.hidden);
    document.addEventListener("visibilitychange", changed);
    return () => document.removeEventListener("visibilitychange", changed);
  }, []);
  useEffect(() => {
    micOn.current = mic;
    setMicEnabled(live.current, mic);
  }, [mic]);
  useEffect(() => {
    if (audio.current) {
      audio.current.muted = muted;
      audio.current.volume = volume;
    }
  }, [muted, volume]);
  // An explicit end in this panel stays ended. Re-entering the project opens voice anew.
  const started = useRef<string | null>(null);
  const intentionallyEnded = status.standing.kind === "ended" && started.current === status.conversation;
  useEffect(() => {
    if (!visible || ended || intentionallyEnded) {
      setState("Voice offline");
      return;
    }
    const player = audio.current;
    if (!player) return;
    let cancelled = false;
    let conversation: string | null = null;
    let link: MeetingLink | null = null;
    let requested = false;
    let disconnectTimer: ReturnType<typeof setTimeout> | undefined;
    const attempt = crypto.randomUUID();
    const stop = () => {
      if (requested) void invoke("native_driver_stop_voice", { project, conversation, attempt }).catch(() => {});
    };
    const clean = () => {
      if (activeCaption.current?.attempt === attempt) { activeCaption.current = null; setCaption(""); }
      clearTimeout(disconnectTimer);
      if (live.current === link) live.current = null;
      if (link) {
        link.pc.onconnectionstatechange = null;
        link.dc.onclose = null;
        closeLink(link, player);
        link = null;
      }
      stop();
    };
    async function connect() {
      setFailed(false);
      setState("Connecting voice…");
      const initial = current.current;
      const named = ["running", "starting"].includes(initial.standing.kind) ? initial.conversation : null;
      conversation = await invoke<string>("native_driver_open_voice", { project, conversation: named });
      if (cancelled) return;
      started.current = conversation;
      const deadline = Date.now() + 45000;
      while (!cancelled) {
        const view = await invoke<DriverStatusView>("native_driver_status", { project });
        if (view.conversation === conversation && view.standing.kind === "running") break;
        if (Date.now() > deadline || (view.conversation === conversation && ["ended", "lost", "not_started"].includes(view.standing.kind))) {
          throw new Error(view.standing.why || "Driver did not become ready for voice");
        }
        await new Promise(resolve => setTimeout(resolve, 150));
      }
      if (cancelled || document.hidden) return;
      const pending = holdWindowFor(async () => {
        const opened = await openLink(player!);
        if (cancelled || document.hidden) { closeLink(opened, null); return null; }
        return opened;
      });
      const opened = await pending;
      if (!opened) return;
      if (cancelled || document.hidden) { closeLink(opened, null); return; }
      link = opened;
      live.current = opened;
      setMicEnabled(opened, micOn.current);
      activeCaption.current = { attempt, conversation, revision: 0 };
      requested = true;
      const sdp = await invoke<string>("native_driver_connect_voice", { project, conversation, attempt, offer: opened.offerSdp });
      if (cancelled) { stop(); return; }
      const disconnected = () => {
        if (cancelled || link !== opened) return;
        clean(); setState("Voice disconnected"); setFailed(true);
      };
      opened.dc.onclose = disconnected;
      opened.pc.onconnectionstatechange = () => {
        if (cancelled) return;
        clearTimeout(disconnectTimer);
        if (opened.pc.connectionState === "disconnected") disconnectTimer = setTimeout(disconnected, 5000);
        if (opened.pc.connectionState === "connected") setState(opened.micError ? "Microphone unavailable" : "Voice connected");
        if (opened.pc.connectionState === "failed" || opened.pc.connectionState === "closed") {
          disconnected();
        }
      };
      await opened.pc.setRemoteDescription({ type: "answer", sdp });
    }
    // Defer until after a transient mount has had the opportunity to release ownership.
    const timer = setTimeout(() => void connect().catch(error => {
      if (!cancelled) { clean(); setState(errorMessage(error)); setFailed(true); }
    }), 0);
    const release = registerHideGuard(() => {
      cancelled = true;
      clearTimeout(timer);
      clean();
      setVisible(false);
    });
    return () => { release(); cancelled = true; clearTimeout(timer); clean(); };
  }, [project, retry, visible, ended, intentionallyEnded]);
  return (
    <div aria-label="Driver voice" className="mt-2 flex flex-wrap items-center gap-2">
      <audio ref={audio} autoPlay />
      <Button size="sm" aria-pressed={mic} onClick={() => setMic(!mic)}>{mic ? "Mic on" : "Mic off"}</Button>
      <Button size="sm" aria-pressed={muted} onClick={() => setMuted(!muted)}>{muted ? "Unmute Driver" : "Mute Driver"}</Button>
      <label className="flex items-center gap-1 font-code-sm text-code-sm">Volume
        <input type="range" min="0" max="1" step="0.05" value={volume} onChange={e => setVolume(Number(e.target.value))} />
      </label>
      <span role="status" className="font-code-sm text-code-sm text-muted">{state}</span>
      {caption && <p aria-label="Driver captions" className="basis-full font-body-md text-body-md leading-relaxed">{caption}</p>}
      {failed && <Button size="sm" onClick={() => setRetry(v => v + 1)}>Reconnect voice</Button>}
    </div>
  );
}

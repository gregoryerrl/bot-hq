import { act, render, screen, waitFor, fireEvent } from "@testing-library/react";
import { expect, it, vi } from "vitest";
import { invoke } from "@tauri-apps/api/core";
import type { DriverStatusView } from "../lib/bindings";
import { openLink, closeLink, setMicEnabled, type MeetingLink } from "../lib/meetingRtc";
import { DriverVoice } from "./DriverVoice";

const captionEvents = vi.hoisted(() => ({ receive: (_payload: unknown) => {} }));
vi.mock("../hooks/useTauriEvent", () => ({
  useTauriEvent: (_name: string, callback: (payload: unknown) => void) => { captionEvents.receive = callback; },
}));
vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn() }));
vi.mock("../lib/meetingRtc", () => ({ openLink: vi.fn(), closeLink: vi.fn(), setMicEnabled: vi.fn() }));

it("connects on entry and keeps mic, playback mute and volume independent", async () => {
  const status = { conversation: "c1", standing: { kind: "running" } } as DriverStatusView;
  const link = { dc: {}, offerSdp: "offer", pc: { setRemoteDescription: vi.fn().mockResolvedValue(undefined) } } as unknown as MeetingLink;
  vi.mocked(openLink).mockResolvedValue(link);
  vi.mocked(invoke).mockImplementation(async command => {
    if (command === "native_driver_open_voice") return "c1";
    if (command === "native_driver_status") return status;
    if (command === "native_driver_connect_voice") return "answer";
    return null;
  });
  const view = render(<DriverVoice project="pilot" status={status} />);
  await waitFor(() => expect(link.pc.setRemoteDescription).toHaveBeenCalledWith({ type: "answer", sdp: "answer" }));
  const audio = view.container.querySelector("audio")!;
  expect(audio.muted).toBe(false);
  expect(setMicEnabled).toHaveBeenLastCalledWith(link, true);
  fireEvent.click(screen.getByRole("button", { name: "Mute Driver" }));
  expect(audio.muted).toBe(true);
  expect(setMicEnabled).toHaveBeenLastCalledWith(link, true);
  const args = vi.mocked(invoke).mock.calls.find(([method]) => method === "native_driver_connect_voice")?.[1] as {attempt: string};
  const caption = { project:"pilot", conversation:"c1", attempt:args.attempt, revision:2, text:"Spoken reply" };
  act(() => {
    captionEvents.receive(caption);
    captionEvents.receive({...caption, revision:1, text:"Old fragment"});
    captionEvents.receive({...caption, attempt:"other", revision:3, text:"Other connection"});
  });
  expect(screen.getByLabelText("Driver captions")).toHaveTextContent("Spoken reply");
  fireEvent.click(screen.getByRole("button", { name: "Mic on" }));
  expect(setMicEnabled).toHaveBeenLastCalledWith(link, false);
  fireEvent.change(screen.getByRole("slider", { name: "Volume" }), { target: { value: "0.35" } });
  expect(audio.volume).toBe(0.35);
  expect(audio.muted).toBe(true);
  view.unmount();
  expect(closeLink).toHaveBeenCalledWith(link, audio);
  expect(invoke).toHaveBeenCalledWith("native_driver_stop_voice", expect.objectContaining({project:"pilot",conversation:"c1"}));
});

it("releases a late microphone grant after leaving the project", async () => {
  vi.clearAllMocks();
  const status = { conversation: "c1", standing: { kind: "running" } } as DriverStatusView;
  let grant!: (link: MeetingLink) => void;
  vi.mocked(openLink).mockImplementation(() => new Promise(resolve => { grant = resolve; }));
  vi.mocked(invoke).mockImplementation(async command => command === "native_driver_status" ? status : "c1");
  const view = render(<DriverVoice project="pilot" status={status} />);
  await waitFor(() => expect(openLink).toHaveBeenCalledTimes(1));
  view.unmount();
  const link = { dc: {}, pc: {}, offerSdp: "late" } as MeetingLink;
  grant(link);
  await waitFor(() => expect(closeLink).toHaveBeenCalledWith(link, null));
  expect(invoke).not.toHaveBeenCalledWith("native_driver_connect_voice", expect.anything());
});

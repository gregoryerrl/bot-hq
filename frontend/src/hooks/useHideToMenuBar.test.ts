import { renderHook, act, waitFor } from "@testing-library/react";
import { describe, it, expect, vi, beforeEach } from "vitest";
import { invoke } from "@tauri-apps/api/core";
import { useHideToMenuBar } from "./useHideToMenuBar";
import { registerHideGuard, resetHideGuards } from "../lib/hideGuards";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn(async () => true) }));
const listeners = new Map<string, (e: { payload: unknown }) => void>();
vi.mock("@tauri-apps/api/event", () => ({
  listen: vi.fn((name: string, handler: (e: { payload: unknown }) => void) => {
    listeners.set(name, handler);
    return Promise.resolve(() => listeners.delete(name));
  }),
}));
const mockInvoke = vi.mocked(invoke);

/** The page, as far as this is concerned: whatever mounts the hook. */
const page = () => renderHook(() => useHideToMenuBar());

/** The app asks whether the window may be hidden, under the number `request`. */
const ask = (request: number) => act(() => listeners.get("menu-bar:hiding")?.({ payload: { request } }));
/** Let what was just asked be carried out, when nothing is to come of it. */
const settle = () => act(async () => void (await new Promise((done) => setTimeout(done, 20))));
const answered = () => mockInvoke.mock.calls.filter(([cmd]) => cmd === "menu_bar_hide_ready").map(([, args]) => args);

beforeEach(() => {
  mockInvoke.mockClear();
  listeners.clear();
  resetHideGuards();
});

describe("useHideToMenuBar", () => {
  it("answers the app at once when nothing has to be put away, with the asking's own number", async () => {
    page();
    await waitFor(() => expect(listeners.has("menu-bar:hiding")).toBe(true));
    ask(4);
    await waitFor(() => expect(answered()).toEqual([{ request: 4 }]));
    ask(5);
    await waitFor(() => expect(answered()).toEqual([{ request: 4 }, { request: 5 }]));
  });

  // Finding 1202ec95. The window is hidden when the page has answered, and the page answers
  // only when everything that must not go on behind a hidden window has been put away.
  it("does not answer before every guard has run", async () => {
    let done!: () => void;
    const putAway = new Promise<void>((res) => {
      done = res;
    });
    registerHideGuard(() => putAway);
    page();
    await waitFor(() => expect(listeners.has("menu-bar:hiding")).toBe(true));
    ask(9);
    await settle();
    expect(answered()).toEqual([]);
    done();
    await waitFor(() => expect(answered()).toEqual([{ request: 9 }]));
  });

  it("does not answer at all when a guard fails: the window stays", async () => {
    const said = vi.spyOn(console, "error").mockImplementation(() => {});
    registerHideGuard(() => Promise.reject(new Error("the microphone would not let go")));
    page();
    await waitFor(() => expect(listeners.has("menu-bar:hiding")).toBe(true));
    ask(2);
    await settle();
    expect(answered()).toEqual([]);
    expect(said).toHaveBeenCalled();
    said.mockRestore();
  });
});

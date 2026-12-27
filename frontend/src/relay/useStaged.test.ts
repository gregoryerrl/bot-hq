import { act, renderHook, waitFor } from "@testing-library/react";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { createElement, type ReactNode } from "react";
import { beforeEach, expect, it, vi } from "vitest";
import { invoke } from "@tauri-apps/api/core";
import type { StagedRead, StagedResponseView } from "../lib/bindings";
import { useTrayStaging } from "../stores/trayStaging";
import { useStaged } from "./useStaged";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn() }));
vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn(async () => () => {}) }));

let slots: Record<string, StagedResponseView | null>;
beforeEach(() => {
  slots = {};
  localStorage.clear();
  useTrayStaging.setState({ staged: {}, held: {} });
  // The slot as the backend keeps it: whole, and changed only where it still
  // stands as it was read.
  vi.mocked(invoke).mockImplementation(async (command: string, args?: unknown) => {
    const { sessionId, text, picks, read } = args as StagedResponseView & { sessionId: string; read: StagedRead };
    const held = slots[sessionId] ?? null;
    if (command === "get_staged_response") return held;
    if (JSON.stringify(read.held) !== JSON.stringify(held)) throw new Error("what is staged has changed");
    if (command === "stage_user_response" && !text.trim() && picks.length === 0) throw new Error("nothing to stage");
    slots[sessionId] = command === "unstage_user_response" ? null : { text, picks };
    return null;
  });
});

/** Each card and the message box has a hook of its own. */
const two = async (first = "s-1", second = "s-1") => {
  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  const wrapper = ({ children }: { children: ReactNode }) => createElement(QueryClientProvider, { client }, children);
  const box = renderHook(() => useStaged(first), { wrapper }).result;
  const card = renderHook(() => useStaged(second), { wrapper }).result;
  await waitFor(() => expect(box.current.known && card.current.known).toBe(true));
  return { box, card, client };
};
const pick = { choice_id: "c-1", picked: "Yes" };

it("stages a message and an answer that come at the same moment, both", async () => {
  const { box, card } = await two();
  const ends = await act(() => Promise.allSettled([box.current.stage("Stop that.", []), card.current.stage("", [pick])]));
  expect(ends.map((e) => e.status)).toEqual(["fulfilled", "fulfilled"]);
  expect(slots["s-1"]).toEqual({ text: "Stop that.", picks: [pick] });
});

it("does not let a slower read restore a withdrawn answer", async () => {
  const old = { text: "", picks: [pick] };
  slots["s-1"] = old;
  const { card, client } = await two();
  const key = ["get_staged_response", { sessionId: "s-1" }];
  let finish = () => {};
  vi.mocked(invoke).mockImplementationOnce(() => new Promise((done) => (finish = () => done(old))));
  const refresh = client.invalidateQueries({ queryKey: key });
  await act(() => expect(card.current.takeBack("c-1")).resolves.toBe("Yes"));
  await act(async () => { finish(); await refresh; });
  expect(client.getQueryData(key)).toBeNull();
  expect(slots["s-1"]).toBeNull();
});

it("shows a changed pick and waits for a fresh take-back", async () => {
  slots["s-1"] = { text: "", picks: [pick] };
  const { card } = await two();
  const changed = { text: "", picks: [{ ...pick, picked: "No" }] };
  slots["s-1"] = changed;
  await act(() => expect(card.current.takeBack("c-1")).rejects.toThrow("what is staged has changed"));
  expect(slots["s-1"]).toBe(changed);
  await waitFor(() => expect(card.current.staged).toEqual(changed));
  await act(() => expect(card.current.takeBack("c-1")).resolves.toBe("No"));
  expect(slots["s-1"]).toBeNull();
});

it("takes back an empty option by its choice id", async () => {
  slots["s-1"] = { text: "", picks: [{ choice_id: "c-1", picked: "" }] };
  const { card } = await two();
  await act(() => expect(card.current.takeBack("c-1")).resolves.toBe(""));
  expect(slots["s-1"]).toBeNull();
});

it("takes a message back while an answer is staged, and keeps the answer", async () => {
  slots["s-1"] = { text: "Stop that.", picks: [] };
  const { box, card } = await two();
  const adopt = vi.fn<(text: string) => void>();
  const [words] = await act(() => Promise.all([box.current.takeBack(null, adopt), card.current.stage("", [pick])]));
  expect(adopt).toHaveBeenCalledExactlyOnceWith("Stop that.");
  expect(words).toBe("Stop that.");
  expect(slots["s-1"]).toEqual({ text: "", picks: [pick] });
});

it.each([
  ["the same words", "Stop that."],
  ["other words", "Go on."],
])("leaves %s that were staged after the message the user saw", async (_, text) => {
  slots["s-1"] = { id: "r-1", text: "Stop that.", picks: [] };
  const { box } = await two();
  const adopt = vi.fn(() => true);
  const pressed = box.current.takeBack;
  // The first is delivered and a second staged before the change has its turn.
  slots["s-1"] = { id: "r-2", text, picks: [] };
  await act(() => expect(pressed(null, adopt)).rejects.toThrow("what is staged has changed"));
  expect(slots["s-1"]).toEqual({ id: "r-2", text, picks: [] });
  expect(adopt).not.toHaveBeenCalled();
  expect(useTrayStaging.getState().moving).toEqual({});
  // Shown now, it can be taken back.
  await waitFor(() => expect(box.current.staged?.id).toBe("r-2"));
  await act(() => expect(box.current.takeBack(null, adopt)).resolves.toBe(text));
  expect(slots["s-1"]).toBeNull();
});

it("goes on after a change that was refused, and waits for no other session", async () => {
  slots["s-1"] = { text: "Stop that.", picks: [] };
  const { box, card } = await two();
  const [full, staged] = await act(() => Promise.allSettled([box.current.stage("And that.", []), card.current.stage("", [pick])]));
  expect(full).toMatchObject({ status: "rejected", reason: { message: "a message is staged already" } });
  expect(staged!.status).toBe("fulfilled");
  expect(slots["s-1"]).toEqual({ text: "Stop that.", picks: [pick] });

  const other = await two("s-2", "s-3");
  const answer = vi.mocked(invoke).getMockImplementation()!;
  vi.mocked(invoke).mockImplementation((command, args) =>
    (args as { sessionId: string }).sessionId === "s-2" ? new Promise(() => {}) : answer(command, args),
  );
  void other.box.current.stage("Never answered.", []);
  await act(() => other.card.current.stage("", [pick]));
  expect(slots["s-3"]).toEqual({ text: "", picks: [pick] });
});

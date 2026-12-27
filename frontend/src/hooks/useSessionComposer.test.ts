import { createElement, type ReactNode } from "react";
import { act, fireEvent, render, renderHook, waitFor } from "@testing-library/react";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { ChatInput } from "../components/ChatInput";
import { useSessionComposer } from "./useSessionComposer";
import type { StagedRead, StagedResponseView } from "../lib/bindings";
import { inTurn } from "../lib/staging";
import { useStaged } from "../relay/useStaged";
import { useTrayStaging } from "../stores/trayStaging";
import type { TrayRow } from "../components/HaltBanner";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn() }));
vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn() }));

const mockInvoke = vi.mocked(invoke);
const mockListen = vi.mocked(listen);

const row = (choice_id: string, kind: string): TrayRow =>
  ({
    id: 1,
    session_id: "s-one",
    choice_id,
    agent: "hands",
    kind,
    prompt: "Pick one",
    options: kind === "approval" ? ["Approve", "Reject"] : ["Yes", "No"],
    status: "pending",
    asked_at: "2026-12-21T10:00:00Z",
    review_state: "not_applicable",
  }) as unknown as TrayRow;

function wrapper({ children }: { children: ReactNode }) {
  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  return createElement(QueryClientProvider, { client }, children);
}

beforeEach(() => {
  mockInvoke.mockReset();
  mockInvoke.mockImplementation(async (cmd: string) => {
    if (cmd === "session_doc_search" || cmd === "cl_index_search") return [];
    return null;
  });
  mockListen.mockReset();
  mockListen.mockImplementation(async () => () => {});
  useTrayStaging.setState({ staged: {}, held: {} });
});

describe("useSessionComposer", () => {
  it("sends a message with no staged picks through broadcast_message", async () => {
    const { result } = renderHook(() => useSessionComposer("s-one", [row("c-q", "question")]), {
      wrapper,
    });
    await act(async () => {
      await result.current.inputProps.onSend("hello");
    });
    expect(mockInvoke).toHaveBeenCalledWith("broadcast_message", {
      sessionId: "s-one",
      text: "hello",
    });
    expect(mockInvoke).not.toHaveBeenCalledWith("send_user_response", expect.anything());
  });

  it("sends staged picks with the message as one user response", async () => {
    useTrayStaging.getState().stage("s-one", "c-q", "Yes");
    const { result } = renderHook(() => useSessionComposer("s-one", [row("c-q", "question")]), {
      wrapper,
    });
    await waitFor(() => expect(result.current.inputProps.stagedAnswers).toBe(1));
    await act(async () => {
      await result.current.inputProps.onSend("and this");
    });
    expect(mockInvoke).toHaveBeenCalledWith("send_user_response", {
      sessionId: "s-one",
      text: "and this",
      picks: [{ choice_id: "c-q", picked: "Yes" }],
    });
    expect(mockInvoke).not.toHaveBeenCalledWith("broadcast_message", expect.anything());
  });

  it("lists the pending approvals, oldest first, apart from the other cards", () => {
    const { result } = renderHook(
      () =>
        useSessionComposer("s-one", [
          row("c-a1", "approval"),
          row("c-q", "question"),
          row("c-a2", "approval"),
        ]),
      { wrapper },
    );
    expect(result.current.pendingApprovals.map((r) => r.choice_id)).toEqual(["c-a1", "c-a2"]);
  });

  it("stages and unstages through the backend's staged response", async () => {
    const held = { text: "later", picks: [] };
    let slot: typeof held | null = null;
    mockInvoke.mockImplementation(async (cmd: string) => {
      if (cmd === "stage_user_response") slot = held;
      return cmd === "get_staged_response" ? slot : cmd.endsWith("_search") ? [] : null;
    });
    const { result } = renderHook(() => useSessionComposer("s-one", []), { wrapper });
    await act(async () => {
      await result.current.inputProps.onStage("later");
    });
    await waitFor(() => expect(result.current.inputProps.staged).toBe(true));
    expect(mockInvoke).toHaveBeenCalledWith("stage_user_response", {
      sessionId: "s-one",
      text: "later",
      picks: [],
      // Written only while nothing else is staged.
      read: { held: null },
    });
    await act(async () => {
      await result.current.inputProps.onUnstage();
    });
    // Taken back only while it still stands as it was read.
    expect(mockInvoke).toHaveBeenCalledWith("unstage_user_response", { sessionId: "s-one", read: { held } });
  });

  // The radio beside a session's page stages in the same slot (`useStaged`).
  describe("beside a card of the same session in the radio", () => {
    let slot: StagedResponseView | null;
    const pick = (choice_id: string, picked = "Yes") => ({ choice_id, picked });
    const settled = () => act(() => new Promise((r) => setTimeout(r, 60)));
    const both = async () => {
      mockInvoke.mockImplementation(async (cmd: string, args?: unknown) => {
        const { text, picks, read } = args as StagedResponseView & { read?: StagedRead };
        if (cmd === "session_doc_search" || cmd === "cl_index_search") return [];
        const change = cmd === "stage_user_response" || cmd === "unstage_user_response";
        // Every call takes a while, and the backend compares as it writes.
        await new Promise((r) => setTimeout(r, 3));
        if (cmd === "get_staged_response") return slot;
        if (!change) return null;
        if (read && JSON.stringify(read.held) !== JSON.stringify(slot)) throw new Error("what is staged has changed");
        if (cmd === "stage_user_response" && !text.trim() && picks.length === 0) throw new Error("nothing to stage");
        slot = cmd === "unstage_user_response" ? null : { text, picks };
        return null;
      });
      const { result } = renderHook(
        () => ({ page: useSessionComposer("s-one", [row("c-1", "question"), row("c-2", "question")]), radio: useStaged("s-one") }),
        { wrapper },
      );
      await waitFor(() => expect(result.current.radio.known).toBe(true));
      return result;
    };
    const tray = (choice: string, held = false) => useTrayStaging.getState().stage("s-one", choice, "No", held);

    it.each([
      ["card answered", ["read", "write", "read", "write"]],
      ["slot gone", ["read", "write", "read"]],
      ["three refusals", ["read", "write", "read", "write", "read", "write"]],
    ] as const)(
      "re-reads a refused change before leaving its turn (%s)", async (scenario, attempts) => {
        const first = { id: "before", text: "later", picks: [pick("c-1"), pick("c-2")] };
        const next = { id: "after", text: "later", picks: [pick("c-2")] };
        slot = first;
        for (const p of first.picks) useTrayStaging.getState().stage("s-one", p.choice_id, p.picked);
        const at = await both();
        await waitFor(() => expect(at.current.page.stagedResp).toEqual(first));
        const backend = mockInvoke.getMockImplementation()!;
        const calls: string[] = [];
        mockInvoke.mockImplementation(async (cmd, args) => {
          if (cmd === "get_staged_response") calls.push("read");
          if (cmd === "stage_user_response") {
            calls.push("write");
            if (scenario === "three refusals") throw new Error("write refused");
            if (slot === first) slot = scenario === "slot gone" ? null : next;
          }
          return backend(cmd, args);
        });
        // The new answer may join only for this press. The tray still has c-1.
        act(() => tray("c-2", true));
        await act(async () => {
          await inTurn("s-one", async () => { calls.push("next turn"); });
        });
        expect(calls).toEqual([...attempts, "next turn", "read"]); // final refetch
        if (scenario === "card answered") {
          expect(slot).toEqual({ text: "later", picks: [pick("c-2", "No")] });
          expect(useTrayStaging.getState().held["s-one"]).toEqual([]);
        } else {
          expect(slot).toEqual(scenario === "slot gone" ? null : first);
          expect(useTrayStaging.getState().held["s-one"]).toEqual(["c-2"]);
        }
      },
    );

    it.each([false, true])("keeps the answer that is on its way there when one is picked here (only you: %s)", async (held) => {
      slot = { text: "later", picks: [] };
      const at = await both();
      // After each write: a delivery can come at any of them.
      const seen: unknown[] = [];
      const answer = mockInvoke.getMockImplementation()!;
      mockInvoke.mockImplementation(async (cmd, args) => {
        const out = await answer(cmd, args);
        if (cmd === "stage_user_response") seen.push(slot!.picks.map((p) => p.choice_id));
        return out;
      });
      await act(async () => {
        const there = at.current.radio.stage("", [pick("c-2")]);
        tray("c-1", held);
        await there;
      });
      await settled();
      expect(seen).toEqual([["c-2"], ["c-2", "c-1"]]);
      expect(slot).toEqual({ text: "later", picks: [pick("c-2"), pick("c-1", "No")] });
    });

    it("does not put back the answer that is taken back there", async () => {
      slot = { text: "later", picks: [] };
      const at = await both();
      const answer = mockInvoke.getMockImplementation()!;
      mockInvoke.mockImplementation(async (cmd, args) => {
        const out = await answer(cmd, args);
        if (cmd === "stage_user_response" && slot?.picks.length === 1 && slot.picks[0].choice_id === "c-2") {
          slot.id = "assigned";
        }
        return out;
      });
      await act(() => at.current.radio.stage("", [pick("c-2")]));
      await waitFor(() => expect(at.current.radio.staged?.id).toBe("assigned"));
      await settled();
      await act(async () => {
        const there = at.current.radio.takeBack("c-2");
        tray("c-1");
        await there;
      });
      await settled();
      expect(mockInvoke.mock.calls.filter(([c]) => c === "stage_user_response").map(([, a]) => (a as StagedResponseView).picks)).toEqual([
        [pick("c-2")],
        [],
        [pick("c-1", "No")],
      ]);
      expect(slot).toEqual({ text: "later", picks: [pick("c-1", "No")] });
    });

    it("takes a pick undone here out, and leaves the other", async () => {
      slot = { text: "later", picks: [] };
      const at = await both();
      await act(() => at.current.radio.stage("", [pick("c-2")]));
      act(() => tray("c-1"));
      await settled();
      act(() => useTrayStaging.getState().unstage("s-one", "c-1"));
      await settled();
      expect(slot).toEqual({ text: "later", picks: [pick("c-2")] });
    });

    it("leaves nothing staged when the last answer of a response without a message is undone here", async () => {
      slot = { text: "", picks: [pick("c-1", "No")] };
      tray("c-1");
      const at = await both();
      await waitFor(() => expect(at.current.page.inputProps.staged).toBe(true));
      act(() => useTrayStaging.getState().unstage("s-one", "c-1"));
      await settled();
      expect(slot).toBeNull();
      expect(at.current.page.inputProps.staged).toBe(false);
      expect(mockInvoke).toHaveBeenCalledWith("unstage_user_response", {
        sessionId: "s-one",
        read: { held: { text: "", picks: [pick("c-1", "No")] } },
      });
    });

    it("stages a message with the answer that came there first, and replaces no message", async () => {
      slot = null;
      const at = await both();
      await act(async () => {
        await Promise.all([at.current.radio.stage("", [pick("c-2")]), at.current.page.inputProps.onStage("later")]);
      });
      expect(slot).toEqual({ text: "later", picks: [pick("c-2")] });
      await expect(act(async () => at.current.page.inputProps.onStage("another"))).rejects.toThrow("a message is staged already");
      expect(slot).toEqual({ text: "later", picks: [pick("c-2")] });
    });

    const store = () => {
      const { staged, held } = useTrayStaging.getState();
      return { staged: staged["s-one"] ?? {}, held: held["s-one"] ?? [] };
    };
    /** What was staged goes out: the slot empties, and the store hears of it. */
    const deliver = () => {
      slot = null;
      useTrayStaging.getState().clear("s-one");
    };

    it("holds a pick for the user alone until Stage is taken, also past the delivery of an older response", async () => {
      slot = null;
      const at = await both();
      act(() => tray("c-1", true));
      // Staged from elsewhere since: Stage is refused, and that one goes out while Stage waits.
      slot = { text: "older", picks: [] };
      await act(async () => {
        const there = at.current.page.inputProps.onStage("later");
        const refused = expect(there).rejects.toThrow("staged already");
        useTrayStaging.getState().clear("s-one");
        await refused;
      });
      expect(store()).toEqual({ staged: { "c-1": "No" }, held: ["c-1"] });
      deliver();
      await act(() => at.current.page.inputProps.onStage("later"));
      expect(slot).toEqual({ text: "later", picks: [pick("c-1", "No")] });
      expect(store().held).toEqual([]);
    });

    it("holds the answer that a pick for the user alone was changed to while Stage was on its way", async () => {
      slot = null;
      const at = await both();
      act(() => tray("c-1", true));
      await act(async () => {
        const there = at.current.page.inputProps.onStage("later");
        useTrayStaging.getState().stage("s-one", "c-1", "Yes", true);
        await there;
      });
      expect(store()).toEqual({ staged: { "c-1": "Yes" }, held: ["c-1"] });
    });

    it.each([
      ["and nothing since", null],
      ["and another since", { text: "and this", picks: [] }],
    ])("neither keeps nor drafts a message that was delivered, %s", async (_, since) => {
      slot = { text: "later", picks: [] };
      const key = "bothq:draft:s-one";
      localStorage.removeItem(key);
      await both();
      const Page = () => createElement(ChatInput, { ...useSessionComposer("s-one", []).inputProps, activity: "busy" });
      const page = render(createElement(Page), { wrapper });
      await waitFor(() => expect(page.getByRole("textbox")).toHaveValue("later"));
      slot = since;
      fireEvent.click(page.getByRole("button", { name: "Staged" }));
      expect(await page.findByRole("alert")).toBeInTheDocument();
      await settled();
      // The one staged since still waits, and the box shows it, not to be edited.
      expect(slot).toEqual(since);
      const box = page.getByRole("textbox") as HTMLTextAreaElement;
      expect([box.value, box.readOnly]).toEqual(since ? [since.text, true] : ["", false]);
      expect(page.getByRole("alert")).toBeInTheDocument();
      expect(localStorage.getItem(key)).toBeNull();
    });

    it.each([
      ["other answers alone", "", [pick("c-1")], [pick("c-2")]],
      ["another answer to the same card", "", [pick("c-1")], [pick("c-1", "No")]],
      ["the same words with other answers", "later", [pick("c-1")], [pick("c-2")]],
    ])("takes back only what it shows, not %s staged since", async (_, text, shown, since) => {
      slot = { text, picks: shown };
      const at = await both();
      const takeBack = () => act(() => at.current.page.inputProps.onUnstage());
      slot = { text, picks: since };
      await expect(takeBack()).rejects.toThrow("what is staged has changed");
      expect(slot).toEqual({ text, picks: since });
      // It shows them now.
      await settled();
      await takeBack();
      expect(slot).toBeNull();
    });

    it("takes everything back after a change that is on its way, once it is shown", async () => {
      slot = { text: "later", picks: [] };
      const at = await both();
      await act(async () => {
        const there = at.current.radio.stage("", [pick("c-2")]);
        await expect(at.current.page.inputProps.onUnstage()).rejects.toThrow("what is staged has changed");
        await there;
      });
      expect(slot).toEqual({ text: "later", picks: [pick("c-2")] });
      await settled();
      await act(() => at.current.page.inputProps.onUnstage());
      expect(slot).toBeNull();
    });
  });
});

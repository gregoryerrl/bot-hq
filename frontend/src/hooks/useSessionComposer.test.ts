import { createElement, type ReactNode } from "react";
import { act, renderHook, waitFor } from "@testing-library/react";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { useSessionComposer } from "./useSessionComposer";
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
  useTrayStaging.setState({ staged: {} });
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
    const { result } = renderHook(() => useSessionComposer("s-one", []), { wrapper });
    await act(async () => {
      await result.current.inputProps.onStage("later");
    });
    expect(mockInvoke).toHaveBeenCalledWith("stage_user_response", {
      sessionId: "s-one",
      text: "later",
      picks: [],
    });
    await act(async () => {
      await result.current.inputProps.onUnstage();
    });
    expect(mockInvoke).toHaveBeenCalledWith("unstage_user_response", { sessionId: "s-one" });
  });
});

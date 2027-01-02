import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { act, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { MemoryRouter } from "react-router-dom";
import { beforeEach, expect, it, vi } from "vitest";
import { invoke } from "@tauri-apps/api/core";
import { stationDraft, useRelayDrafts } from "../stores/relayDrafts";
import { MessageBox } from "./MessageBox";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn() }));
vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn(async () => () => {}) }));

const mockInvoke = vi.mocked(invoke);
const sends = () => mockInvoke.mock.calls.filter(([c]) => c === "broadcast_message" || c === "stage_user_response");
let slot: unknown;
/** What a send waits for. */
let sent: Promise<unknown>;

beforeEach(() => {
  useRelayDrafts.setState(useRelayDrafts.getInitialState());
  localStorage.clear();
  slot = null;
  sent = Promise.resolve(null);
  mockInvoke.mockReset();
  mockInvoke.mockImplementation(async (command) =>
    command === "get_staged_response" ? slot : command === "broadcast_message" ? sent : null,
  );
});

function box(sessionId: string, stopped: string | null = null) {
  return (
    <MessageBox key={sessionId} sessionId={sessionId} whose="This Driver" label="Message" sendLabel="Send" placeholder="Say…"
      effect={null} stopped={stopped} />
  );
}
function show(first: React.ReactNode) {
  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  const wrap = (el: React.ReactNode) => (
    <QueryClientProvider client={client}>
      <MemoryRouter>{el}</MemoryRouter>
    </QueryClientProvider>
  );
  const { rerender } = render(wrap(first));
  return (el: React.ReactNode) => rerender(wrap(el));
}
const field = () => screen.getByLabelText("Message");

it("tells a send that failed while another session was shown, at its own session alone", async () => {
  let fail = (_: unknown) => {};
  sent = new Promise((_, reject) => (fail = reject));
  const go = show(box("s-a"));
  await waitFor(() => expect(screen.getByRole("button", { name: /Send/ })).toBeInTheDocument());
  fireEvent.change(field(), { target: { value: "first" } });
  await waitFor(() => expect(screen.getByRole("button", { name: /Send/ })).toBeEnabled());
  fireEvent.click(screen.getByRole("button", { name: /Send/ }));
  go(box("s-b"));
  await act(async () => fail({ kind: "DbError", message: "no answer" }));
  expect(screen.queryByRole("alert")).toBeNull();
  expect(field()).toHaveValue("");
  go(box("s-a"));
  expect(screen.getByRole("alert")).toHaveTextContent("Not sent: no answer");
  expect(field()).toHaveValue("first");
  expect(sends()).toHaveLength(1);
});

it("sends, stages and takes back nothing once it is stopped, and keeps what was typed to be read", async () => {
  useRelayDrafts.setState({ drafts: new Map([[stationDraft("s-a"), { text: "half a thought" }]]) });
  slot = { id: 1, text: "staged before", picks: [] };
  show(box("s-a", "Another Driver took its place."));
  expect(await screen.findByText("staged before")).toBeInTheDocument();
  expect(field()).toHaveValue("half a thought");
  expect(field()).toHaveAttribute("readonly");
  expect(screen.queryByRole("button", { name: /Send|Stage|Take it back/ })).toBeNull();
  expect(screen.getByText("Another Driver took its place.")).toBeInTheDocument();
  slot = null;
  fireEvent.keyDown(field(), { key: "Enter" });
  fireEvent.submit(field().closest("form")!);
  await act(async () => {});
  expect(sends()).toHaveLength(0);
});

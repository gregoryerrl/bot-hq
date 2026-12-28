import { StrictMode } from "react";
import { act, renderHook, waitFor } from "@testing-library/react";
import { beforeEach, expect, it, vi } from "vitest";
import { invoke } from "@tauri-apps/api/core";
import { useSessionDocument } from "./useSessionDocuments";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn() }));
const call = vi.mocked(invoke);
const doc = {
  session_id: "sample", slug: "draft", id: 1, updated_at: "first", created_at: "first",
  phase: null, kind: null, body: "one",
};
const first = { id: doc.id, updated_at: doc.updated_at, bytes: 3 };
const second = { ...first, updated_at: "second" };
const mount = (initialProps = first) => renderHook(
  (revision) => useSessionDocument(doc.session_id, doc.slug, revision),
  { initialProps, wrapper: StrictMode },
);
beforeEach(() => call.mockReset());

it("accepts a newer whole row, skips catch-up, reads changed bytes and reopens a collision", async () => {
  const ahead = { ...doc, id: 2, updated_at: "second", body: "猫" };
  call.mockResolvedValueOnce(ahead).mockResolvedValueOnce({ ...ahead, body: "four" })
    .mockResolvedValueOnce({ ...ahead, body: "five" });
  const pane = mount();
  await waitFor(() => expect(pane.result.current.doc).toBe(ahead));
  expect(call).toHaveBeenCalledWith("session_doc_read", { sessionId: doc.session_id, slug: doc.slug });
  pane.rerender({ ...first });
  pane.rerender({ ...second, id: 2 });
  await act(async () => {});
  expect(call).toHaveBeenCalledTimes(1);
  const larger = { ...second, id: 2, bytes: 4 };
  pane.rerender(larger);
  await waitFor(() => expect(pane.result.current.doc?.body).toBe("four"));
  pane.rerender({ ...larger });
  await act(async () => {});
  expect(call).toHaveBeenCalledTimes(2);
  pane.unmount();
  const reopened = mount(larger);
  await waitFor(() => expect(reopened.result.current.doc?.body).toBe("five"));
});

it("keeps the shown text while reading, discards late replies and reacts to id alone", async () => {
  let finish!: (row: unknown) => void;
  call.mockResolvedValueOnce(doc).mockReturnValueOnce(new Promise((resolve) => { finish = resolve; }))
    .mockResolvedValueOnce({ ...doc, id: 2, updated_at: "second", body: "new" });
  const pane = mount();
  await waitFor(() => expect(pane.result.current.doc).toBe(doc));
  pane.rerender(second);
  await waitFor(() => expect(call).toHaveBeenCalledTimes(2));
  expect(pane.result.current.doc).toBe(doc);
  pane.rerender({ ...second, id: 2 });
  await waitFor(() => expect(pane.result.current.doc?.body).toBe("new"));
  await act(async () => finish({ ...doc, updated_at: "second", body: "old" }));
  expect(pane.result.current.doc?.body).toBe("new");
  expect(call).toHaveBeenCalledTimes(3);
});

it("retains text on refresh failure, retries and isolates session and slug switches", async () => {
  call.mockResolvedValueOnce(doc).mockRejectedValueOnce({ message: "busy" })
    .mockResolvedValueOnce({ ...doc, updated_at: "second" }).mockResolvedValueOnce(doc)
    .mockResolvedValueOnce({ ...doc, session_id: "other" })
    .mockResolvedValueOnce(null).mockRejectedValueOnce({ message: "oldest kept is draft@2" });
  const pane = renderHook(({ session, name, revision }) => useSessionDocument(session, name, revision),
    { initialProps: { session: "sample", name: "draft", revision: first } });
  await waitFor(() => expect(pane.result.current.doc).toBe(doc));
  pane.rerender({ session: "sample", name: "draft", revision: second });
  await waitFor(() => expect(pane.result.current.error).toBe("busy"));
  expect(pane.result.current.doc).toBe(doc);
  act(() => pane.result.current.retry());
  await waitFor(() => expect(pane.result.current.doc?.updated_at).toBe("second"));
  pane.rerender({ session: "other", name: "draft", revision: second });
  expect(pane.result.current.doc).toBeUndefined();
  await waitFor(() => expect(pane.result.current.error).toMatch(/unexpected/i));
  pane.rerender({ session: "other", name: "different", revision: second });
  await waitFor(() => expect(pane.result.current.error).toMatch(/unexpected/i));
  expect(pane.result.current.doc).toBeUndefined();
  pane.rerender({ session: "other", name: "missing", revision: second });
  await waitFor(() => expect(pane.result.current.error).toMatch(/not found/i));
  pane.rerender({ session: "other", name: "draft@1", revision: second });
  await waitFor(() => expect(pane.result.current.error).toMatch(/oldest kept/));
});

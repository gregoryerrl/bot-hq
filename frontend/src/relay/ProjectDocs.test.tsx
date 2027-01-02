import { act, fireEvent, waitFor, within } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";
import { be, calls, counts, fire, forYouDoc, go, mockInvoke, ready, renderRelay, view } from "./relayHarness";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn() }));
vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn() }));
vi.mock("@tauri-apps/plugin-notification", () => ({
  isPermissionGranted: vi.fn(async () => true),
  requestPermission: vi.fn(async () => "granted"),
  sendNotification: vi.fn(),
}));

describe("a project's documents", () => {
  it("offers to put back what was taken off where nothing else waits", async () => {
    be.cardless = true;
    be.takenDocs = ["s-1", "s-b"].map((session_id, id) => ({
      id, session_id, audit_id: id + 1, slug: session_id + "-draft", source_slug: "lead",
      source_session: "alpha", why: "sent", at: new Date().toISOString(), expires_at: new Date(Date.now() + 60000).toISOString(),
    }));
    renderRelay();
    await ready();
    go("Standing");
    fireEvent.click(await view().findByRole("link", { name: /^Documents/ }));
    fireEvent.click(await view().findByRole("button", { name: "Taken off · 1" }));
    expect(view().getByRole("button", { name: "Put it back: s-1-draft" })).toBeInTheDocument();
    expect(view().queryByText("s-b-draft")).toBeNull();
  });

  it("counts an open document beyond the first page of 200, and gives it its Done", async () => {
    be.forYou = Array.from({ length: 201 }, (_, i) => forYouDoc(i + 1, "s-1", `draft-${i + 1}`));
    const whole = mockInvoke.getMockImplementation()!;
    mockInvoke.mockImplementation(async (cmd, args) => {
      if (cmd !== "list_action_items") return whole(cmd, args);
      const later = !!(args as { before: unknown }).before;
      return { items: later ? be.forYou.slice(200) : be.forYou.slice(0, 200), next: later ? null : { updated_at: "x", id: 1 }, open_count: 201, done_count: 0 };
    });
    renderRelay("/relay/projects/alpha/documents");
    await counts("Documents", 201);
    expect(await view().findByRole("button", { name: "Done: draft-201" })).toBeInTheDocument();
  });

  it("says in Standing that more of them are being read, and when they could not be", async () => {
    be.forYou = [forYouDoc(9, "s-1", "deploy-command")];
    renderRelay();
    await counts("Documents", 1);
    go("Standing");
    const row = await view().findByRole("button", { name: /Listed in Documents; the newest is deploy-command\.$/ });
    let answer = () => {};
    be.forYouNext = new Promise<void>((done) => (answer = done));
    be.forYouMore = true;
    act(() => fire("session:doc_changed", { session_id: "s-1", slug: "deploy-command" }));
    await waitFor(() => expect(row).toHaveTextContent(/More of them are being read\.$/));
    await act(async () => answer());
    await waitFor(() => expect(row).toHaveTextContent(/More of them could not be read\.$/));
  });

  it("counts the documents for the user in Yours, says how many they are, and reads them in place", async () => {
    be.forYou = [forYouDoc(9, "s-1", "deploy-command"), forYouDoc(8, "s-drv", "a-draft"), forYouDoc(7, "s-b", "a-note")];
    const router = renderRelay();
    await ready();
    go("Documents");
    await counts("Documents", 2);
    expect(view().getByRole("link", { name: /^Documents/ })).toHaveAttribute("aria-current", "page");
    expect(view().queryByText("a-note")).toBeNull();
    // Standing says the parts of its count, and has one row that leads here.
    go("Standing");
    const mine = within(view().getByRole("region", { name: "Your move" }));
    expect(mine.getByRole("heading", { name: "Your move · 4" })).toBeInTheDocument();
    expect(mine.getByText("2 open cards · 2 documents for you")).toBeInTheDocument();
    expect(mine.queryByRole("button", { name: /a-draft/ })).toBeNull();
    fireEvent.click(mine.getByRole("button", { name: /^2 documents for you\s*Listed in Documents; the newest is deploy-command\.$/ }));
    expect(view().getByRole("link", { name: /^Documents/ })).toHaveAttribute("aria-current", "page");
    fireEvent.click(await view().findByRole("button", { name: /^deploy-command/ }));
    const open = () => within(view().getByRole("region", { name: "deploy-command" }));
    expect(await open().findByText("the whole of deploy-command")).toBeInTheDocument();
    // Written again while it is read: said, and put in its place on a click.
    be.forYou = be.forYou.map((d) => (d.id === 9 ? { ...d, updated_at: "2026-12-21T13:00:00Z", body: "another text" } : d));
    act(() => fire("session:doc_changed", { session_id: "s-1", slug: "deploy-command" }));
    const again = await view().findByRole("button", { name: "Read it again" });
    expect(open().getByText("the whole of deploy-command")).toBeInTheDocument();
    // Nobody has seen the new one here: Done is of what the page shows.
    const done = (slug: string) => view().getByRole("button", { name: `Done: ${slug}` });
    expect(done("deploy-command")).toBeDisabled();
    expect(done("a-draft")).toBeEnabled();
    expect(open().getByRole("status")).toHaveTextContent("Done waits until you have read it again.");
    fireEvent.click(again);
    expect(await open().findByText("another text")).toBeInTheDocument();
    expect(view().queryByRole("button", { name: "Read it again" })).toBeNull();
    expect(done("deploy-command")).toBeEnabled();
    // Done takes it off the list and the count, and is taken back there.
    fireEvent.click(view().getByRole("button", { name: "Done: deploy-command" }));
    await counts("Documents", 1);
    expect(view().getByText(/is marked done\./)).toBeInTheDocument();
    fireEvent.click(view().getByRole("button", { name: "Not done" }));
    await counts("Documents", 2);
    expect(calls("set_action_item_done").map(([, a]) => a)).toEqual([
      { id: 9, done: true, read: "2026-12-21T13:00:00Z" },
      { id: 9, done: false },
    ]);
    // One of another project's stands in that one.
    await act(() => router.navigate("/relay/projects/beta/documents"));
    expect(await view().findByRole("button", { name: /^a-note/ })).toBeInTheDocument();
    expect(view().queryByRole("button", { name: /^deploy-command/ })).toBeNull();
  });

  it("says with Done which revision was read: the open text's, or the row's", async () => {
    be.forYou = [forYouDoc(9, "s-1", "deploy-command"), forYouDoc(8, "s-1", "a-draft")];
    renderRelay();
    await ready();
    go("Documents");
    const done = (slug: string) => view().getByRole("button", { name: `Done: ${slug}` });
    const asked = () => calls("set_action_item_done").map(([, a]) => a);
    // Both are written again, and the list has not heard of it.
    be.forYou = be.forYou.map((d) => ({ ...d, updated_at: "2026-12-21T13:00:00Z", body: `the new text of ${d.slug}` }));
    fireEvent.click(done("a-draft"));
    expect(await view().findByText("Could not mark a-draft: it was written again since you read it")).toBeInTheDocument();
    expect(asked()).toEqual([{ id: 8, done: true, read: "2026-12-21T12:00:00Z" }]);
    // A text newer than the list that stands beside it.
    await waitFor(() => expect(done("deploy-command")).toBeEnabled());
    be.forYou = be.forYou.map((d) => (d.id === 9 ? { ...d, updated_at: "2026-12-21T14:00:00Z", body: "the newest" } : d));
    fireEvent.click(view().getByRole("button", { name: /^deploy-command/ }));
    expect(await view().findByText("the newest")).toBeInTheDocument();
    fireEvent.click(done("deploy-command"));
    await counts("Documents", 1);
    expect(asked()[1]).toEqual({ id: 9, done: true, read: "2026-12-21T14:00:00Z" });
  });

  /** Moves the mouse further than a hand that only clicks. */
  let mouseAt = 100;
  const moveMouse = () => {
    fireEvent.mouseMove(window, { clientX: 300, clientY: (mouseAt += 50) });
    fireEvent.mouseMove(window, { clientX: 300, clientY: (mouseAt += 50) });
  };
  const click = (el: HTMLElement, detail = 1) => fireEvent.click(el, { detail, clientX: 300, clientY: mouseAt });
  /** What a click of the mouse sets off after itself has run. */
  const settled = () => act(() => new Promise((r) => setTimeout(r)));

  it("marks no document done by a mouse that stood still while a row opened, closed or went", async () => {
    be.forYou = [forYouDoc(9, "s-1", "deploy-command"), forYouDoc(8, "s-1", "a-draft"), forYouDoc(7, "s-1", "a-note")];
    renderRelay();
    await ready();
    go("Documents");
    const doneOf = (slug: string) => view().getByRole("button", { name: `Done: ${slug}` });
    const marked = () => calls("set_action_item_done").map(([, a]) => (a as { id: number }).id);
    moveMouse();
    // Opening one closes the other, and the rows go up under the mouse.
    click(view().getByRole("button", { name: /^deploy-command/ }));
    await settled();
    // It looks as if it waits, before it is clicked.
    expect(doneOf("a-draft")).toHaveClass("rl-unaimed");
    click(doneOf("a-draft"));
    expect(view().getByText("Move the mouse first")).toBeInTheDocument();
    expect(marked()).toEqual([]);
    // A row itself opens at any click.
    click(view().getByRole("button", { name: /^a-draft/ }));
    expect(await view().findByText("the whole of a-draft")).toBeInTheDocument();
    moveMouse();
    expect(view().queryByText("Move the mouse first")).toBeNull();
    expect(doneOf("a-draft")).not.toHaveClass("rl-unaimed");
    click(doneOf("a-draft"));
    await waitFor(() => expect(marked()).toEqual([8]));
    // Its row is gone, and the next one's Done stands in its place.
    await counts("Documents", 2);
    await waitFor(() => expect(doneOf("a-note")).toBeEnabled());
    click(doneOf("a-note"));
    expect(marked()).toEqual([8]);
    // The keyboard's click is on what holds the focus.
    click(doneOf("a-note"), 0);
    await waitFor(() => expect(marked()).toEqual([8, 7]));
  });

  it("marks no document done by a mouse that stood still while a line came that not all could be read", async () => {
    be.forYou = [forYouDoc(9, "s-1", "deploy-command")];
    renderRelay("/relay/projects/alpha/documents");
    const done = await view().findByRole("button", { name: "Done: deploy-command" });
    moveMouse();
    be.forYouMore = true;
    act(() => fire("session:doc_changed", { session_id: "s-1", slug: "deploy-command" }));
    expect(await view().findByText("The documents for you could not all be read.")).toBeInTheDocument();
    click(done);
    expect(view().getByText("Move the mouse first")).toBeInTheDocument();
    expect(calls("set_action_item_done")).toHaveLength(0);
  });

  it("marks no document done by a mouse that stood still while another one's text came, or its rewrite was told", async () => {
    let come = () => {};
    be.docRead = new Promise((done) => (come = done));
    be.forYou = [forYouDoc(9, "s-1", "deploy-command"), forYouDoc(8, "s-1", "a-draft")];
    renderRelay();
    await ready();
    go("Documents");
    const done = () => view().getByRole("button", { name: "Done: a-draft" });
    click(view().getByRole("button", { name: /^deploy-command/ }));
    await settled();
    moveMouse();
    expect(done()).not.toHaveClass("rl-unaimed");
    // Open, with no text yet: nobody can have read it.
    const its = () => view().getByRole("button", { name: "Done: deploy-command" });
    expect(its()).toBeDisabled();
    come();
    expect(await view().findByText("the whole of deploy-command")).toBeInTheDocument();
    expect(its()).toBeEnabled();
    click(done());
    expect(calls("set_action_item_done")).toEqual([]);
    moveMouse();
    be.forYou = [{ ...forYouDoc(9, "s-1", "deploy-command"), updated_at: "2026-12-21T23:00:00Z" }, be.forYou[1]!];
    act(() => fire("session:doc_changed", { session_id: "s-1", slug: "deploy-command" }));
    await view().findByRole("button", { name: "Read it again" });
    click(done());
    expect(calls("set_action_item_done")).toEqual([]);
    moveMouse();
    click(done());
    await waitFor(() => expect(calls("set_action_item_done")).toHaveLength(1));
  });

  it("shows a document that opens from its row on, once its text stands there", async () => {
    be.forYou = [forYouDoc(9, "s-1", "deploy-command"), forYouDoc(8, "s-1", "a-draft")];
    // The second row stands 900 px down; there is nothing to scroll to it by
    // before the text under it is drawn.
    const box = vi.spyOn(HTMLElement.prototype, "getBoundingClientRect").mockImplementation(function (this: HTMLElement) {
      const pane = this.closest(".rl-rscroll");
      const at = [...(pane?.querySelectorAll(".rl-foryou > li") ?? [])].indexOf(this);
      return { top: at < 0 ? 100 : 100 + 900 * at - (pane?.scrollTop ?? 0) } as DOMRect;
    });
    const top = Object.getOwnPropertyDescriptor(Element.prototype, "scrollTop")!;
    const seen = vi.spyOn(HTMLElement.prototype, "scrollTop", "set").mockImplementation(function (this: HTMLElement, y: number) {
      if (this.textContent!.includes("Reading the document…")) return;
      top.set!.call(this, y);
    });
    try {
      renderRelay();
      await ready();
      go("Documents");
      fireEvent.click(await view().findByRole("button", { name: /^a-draft/ }));
      const text = await view().findByText("the whole of a-draft");
      expect(text.closest(".rl-rscroll")!.scrollTop).toBe(900);
    } finally {
      seen.mockRestore();
      box.mockRestore();
    }
  });
});

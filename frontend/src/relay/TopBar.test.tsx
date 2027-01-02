import { act, fireEvent, screen, waitFor, within } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";
import { be, fire, forYouDoc, mockInvoke, renderRelay, session } from "./relayHarness";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn() }));
vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn() }));
vi.mock("@tauri-apps/plugin-notification", () => ({
  isPermissionGranted: vi.fn(async () => true),
  requestPermission: vi.fn(async () => "granted"),
  sendNotification: vi.fn(),
}));

const top = () => within(document.querySelector<HTMLElement>(".rl-top")!);

describe("the top bar", () => {
  it("holds only what is over every project, the same on a project's page", async () => {
    renderRelay("/relay/projects/alpha/queue");
    const names = [...document.querySelectorAll(".rl-top nav a, .rl-top button")].map((el) => el.textContent?.replace(/^Waiting for you.*/, "Waiting for you"));
    expect(names).toEqual(["bot-hq", "Desk", "Waiting for you", "Day", "Records", "Settings", "More"]);
    await waitFor(() => expect(top().getByRole("link", { name: "Waiting for you: 2 cards" })).toBeInTheDocument());
  });

  it("says what waits over every project by its kinds, never as one sum, and opens the Desk kept to it", async () => {
    be.forYou = [forYouDoc(9, "s-b", "a-note")];
    const router = renderRelay("/relay/day");
    const link = await top().findByRole("link", { name: "Waiting for you: 2 cards · 1 document" });
    expect(link).not.toHaveAttribute("aria-current");
    fireEvent.click(link);
    expect(router.state.location).toMatchObject({ pathname: "/relay", search: "?show=waiting" });
    expect(top().getByRole("link", { name: /^Waiting for you/ })).toHaveAttribute("aria-current", "page");
    expect(top().getByRole("link", { name: "Desk" })).not.toHaveAttribute("aria-current");
    be.pending = [];
    be.forYou = [];
    act(() => fire("session:resync", {}));
    expect(await top().findByRole("link", { name: "Waiting for you: nothing" })).toHaveTextContent(/^Waiting for you$/);
  });

  it("calls a count short when a read behind it gave no answer, and never nothing", async () => {
    const others = mockInvoke.getMockImplementation()!;
    mockInvoke.mockImplementation(async (cmd, args) => {
      if (cmd === "list_pending_tray") throw { kind: "DbError", message: "unreadable" };
      return others(cmd, args);
    });
    renderRelay("/relay/day");
    expect(top().getByRole("link", { name: "Waiting for you: reading…" })).toBeInTheDocument();
    expect(await top().findByRole("link", { name: "Waiting for you: not fully read" }, { timeout: 4000 })).toBeInTheDocument();
  });

  it("never says nothing while the project of a new session is being read", async () => {
    be.cardless = true;
    renderRelay("/relay/day");
    expect(await top().findByRole("link", { name: "Waiting for you: nothing" })).toBeInTheDocument();
    be.created = [session("s-new", "just begun", "x")];
    be.projectOfNew = new Promise(() => {});
    act(() => fire("session:list_changed", {}));
    expect(await top().findByRole("link", { name: "Waiting for you: reading…" })).toBeInTheDocument();
  });

  it("keeps the rest under More, which a page it opens, a step elsewhere and Escape close", async () => {
    const router = renderRelay("/relay/day");
    const more = top().getByRole("button", { name: "More" });
    const list = () => screen.queryByRole("group", { name: "More" });
    fireEvent.click(more);
    const links = within(list()!).getAllByRole("link").map((a) => [a.textContent, a.getAttribute("href")]);
    expect(links).toEqual([
      ["Every session", "/relay/classic"],
      ["Planner", "/relay/classic/projects"],
      ["The whole Library", "/relay/classic/cl"],
      ["Plugins", "/relay/classic/plugins"],
    ]);
    fireEvent.keyDown(within(list()!).getByRole("button", { name: "Calm motion" }), { key: "Escape" });
    expect(list()).toBeNull();
    expect(more).toHaveFocus();
    fireEvent.click(more);
    fireEvent.pointerDown(document.body);
    expect(list()).toBeNull();
    fireEvent.click(more);
    fireEvent.click(within(list()!).getByRole("link", { name: "Plugins" }));
    await waitFor(() => expect(router.state.location.pathname).not.toBe("/relay/day"));
    expect(list()).toBeNull();
    fireEvent.click(more);
    fireEvent.click(within(list()!).getByRole("button", { name: "Keyboard map" }));
    expect(list()).toBeNull();
    const map = await screen.findByRole("dialog", { name: "Keyboard map" });
    // The scope of a key that has one is said there.
    expect(map).toHaveTextContent("This project's Queue; elsewhere the Desk, by open cards");
    expect(map).toHaveTextContent("Find in record, over every project");
  });
});

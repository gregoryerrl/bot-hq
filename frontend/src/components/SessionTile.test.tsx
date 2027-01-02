import { render, screen } from "@testing-library/react";
import { describe, it, expect } from "vitest";
import { MemoryRouter } from "react-router-dom";
import { SessionTile } from "./SessionTile";
import type { SessionInfo } from "../lib/bindings";

const session: SessionInfo = {
  id: "s-abcd1234",
  title: "Refactor auth flow",
  driver_of: null,
  working_repo_path: null,
  base_repo_path: null,
  archived: false,
  created_at: "2026-05-26T18:00:00Z",
  closed_at: null,
  slot0_model_at_spawn: null,
  slot1_model_at_spawn: null,
  multi_participant: true,
  last_message: null,
  last_author: null,
  last_message_at: null,
};

const NONE = { questions: 0, approvals: 0, urgent: 0, halt: null, held: null, wakesAt: null };

function renderTile(props: Partial<React.ComponentProps<typeof SessionTile>> = {}) {
  return render(
    <MemoryRouter>
      <SessionTile session={session} {...props} />
    </MemoryRouter>,
  );
}

describe("SessionTile", () => {
  it("renders the title and a navigable role=link surface", () => {
    renderTile();
    const tile = screen.getByRole("link", { name: /refactor auth flow/i });
    expect(tile).toBeInTheDocument();
    expect(tile).toHaveAttribute("tabindex", "0");
    expect(screen.getByText(/Refactor auth flow/i)).toBeInTheDocument();
  });

  it("labels the age as time since opening", () => {
    const created_at = new Date(Date.now() - 26 * 86400000).toISOString();
    renderTile({ session: { ...session, created_at } });
    expect(screen.getByText("Opened 26 d ago")).toHaveAttribute("datetime", created_at);
  });

  it("shows the whole session id, as typed", () => {
    renderTile();
    expect(screen.getByText("s-abcd1234")).toBeInTheDocument();
  });

  it("renders the needs-you indicator when the session waits on the user", () => {
    renderTile({ needs: { ...NONE, questions: 1 } });
    expect(screen.getByTestId("needs-you")).toHaveTextContent("Needs you · 1 question");
  });

  it("hides the indicator when nothing is waiting", () => {
    renderTile();
    expect(screen.queryByTestId("needs-you")).not.toBeInTheDocument();
    renderTile({ needs: NONE });
    expect(screen.queryByTestId("needs-you")).not.toBeInTheDocument();
  });

  // The user, 2026-09-25: a gate and a halt showed nothing on the card.
  it("names an approval gate and a halt, each on its own", () => {
    renderTile({
      needs: { ...NONE, approvals: 1, halt: { reason: "First launch passed", declaredBy: "hands", driver: null } },
    });
    const pill = screen.getByTestId("needs-you");
    expect(pill).toHaveTextContent("Needs you · approval waiting · halted — your move");
    expect(pill).toHaveAttribute("title", "Halted by hands: First launch passed");
  });

  it("shows a hold muted, not as needs-you", () => {
    renderTile({ needs: { ...NONE, held: { reason: "until the review is in" } } });
    expect(screen.queryByTestId("needs-you")).not.toBeInTheDocument();
    expect(screen.getByTestId("held-at-rest")).toHaveTextContent("held at rest by its Driver");
  });

  it("shows a temporary halt's wake time muted, not as needs-you", () => {
    // Today's 14:05: a wake on another day names the day (feedback #53), and
    // the tile reads the real clock.
    const today = new Date();
    today.setHours(14, 5, 0, 0);
    renderTile({ needs: { ...NONE, wakesAt: today.toISOString() } });
    expect(screen.queryByTestId("needs-you")).not.toBeInTheDocument();
    expect(screen.getByTestId("wakes-at")).toHaveTextContent("wakes by itself at 14:05");
  });

  it("carries the phase-tinted hover border as a literal class Tailwind can emit", () => {
    // Round 10: the tint used to be built as `hover:${ring}` at the call site;
    // Tailwind's scanner emits only class strings it can see in source, so the
    // built form never reached the stylesheet and the hover tint was a no-op.
    // The literal must be on the element (the CSS build then has it too).
    renderTile({ phase: "apply" });
    const tile = screen.getByRole("link", { name: /refactor auth flow/i });
    expect(tile.className).toMatch(/hover:border-(primary|secondary|tertiary)\/60/);
    expect(tile.className).not.toMatch(/hover:\$\{/);
  });

  it("indicates pending input without an inline answer surface", () => {
    // The tile only INDICATES a count; the question + options live on the Tray tab.
    renderTile({ needs: { ...NONE, approvals: 1 } });
    expect(
      screen.queryByRole("button", { name: /^approve$/i }),
    ).not.toBeInTheDocument();
  });

  it("shows the question count in the indicator", () => {
    renderTile({ needs: { ...NONE, questions: 2 } });
    expect(screen.getByTestId("needs-you")).toHaveTextContent("2 questions");
  });

  // Feedback #52: an URGENT gate turns the tile red — border, bar and the
  // needs-you line — and names itself.
  it("turns red on an urgent gate", () => {
    renderTile({ needs: { ...NONE, approvals: 1, urgent: 1 } });
    const tile = screen.getByRole("link", { name: session.title });
    expect(tile.className).toMatch(/border-error/);
    expect(tile).toHaveAttribute("data-urgent", "true");
    expect(screen.getByTestId("needs-you")).toHaveTextContent("URGENT approval");
  });

  it("stays the ordinary needs-you colour on a plain gate", () => {
    renderTile({ needs: { ...NONE, approvals: 1 } });
    const tile = screen.getByRole("link", { name: session.title });
    expect(tile.className).not.toMatch(/border-error/);
    expect(tile).not.toHaveAttribute("data-urgent");
  });

  it("shows the first line of the latest message + author tag in Quickview", () => {
    // rc3 D10: `last_author` is a participant slug and is never shown — the
    // roster the dashboard loads turns it into ROLE · Model.
    renderTile({
      session: {
        ...session,
        last_message: "**Looking at** the `storage` layer now\nsecond line",
        last_author: "hands",
      },
      authorLabels: { hands: "HANDS · Claude Opus 5" },
    });
    expect(screen.getByText("HANDS · Claude Opus 5")).toBeInTheDocument();
    expect(screen.queryByText("hands")).toBeNull();
    expect(
      screen.getByText(/looking at the storage layer now/i),
    ).toBeInTheDocument();
    // Only the first line surfaces; trailing lines are dropped.
    expect(screen.queryByText(/second line/i)).not.toBeInTheDocument();
  });

  it("labels a user-authored latest message as You", () => {
    renderTile({
      session: {
        ...session,
        last_message: "Fix the login bug",
        last_author: "user",
      },
    });
    expect(screen.getByText("You")).toBeInTheDocument();
    expect(screen.getByText(/fix the login bug/i)).toBeInTheDocument();
  });

  it("falls back to a generic Quickview hint when there is no message", () => {
    renderTile({ phase: "investigate" });
    expect(
      screen.getByText(/open to view activity/i),
    ).toBeInTheDocument();
  });
});

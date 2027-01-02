import { describe, expect, it } from "vitest";
import { originOf } from "./BackLink";

describe("originOf", () => {
  it("names the top bar's pages, and none for what is opened from them", () => {
    const labels = (paths: string[]) => paths.map((p) => originOf(p)?.label ?? null);
    expect(labels(["/relay", "/relay/queue", "/relay/agents", "/relay/day", "/relay/records"])).toEqual([
      "Desk",
      "Queue",
      "Agents",
      "Day",
      "Records",
    ]);
    expect(labels(["/relay/classic", "/relay/classic/projects", "/relay/classic/cl", "/relay/classic/plugins"])).toEqual([
      "Sessions",
      "Planner",
      "Library",
      "Plugins",
    ]);
    expect(labels(["/relay/sessions/s-a", "/relay/tasks/p/1", "/relay/settings", "/relay/classic/settings"])).toEqual([
      null,
      null,
      null,
      null,
    ]);
    // A project's planner is the page itself, not the list of projects.
    expect(originOf("/relay/classic/projects/sample")).toEqual({ path: "/relay/classic/projects/sample", label: "Planner" });
  });

  it("goes back to the card or the view that was open", () => {
    expect(originOf("/relay/queue", "?card=c-2")).toEqual({ path: "/relay/queue?card=c-2", label: "Queue" });
    // A card opened beside Day is not opened again on the way back.
    expect(originOf("/relay/day", "?open=c-2")).toEqual({ path: "/relay/day", label: "Day" });
    expect(originOf("/relay/classic/projects/sample", "?view=x")?.path).toBe("/relay/classic/projects/sample?view=x");
    expect(originOf("/relay/projects/alpha/queue", "?card=c")).toEqual({ path: "/relay/projects/alpha/queue?card=c", label: "alpha" });
  });
});

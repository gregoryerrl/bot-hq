import { describe, expect, it } from "vitest";
import type { SessionPause } from "../lib/bindings";
import { formatShort } from "../lib/time";
import { pauseWords } from "./pauseWords";

const AT = "2026-12-21T09:00:00Z";
const NOW = Date.parse("2026-12-21T12:00:00Z");
const pause = (over: Partial<SessionPause> = {}) =>
  ({ paused_at: AT, paused_by: "user", controller_session: null, controller_slug: null, ...over }) as SessionPause;
const titleOf = (id: string) => (id === "s-drv" ? "The alpha Driver" : undefined);

describe("pauseWords", () => {
  it("says who took the Pause and since when, a Driver by its title", () => {
    const since = `since ${formatShort(AT, NOW)}`;
    expect(pauseWords(pause(), titleOf, NOW)).toBe(`paused by you ${since}`);
    const by = (controller_session: string | null) => pause({ paused_by: "controller", controller_session, controller_slug: "hands" });
    expect(pauseWords(by("s-drv"), titleOf, NOW)).toBe(`paused by the Driver “The alpha Driver” ${since}`);
    expect(pauseWords(by("s-gone"), titleOf, NOW)).toBe(`paused by the Driver “s-gone” ${since}`);
    expect(pauseWords(by(null), titleOf, NOW)).toBe(`paused by a Driver ${since}`);
  });

  it("says only that it is paused while no record is read", () => {
    expect(pauseWords(undefined, titleOf, NOW)).toBe("paused");
    expect(pauseWords(null, titleOf, NOW)).toBe("paused");
  });
});

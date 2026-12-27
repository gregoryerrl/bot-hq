import { render, screen } from "@testing-library/react";
import { describe, expect, it } from "vitest";
import { ContextMeter } from "./ContextMeter";

const meter = (usedTokens: number, compactsAt?: number | null) => {
  const { unmount } = render(
    <ContextMeter context={{ usedTokens, contextWindow: 1_000_000, compactsAt }} name="HANDS" />,
  );
  const badge = screen.getByLabelText(/^HANDS context/);
  const shown = { text: badge.textContent, title: badge.title, colour: badge.className };
  unmount();
  return shown;
};

describe("ContextMeter", () => {
  it("shows how far the context is on the way to its compaction, with both numbers", () => {
    const full = meter(360_000, 367_000);
    expect(full.text).toBe("98%");
    expect(full.title).toContain("360K of the 367K tokens at which its context is compacted (98%)");
    expect(full.title).toContain("in a window of 1.0M");
    expect(full.colour).toContain("text-error");
    // 70 % and 90 % of the way there, not of the million.
    expect(meter(250_000, 367_000).colour).not.toContain("text-warning");
    expect(meter(260_000, 367_000).colour).toContain("text-warning");
    // Past the point a turn may still end: never more than full.
    expect(meter(400_000, 367_000).text).toBe("100%");
  });

  it("draws a participant that reports no point as before", () => {
    for (const none of [undefined, null, 0]) {
      const plain = meter(360_000, none);
      expect(plain.text).toBe("36%");
      expect(plain.title).toContain("360K of 1.0M context used (36%)");
      expect(plain.title).not.toContain("compacted");
    }
  });
});

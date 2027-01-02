import { describe, expect, it } from "vitest";
import { SPRITE_HEIGHT, SPRITE_WIDTH, spriteShapes } from "./pixelArt";

describe("the sprites", () => {
  it("draw inside their 16 × 17 cells", () => {
    for (const s of spriteShapes(0)) {
      for (const m of s.d.matchAll(/M(\d+) (\d+)/g)) {
        expect(Number(m[1])).toBeLessThan(SPRITE_WIDTH);
        expect(Number(m[2])).toBeLessThan(SPRITE_HEIGHT);
      }
    }
  });

  it("give each of the three shells its own colours and head, and wrap after", () => {
    const sig = (n: number) => JSON.stringify(spriteShapes(n));
    expect(new Set([sig(0), sig(1), sig(2)]).size).toBe(3);
    expect(sig(3)).toBe(sig(0));
    expect(sig(-1)).toBe(sig(2));
    expect(sig(1)).toContain("var(--shell-2)");
  });
});

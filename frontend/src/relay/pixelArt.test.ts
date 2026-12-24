import { describe, expect, it } from "vitest";
import {
  PROJECT_TONES,
  SPRITE_HEIGHT,
  SPRITE_WIDTH,
  projectTone,
  projectTones,
  spriteShapes,
  valleyShapes,
  type Shape,
} from "./pixelArt";

const flat = (shapes: Shape[]): Shape[] =>
  shapes.flatMap((s) => (s.kind === "group" ? [s, ...flat(s.children)] : [s]));

describe("the valley", () => {
  it("is the same landscape on every render (seeded)", () => {
    expect(valleyShapes()).toEqual(valleyShapes());
  });

  it("folds its cells into a few dozen nodes, every paint a palette variable", () => {
    const shapes = flat(valleyShapes());
    expect(shapes.length).toBeLessThan(200);
    for (const s of shapes) if (s.kind !== "group") expect(s.paint).toMatch(/^var\(--[a-z0-9-]+\)$/);
  });

  it("marks the cable car and the lamp for the motion rules", () => {
    const classes = flat(valleyShapes()).flatMap((s) =>
      (s.kind === "group" || s.kind === "path") && s.className ? [s.className] : [],
    );
    expect(classes).toEqual(expect.arrayContaining(["rl-car", "rl-lamp"]));
  });
});

describe("the sprites", () => {
  it("draw inside their 16 × 17 cells", () => {
    for (const s of spriteShapes(0)) {
      if (s.kind !== "path") continue;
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

describe("project tones", () => {
  it("follow the listed order and wrap", () => {
    expect(projectTone(0)).toBe("var(--p-1)");
    expect(projectTone(PROJECT_TONES - 1)).toBe(`var(--p-${PROJECT_TONES})`);
    expect(projectTone(PROJECT_TONES)).toBe("var(--p-1)");
    expect(projectTone(-1)).toBe("var(--p-1)");
  });

  it("are told apart on one page while the palette has a tone left", () => {
    const listed = Array.from({ length: 24 }, (_, n) => `p${n}`);
    // p1, p10 and p19 stand at the same tone of the palette.
    const tones = projectTones(listed, ["p19", "p1", "p2", "p10", "p1"]);
    expect(tones).toEqual({ p1: "var(--p-2)", p2: "var(--p-3)", p10: "var(--p-4)", p19: "var(--p-5)" });
    // Alone, each has the tone of its own place.
    expect(projectTones(listed, ["p10"])).toEqual({ p10: "var(--p-2)" });
    const all = projectTones(listed, listed);
    expect(Object.keys(all)).toHaveLength(24);
    expect(new Set(Object.values(all)).size).toBe(PROJECT_TONES);
  });
});

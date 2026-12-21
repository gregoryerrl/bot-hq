// @vitest-environment node
/**
 * Relay's stylesheet keeps to the frame it was given: every rule scoped under
 * `.relay` (a hosted classic page keeps its own look), every colour value a
 * custom property of the palette rule, no font file, no url(), no @import
 * (the brief: no network access, no external fonts). And every paint the
 * pixel art names is defined there.
 */
import { describe, expect, it } from "vitest";
import { cssRules, selectorsOf, stripCssComments } from "./relayCss";
import { spriteShapes, valleyShapes, projectTone, SPRITE_SHELLS, PROJECT_TONES, type Shape } from "./pixelArt";

const CSS = Object.values(
  import.meta.glob("./relay.css", { query: "?raw", import: "default", eager: true }) as Record<string, string>,
)[0];

describe("relay.css", () => {
  const css = stripCssComments(CSS ?? "");
  const rules = cssRules(css);

  it("is found and parsed", () => {
    expect(css.length).toBeGreaterThan(1000);
    expect(rules.length).toBeGreaterThan(30);
  });

  it("scopes every rule under .relay", () => {
    const loose = rules
      .filter((r) => !r.prelude.startsWith("@"))
      .flatMap((r) => selectorsOf(r.prelude))
      .filter((s) => !s.startsWith(".relay"));
    expect(loose).toEqual([]);
  });

  it("styles only Relay's own rl- elements, never a bare element a hosted classic page also has", () => {
    const bare = rules
      .filter((r) => !r.prelude.startsWith("@"))
      .flatMap((r) => selectorsOf(r.prelude))
      .filter((s) => s !== ".relay" && !s.startsWith(".relay.rl-calm") && !/\.rl-|\[class\*="rl-"\]/.test(s));
    expect(bare).toEqual([]);
  });

  it("spells colour values only as the palette's custom properties", () => {
    const palette = rules[0];
    expect(palette.prelude).toBe(".relay");
    expect(palette.body).toMatch(/--bg:\s*#/);
    for (const r of rules.slice(1)) {
      expect(r.body, r.prelude).not.toMatch(/#[0-9a-fA-F]{3,8}\b/);
    }
    // On the palette rule, a hex appears only as a custom property's value.
    for (const decl of palette.body.split(";")) {
      if (/#[0-9a-fA-F]{3,8}\b/.test(decl)) expect(decl.trim()).toMatch(/^--[a-z0-9-]+:\s*#[0-9a-fA-F]{3,8}$/);
    }
  });

  it("loads nothing: no font file, url() or @import", () => {
    expect(css).not.toMatch(/@font-face|@import|url\(/);
  });

  it("defines every paint the pixel art uses", () => {
    const defined = new Set([...css.matchAll(/(--[a-z0-9-]+):/g)].map((m) => m[1]));
    const paints = new Set<string>();
    const collect = (shapes: Shape[]) =>
      shapes.forEach((s) => (s.kind === "group" ? collect(s.children) : paints.add(s.paint)));
    collect(valleyShapes());
    for (let n = 0; n < SPRITE_SHELLS; n++) collect(spriteShapes(n));
    for (let n = 0; n < PROJECT_TONES; n++) paints.add(projectTone(n));
    for (const name of ["sky", "dusk", "horizon", "vista"]) paints.add(`var(--${name})`);
    const missing = [...paints]
      .map((p) => /^var\((--[a-z0-9-]+)\)$/.exec(p)?.[1] ?? `not a var: ${p}`)
      .filter((name) => !defined.has(name));
    expect(missing).toEqual([]);
  });
});

describe("cssRules", () => {
  it("lists media rules and their inner rules, and leaves keyframe steps unread", () => {
    const css = ".a{x:1}@media (w){.b{y:2}.c,.d{z:3}}@keyframes k{from{o:0}50%{o:1}}.e{q:4}";
    expect(cssRules(css).map((r) => r.prelude)).toEqual([".a", "@media (w)", ".b", ".c,.d", "@keyframes k", ".e"]);
    expect(selectorsOf(".c, .d")).toEqual([".c", ".d"]);
    expect(stripCssComments("/* a { */.x{}")).toBe(".x{}");
  });
});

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

const SHEETS = import.meta.glob("./*.css", { query: "?raw", import: "default", eager: true }) as Record<string, string>;
// `relay.css` first: its first rule is the palette. The other sheets of the
// folder are held to the same rules.
const CSS = Object.keys(SHEETS)
  .sort((a, b) => Number(b === "./relay.css") - Number(a === "./relay.css"))
  .map((name) => SHEETS[name])
  .join("\n");

describe("relay.css", () => {
  const css = stripCssComments(CSS ?? "");
  const rules = cssRules(css);

  it("is found and parsed", () => {
    expect(css.length).toBeGreaterThan(1000);
    expect(rules.length).toBeGreaterThan(30);
    expect(Object.keys(SHEETS).sort()).toEqual(["./desk.css", "./find.css", "./project.css", "./relay.css"]);
    // Vitest reads a sheet it is not told about (`vite.config.ts`) as empty.
    for (const sheet of Object.values(SHEETS)) expect(sheet.length).toBeGreaterThan(1000);
  });

  it("scopes every rule under .relay", () => {
    const loose = rules
      .filter((r) => !r.prelude.startsWith("@"))
      .flatMap((r) => selectorsOf(r.prelude))
      .filter((s) => !/^(:where\()?\.relay\b/.test(s));
    expect(loose).toEqual([]);
  });

  it("styles only Relay's own rl- elements, never a bare element a hosted classic page also has", () => {
    const bare = rules
      .filter((r) => !r.prelude.startsWith("@"))
      .flatMap((r) => selectorsOf(r.prelude))
      .filter((s) => s !== ".relay" && !s.startsWith(".relay.rl-calm") && !/\.rl-|\[class\*="rl-"\]/.test(s));
    expect(bare).toEqual([]);
  });

  it("shows a card's keys only where they act, and no moment's change of a button's size with them", () => {
    const caps = rules.filter((r) => r.prelude.includes(":not(:focus) kbd"));
    expect(caps.map((r) => r.body.trim())).toEqual(["visibility: hidden;"]);
  });

  it("lays out no list or heading of a document drawn in place", () => {
    // Where a document is drawn, a rule for a bare element is for the rows
    // around it: a child's rule, or one that leaves the document out.
    const reaching = rules
      .filter((r) => !r.prelude.startsWith("@"))
      .flatMap((r) => selectorsOf(r.prelude))
      .filter((s) => /\.rl-(foryou|agents|day|stationdocs|doc)\b/.test(s))
      .filter((s) => /[^>+~\s]\s+(ul|ol|li|h[1-6]|p|b|code|pre|table)\b/.test(s) && !s.includes(":not(:where(.rl-md *))"));
    expect(reaching).toEqual([]);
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

  it("gives hosted pages and the Queue a height to scroll inside, not a minimum that grows with them", () => {
    for (const selector of [".relay .rl-hosted", ".relay .rl-queue"]) {
      const body = rules.find((r) => r.prelude === selector)?.body ?? "";
      expect(body, selector).toMatch(/(?<!-)height: 100%/);
      expect(body, selector).not.toMatch(/min-height: 100%/);
    }
  });

  it("scrolls nothing sideways", () => {
    // `overflow-y: auto` alone makes the other direction `auto` too.
    const scrolls = (body: string) =>
      /overflow(-x)?:[^;-]*\b(auto|scroll)\b/.test(body) ||
      (/overflow-y: (auto|scroll)/.test(body) && !/overflow-x: hidden/.test(body));
    const sideways = rules.filter((r) => !r.prelude.startsWith("@") && scrolls(r.body)).map((r) => r.prelude);
    expect(sideways).toEqual([]);
  });

  it("lets neither a long word nor a long file name make a card wider than its place", () => {
    const body = (selector: string) => rules.filter((r) => selectorsOf(r.prelude).includes(selector)).map((r) => r.body).join(" ");
    expect(body(".relay .rl-qcard")).toMatch(/overflow-wrap: anywhere/);
    expect(body(".relay .rl-qcard")).toMatch(/grid-template-columns: minmax\(0, 1fr\)/);
    expect(body(".relay .rl-files .rl-soft")).toMatch(/white-space: normal/);
    // A watch names the path it waits for.
    expect(body(".relay .rl-record h3")).toMatch(/overflow-wrap: anywhere/);
  });

  it("cuts no line of the tuned No Driver entry, which stands nowhere else", () => {
    const body = (selector: string) => rules.find((r) => r.prelude === selector)?.body ?? "";
    // The cut needs the box display of the general rule.
    expect(body(".relay .rl-tune small")).toMatch(/display: -webkit-box/);
    expect(body(".relay .rl-undriven.rl-tunedst .rl-tune small")).toMatch(/display: block/);
  });

  it("sets where a marked card is answered on a line of its own, and its mark on a row in one piece", () => {
    const body = (selector: string) => rules.find((r) => r.prelude === selector)?.body ?? "";
    expect(body(".relay .rl-only span")).toMatch(/display: block/);
    expect(body(".relay .rl-onlymark")).toMatch(/white-space: nowrap/);
  });

  const all = (selector: string) => rules.filter((r) => selectorsOf(r.prelude).includes(selector)).map((r) => r.body).join(" ");

  it("keeps a tile's head to one line: its number, age and mark whole, its project's name cut", () => {
    for (const whole of [".relay .rl-tmeta b", ".relay .rl-tmeta .rl-ref", ".relay .rl-tmeta .rl-since"]) {
      expect(all(whole)).toMatch(/flex: none/);
      expect(all(whole)).toMatch(/white-space: nowrap/);
    }
    expect(all(".relay .rl-tmeta .rl-proj")).toMatch(/min-width: 0/);
    expect(all(".relay .rl-tmeta .rl-proj span")).toMatch(/min-width: 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap/);
  });

  it("limits a long session title to two lines", () => {
    expect(all(".relay .rl-sesstitle h2")).toMatch(/-webkit-line-clamp: 2/);
    expect(all(".relay .rl-sesstitle h2")).toMatch(/overflow: hidden/);
  });

  it("lets a session page's chat give way before an open card scrolls, and scrolls for no margin", () => {
    // The chat shrinks first, to its least height; only then does what waits.
    expect(all(".relay .rl-sesslog")).toMatch(/flex: 1 1000 120px; min-height: /);
    expect(all(".relay .rl-sessfoot > .rl-sesswaits")).toMatch(/flex: 0 1 auto; min-height: 0; overflow-y: auto; overflow-x: hidden/);
    // Enough of it to read what led to the question, in a window with room for
    // both; in a low one the few lines it had.
    const least = /min-height: clamp\((\d+)px, (\d+)vh - (\d+)px, (\d+)px\)/.exec(all(".relay .rl-sesslog"))!.slice(1).map(Number);
    const at = (height: number) => Math.min(Math.max(least[0]!, (least[1]! * height) / 100 - least[2]!), least[3]!);
    expect([600, 700, 850, 900, 1200].map(at)).toEqual([90, 140, 215, 240, 260]);
    expect(all(".relay .rl-sesscards")).not.toMatch(/margin-bottom/);
    expect(all(".relay .rl-sesscards:not(:last-child)")).toMatch(/margin-bottom/);
  });

  it("cuts a document's name on a tile, not the count behind it", () => {
    expect(all(".relay .rl-tiledoc")).toMatch(/display: flex/);
    expect(all(".relay .rl-tiledoc span")).toMatch(/flex: none/);
    expect(all(".relay .rl-tiledoc b")).toMatch(/min-width: 0; overflow: hidden; text-overflow: ellipsis/);
  });

  it("holds the age and only-you mark on one line and shortens only the session title", () => {
    expect(all(".relay .rl-rcard .rl-cardmeta")).toMatch(/white-space: nowrap/);
    expect(all(".relay .rl-cardmeta .rl-cardowner")).toMatch(/text-overflow: ellipsis/);
  });

  it("gives the tuned station's pane the most of the radio's height, and a station that is not tuned in no line that is cut without need", () => {
    expect(Number(/max-height: (\d+)%/.exec(all(".relay .rl-standing"))?.[1])).toBeLessThanOrEqual(40);
    expect(all(".relay .rl-untuned")).toMatch(/height: 4[0-9]px/);
    expect(all(".relay .rl-untuned .rl-tune span")).toMatch(/display: grid/);
    expect(all(".relay .rl-untuned .rl-tune small:last-child")).toMatch(/grid-column: 1 \/ -1/);
    // Its name may be cut; how it stands wraps, so that no time is lost.
    expect(all(".relay .rl-untuned .rl-tune strong")).toMatch(/text-overflow: ellipsis/);
    // (`display: block` takes the two-line clamp of the tuned one's words off.)
    expect(all(".relay .rl-untuned .rl-tune small")).toMatch(/display: block/);
    expect(all(".relay .rl-untuned .rl-tune small")).not.toMatch(/ellipsis|nowrap/);
    // Yellow is for what waits, not for the word "Yours" beside a zero.
    expect(rules.filter((r) => /rl-counts/.test(r.prelude) && /var\(--owner\)/.test(r.body)).map((r) => r.prelude)).toEqual([".relay .rl-counts button.rl-due"]);
  });

  it("marks each option that was not picked with a bullet", () => {
    expect(all(".relay .rl-offered ul")).toMatch(/list-style: disc/);
  });

  it("floats nothing over the chat's lines: the way to the newest has a row of its own", () => {
    expect(all(".relay .rl-latest")).toMatch(/flex: none/);
    expect(all(".relay .rl-latest")).not.toMatch(/position|height/);
  });

  it("puts an open row's arrow at its first line", () => {
    const tops = rules.filter((r) => /\[aria-expanded="true"\]::after$/.test(r.prelude)).map((r) => /top: (\d+)px/.exec(r.body)?.[1]);
    expect(tops).toEqual(["22", "9", "15", "18"]);
  });

  it("draws what a station's cards ask in yellow, and a halt that wakes by itself in no colour of its own", () => {
    const yellow = rules.filter((r) => /color: var\(--warn\)/.test(r.body)).flatMap((r) => selectorsOf(r.prelude));
    expect(yellow).toContain(".relay .rl-linecards");
    expect(rules.filter((r) => /waking/.test(r.prelude))).toEqual([]);
  });

  it("keeps the outline of a card's waiting links inside the card's column, and Done to its own height", () => {
    const body = (selector: string) => rules.find((r) => selectorsOf(r.prelude).includes(selector))?.body ?? "";
    const px = (of: string, what: RegExp) => Number(what.exec(of)?.[1]);
    const outline = body(".relay .rl-unaimed .rl-ctx a");
    const out = px(outline, /outline: (\d+)px/) + px(outline, /outline-offset: (\d+)px/);
    expect(px(body(".relay .rl-ctx"), /padding: 0 (\d+)px/)).toBeGreaterThanOrEqual(out);
    expect(body(".relay .rl-foryou .rl-soft")).toMatch(/align-self: center/);
  });

  it("maps every colour and type utility a classic body can use in rl-skin", () => {
    // Relay draws classic pages, panels and dialogs inside `rl-skin`. A utility
    // added to any of them without a mapping would draw in the classic palette
    // (and a base mapping would outrank an unmapped hover variant), so it fails
    // here. The participants' own colours (`author-*`) stay theirs, and
    // `transparent`, `current` and `inherit` are nobody's palette.
    const sources = import.meta.glob(["../app/**/*.{ts,tsx}", "../components/**/*.{ts,tsx}", "!../**/*.test.{ts,tsx}"], {
      query: "?raw",
      import: "default",
      eager: true,
    }) as Record<string, string>;
    expect(Object.keys(sources).length).toBeGreaterThan(60);
    const utility =
      /(?<![\w-])(?:[a-z-]+:)*(?:bg|text|border(?:-[lrtbxy])?|ring(?:-offset)?|divide|placeholder|decoration|fill|stroke|outline|accent|caret|from|to|via|shadow)-(?:surface[a-z-]*|on-[a-z-]+|primary[a-z-]*|secondary[a-z-]*|tertiary[a-z-]*|outline[a-z-]*|error[a-z-]*|warning[a-z-]*|success[a-z-]*|inverse[a-z-]*|muted|subtle|hairline|background|scrim)(?:\/\d+)?(?![\w/-])|(?<![\w-])font-(?:headline-lg|headline-md|body-md|code-sm|label-caps)(?![\w-])/g;
    const used = new Set(Object.values(sources).flatMap((src) => src.match(utility) ?? []));
    expect(used.size).toBeGreaterThan(100);
    // A class stands in a selector whole: `bg-primary` is not mapped by a rule
    // for `bg-primary/15`.
    const mapped = new Set([...css.matchAll(/\.rl-skin \.((?:[\w-]|\\[:/])+)/g)].map((m) => m[1].replace(/\\/g, "")));
    expect([...used].filter((cls) => !mapped.has(cls)).sort()).toEqual([]);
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

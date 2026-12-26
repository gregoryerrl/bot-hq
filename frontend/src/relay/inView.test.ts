import { describe, expect, it } from "vitest";
import { paneTo } from "./inView";

/** An element that stands at these places in the window. */
const at = (top: number, bottom: number) => {
  const el = document.createElement("div");
  el.getBoundingClientRect = () => ({ top, bottom, height: bottom - top }) as DOMRect;
  return el;
};

describe("paneTo", () => {
  const scrolled = (top: number, bottom: number) => {
    const pane = at(100, 300);
    pane.scrollTop = 50;
    paneTo(at(top, bottom), pane);
    return pane.scrollTop;
  };

  it("scrolls no further than it takes for the element to stand whole in the pane", () => {
    expect(scrolled(120, 220)).toBe(50);
    expect(scrolled(250, 340)).toBe(90);
    expect(scrolled(80, 180)).toBe(30);
    // Taller than the pane: from its top.
    expect(scrolled(150, 450)).toBe(100);
  });

  it("does nothing without either", () => {
    expect(() => paneTo(null, at(0, 10))).not.toThrow();
    expect(() => paneTo(at(0, 10), null)).not.toThrow();
  });
});

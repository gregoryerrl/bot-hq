import { describe, expect, it } from "vitest";
import { keyAction, step, typingIn, type KeyLike } from "./keys";

const ev = (key: string, over: Partial<KeyLike> = {}): KeyLike => ({
  key,
  ctrlKey: false,
  metaKey: false,
  altKey: false,
  shiftKey: false,
  target: document.body,
  ...over,
});

describe("the keyboard map", () => {
  it("maps the page keys", () => {
    expect(keyAction(ev("h"), false)).toBe("desk");
    expect(keyAction(ev("Q", { shiftKey: true }), false)).toBe("queue");
    expect(keyAction(ev("g"), false)).toBe("agents");
    expect(keyAction(ev("R", { shiftKey: true }), false)).toBe("records");
    expect(keyAction(ev("d"), false)).toBe("day");
    expect(keyAction(ev("D", { shiftKey: true }), false)).toBe("day");
    expect(keyAction(ev("j"), false)).toBe("next");
    expect(keyAction(ev("k"), false)).toBe("prev");
    expect(keyAction(ev("?", { shiftKey: true }), false)).toBe("help");
    expect(keyAction(ev("Escape"), false)).toBe("escape");
    expect(keyAction(ev("z"), false)).toBeNull();
  });

  it("never maps a card's keys: those belong to the focused card", () => {
    for (const k of ["a", "x", "1", "9", "Enter"]) expect(keyAction(ev(k), false)).toBeNull();
  });

  it("ignores keys typed into a field, keys with a modifier, and every key on a hosted page", () => {
    const input = document.createElement("input");
    const area = document.createElement("textarea");
    expect(typingIn(input)).toBe(true);
    expect(keyAction(ev("h", { target: input }), false)).toBeNull();
    expect(keyAction(ev("q", { target: area }), false)).toBeNull();
    expect(keyAction(ev("h", { metaKey: true }), false)).toBeNull();
    expect(keyAction(ev("k", { ctrlKey: true }), false)).toBeNull();
    expect(keyAction(ev("h"), true)).toBeNull();
    expect(keyAction(ev("?"), true)).toBeNull();
  });

  it("leaves the page behind an open dialog alone", () => {
    const dialog = document.createElement("div");
    dialog.setAttribute("aria-modal", "true");
    const button = dialog.appendChild(document.createElement("button"));
    expect(keyAction(ev("h", { target: button }), false)).toBeNull();
    expect(keyAction(ev("j", { target: dialog }), false)).toBeNull();
    expect(keyAction(ev("K", { ctrlKey: true, shiftKey: true, target: button }), false)).toBe("classic");
  });

  it("takes Ctrl+Shift+K back to the classic UI from anywhere, a field or a hosted page included", () => {
    const input = document.createElement("input");
    expect(keyAction(ev("K", { ctrlKey: true, shiftKey: true }), false)).toBe("classic");
    expect(keyAction(ev("K", { ctrlKey: true, shiftKey: true, target: input }), true)).toBe("classic");
    expect(keyAction(ev("K", { ctrlKey: true, shiftKey: true, metaKey: true }), false)).toBeNull();
  });

  it("steps through items, wrapping, from the focused one", () => {
    expect(step(["a", "b", "c"], null, 1)).toBe("a");
    expect(step(["a", "b", "c"], null, -1)).toBe("c");
    expect(step(["a", "b", "c"], "c", 1)).toBe("a");
    expect(step(["a", "b", "c"], "a", -1)).toBe("c");
    expect(step([], null, 1)).toBeUndefined();
  });
});

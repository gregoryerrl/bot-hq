import type { MutableRefObject } from "react";
import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it } from "vitest";
import { forgetLists, grewAbove, useKeptScroll } from "./useKeptScroll";

function List({ name, long }: { name: string; long: number }) {
  const { ref, ...on } = useKeptScroll(name);
  return (
    <div
      data-testid="list"
      {...on}
      ref={(el) => {
        (ref as MutableRefObject<HTMLDivElement | null>).current = el;
        if (!el || Object.getOwnPropertyDescriptor(el, "scrollTop")) return;
        // As a browser does: no further than the list is long.
        let top = 0;
        Object.defineProperty(el, "scrollTop", { get: () => top, set: (to: number) => (top = Math.min(to, Number(el.dataset.long))) });
      }}
      data-long={long}
    />
  );
}
const list = () => screen.getByTestId("list");
const scrollTo = (top: number) => {
  list().scrollTop = top;
  fireEvent.scroll(list());
};

afterEach(() => {
  cleanup();
  forgetLists();
});

describe("a list's kept place", () => {
  it("opens where it was left, once it is long enough, and each address has its own", () => {
    const first = render(<List name="a" long={900} />);
    scrollTo(700);
    first.unmount();
    const short = render(<List name="a" long={100} />);
    expect(list().scrollTop).toBe(100);
    // What the browser says of its own stop is not the user's place.
    fireEvent.scroll(list());
    short.unmount();
    const second = render(<List name="a" long={100} />);
    second.rerender(<List name="a" long={900} />);
    expect(list().scrollTop).toBe(700);
    second.rerender(<List name="b" long={900} />);
    expect(list().scrollTop).toBe(0);
  });

  it("is paid by a text that makes the list long enough, not moved on from where it stopped", () => {
    const first = render(<List name="a" long={900} />);
    scrollTo(700);
    first.unmount();
    render(<List name="a" long={100} />);
    list().dataset.long = "900";
    grewAbove(list(), 60, 20);
    expect(list().scrollTop).toBe(700);
  });

  // By the wheel, by a key, and by what a click on it opens.
  it.each(["wheel", "keyDown", "click"] as const)("leaves the user's own place alone while the list still fills: %s", (by) => {
    const first = render(<List name="a" long={900} />);
    scrollTo(700);
    first.unmount();
    const again = render(<List name="a" long={100} />);
    fireEvent[by](list());
    scrollTo(40);
    again.rerender(<List name="a" long={900} />);
    expect(list().scrollTop).toBe(40);
  });
});

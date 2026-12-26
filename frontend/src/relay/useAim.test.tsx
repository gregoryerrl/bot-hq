import { act, fireEvent, render, screen } from "@testing-library/react";
import { useState } from "react";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { useAim } from "./useAim";

const taken = vi.fn();
const place = (x: number, y: number) => ({ clientX: x, clientY: y });
const move = (x: number, y: number) => fireEvent.mouseMove(window, place(x, y));
const answer = () => fireEvent.click(screen.getByRole("button", { name: "Answer" }), { detail: 1, ...place(0, 0) });

function Opened({ standing }: { standing: string }) {
  const aim = useAim(standing);
  return (
    <div onClickCapture={aim.onClickCapture}>
      <button onClick={taken}>Answer</button>
      {aim.hint}
    </div>
  );
}

/** A row that opens what stands under it. */
function Row({ standing = "a" }: { standing?: string }) {
  const [open, setOpen] = useState(false);
  return (
    <>
      <button onClick={() => setOpen(true)}>Row</button>
      {open && <Opened standing={standing} />}
    </>
  );
}

describe("the wait for the mouse after the click that opened a card", () => {
  beforeEach(() => {
    taken.mockClear();
    move(900, 900);
  });
  const openAt = (x: number, y: number, detail = 1) => {
    const page = render(<Row />);
    fireEvent.click(screen.getByRole("button", { name: "Row" }), { detail, ...place(x, y) });
    return page;
  };

  it("counts from the place of that click, so a hand that goes straight to the answer is heard", () => {
    openAt(200, 100);
    move(200, 111);
    answer();
    expect(taken).toHaveBeenCalledTimes(1);
  });

  it("is no shorter and still required: nothing under a mouse that stood, nor within the same ten pixels", () => {
    openAt(200, 100);
    answer();
    // The browser's own report of a mouse that has not moved.
    move(200, 100);
    answer();
    move(206, 108);
    answer();
    expect(taken).not.toHaveBeenCalled();
    expect(screen.getByText("Move the mouse first")).toBeInTheDocument();
    move(200, 111);
    answer();
    expect(taken).toHaveBeenCalledTimes(1);
  });

  it("has no such place once the mouse has moved on or the window was left, and after a key", () => {
    // What stands there changes after the mouse left the click's place.
    const page = openAt(200, 100);
    move(205, 100);
    page.rerender(<Row standing="b" />);
    move(400, 400);
    answer();
    page.unmount();
    // The mouse was elsewhere while another window was in front.
    move(900, 900);
    const again = openAt(200, 100);
    act(() => void window.dispatchEvent(new Event("blur")));
    again.rerender(<Row standing="b" />);
    move(400, 400);
    answer();
    again.unmount();
    // A click that a key made has no place.
    move(900, 900);
    openAt(0, 0, 0);
    move(400, 400);
    answer();
    expect(taken).not.toHaveBeenCalled();
  });
});

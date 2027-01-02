import { useLayoutEffect, useRef, type RefObject } from "react";
import { grewAbove } from "./useKeptScroll";

/** What scrolls: a page, or a list in it. */
const PANE = ".rl-rscroll, .rl-scroll";

/**
 * The one open row under `list`: when it opens (`id`) it is shown from its own
 * line on, at the top of its pane, not where the last one was scrolled to.
 * After that a row that comes or goes above it does not move it under the
 * pointer, also when it moves to another section. WebKit does not anchor a
 * scroll by itself; Chromium does, and would move the row a second time.
 */
export function useRowStays(list: RefObject<HTMLElement>, id: string | null) {
  const stood = useRef<{ id: string; top: number } | null>(null);
  useLayoutEffect(() => {
    const pane = id === null ? null : list.current?.closest<HTMLElement>(".rl-rscroll");
    if (!pane) return;
    pane.style.overflowAnchor = "none";
    return () => {
      pane.style.overflowAnchor = "";
    };
  }, [list, id]);
  useLayoutEffect(() => {
    const row = list.current?.querySelector<HTMLElement>('.rl-rcard[aria-expanded="true"]');
    const pane = row?.closest(".rl-rscroll");
    if (!row || !pane || !id) {
      stood.current = null;
      return;
    }
    if (stood.current?.id === id) pane.scrollTop += row.offsetTop - stood.current.top;
    else rowToTop(row);
    stood.current = { id, top: row.offsetTop };
  });
}

/**
 * A row's `text` that is read while it stands open. Either the row or the list
 * it is in has the scroll place, never both. `opened` in this visit: the row is
 * brought to the top, and again once its text stands there, as under a last row
 * there was nothing yet to scroll to. Otherwise it stood open when the user came
 * back: the place is the one the list was left at (`grewAbove`).
 */
export function useTextPlace(text: RefObject<HTMLElement>, opened: boolean, reading: boolean) {
  const height = useRef(0);
  useLayoutEffect(() => {
    const pane = opened ? null : text.current?.closest<HTMLElement>(PANE);
    if (!pane) return;
    pane.style.overflowAnchor = "none"; // As above: moved once, in every browser.
    return () => {
      pane.style.overflowAnchor = "";
    };
  }, [text, opened]);
  useLayoutEffect(() => {
    const pane = text.current?.closest(PANE);
    if (!text.current || !pane) return;
    const box = text.current.getBoundingClientRect();
    const before = height.current;
    height.current = box.height;
    if (opened) rowToTop(text.current.closest("li")?.previousElementSibling);
    else if (before) grewAbove(pane, box.top - pane.getBoundingClientRect().top + pane.scrollTop + before, box.height - before);
  }, [reading]);
}

/** Scrolls its pane so that a row that has just opened stands at the top, its
 *  name over what opened under it. */
export function rowToTop(row: Element | null | undefined) {
  const pane = row?.closest(PANE);
  if (row && pane) pane.scrollTop += row.getBoundingClientRect().top - pane.getBoundingClientRect().top;
}

/**
 * Whether `el` stands whole on the screen from its top to its bottom: within
 * the window and within every pane around it that scrolls or clips. One that is
 * taller than its pane counts once it fills it.
 */
export function inView(el: Element): boolean {
  let top = 0;
  let bottom = window.innerHeight;
  for (let pane = el.parentElement; pane; pane = pane.parentElement) {
    if (!/auto|scroll|hidden|clip/.test(getComputedStyle(pane).overflowY)) continue;
    const box = pane.getBoundingClientRect();
    top = Math.max(top, box.top);
    bottom = Math.min(bottom, box.bottom);
  }
  const box = el.getBoundingClientRect();
  if (box.height === 0) return true; // Not laid out: nothing to measure.
  const seen = Math.min(box.bottom, bottom) - Math.max(box.top, top);
  // A pixel for the rounding of a scaled window.
  return seen > 0 && seen >= Math.min(box.height, bottom - top) - 1;
}

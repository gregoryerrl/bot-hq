/** Scrolls its pane so that a row that has just opened stands at the top, its
 *  name over what opened under it. */
export function rowToTop(row: Element | null | undefined) {
  const pane = row?.closest(".rl-rscroll, .rl-scroll");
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

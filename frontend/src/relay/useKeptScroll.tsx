import { useLayoutEffect, useRef, useState } from "react";

/** A place in a list: how far down it is without the parts (`data-rl-part`)
 *  that ended over it, which those are, those it stood in, each with where its
 *  row stood by the same count, and every part that stood there. */
interface Place {
  top: number;
  over: string[];
  inside: { name: string; top: number }[];
  seen: string[];
}
/** Where each list was scrolled to, by its address, for as long as the window lives. */
const kept = new Map<string, Place>();
/** What of each list was open, or was read further, by its name, as long. */
const stood = new Map<string, unknown>();
/** The place that each pane still owes the list it shows. */
interface Pane {
  owed: Place | null;
}
const panes = new WeakMap<Element, Pane>();

const startIn = (el: Element, of: Element) => of.getBoundingClientRect().top - el.getBoundingClientRect().top + el.scrollTop;
/** Where the row stands that the part `name` is opened from. */
const headOf = (el: Element, name: string) => {
  const head = el.querySelector(`[data-rl-head="${name}"]`);
  return head ? startIn(el, head) : undefined;
};
/** The parts of what `el` shows, from its top on: what comes, goes or changes
 *  its height while another list or page is shown. One can stand `within` another. */
const partsOf = (el: Element) =>
  [...el.querySelectorAll<HTMLElement>("[data-rl-part]")].flatMap((part) => {
    const { height } = part.getBoundingClientRect();
    const within = part.parentElement?.closest<HTMLElement>("[data-rl-part]")?.dataset.rlPart;
    return height === 0 ? [] : [{ name: part.dataset.rlPart!, within, start: startIn(el, part), height }];
  });
function placeOf(el: Element): Place {
  const parts = partsOf(el);
  const over = parts.filter((p) => p.start + p.height <= el.scrollTop);
  const whole = over.filter((p) => !over.some((o) => o.name === p.within));
  const without = (to: number) => whole.reduce((top, p) => top - p.height, to);
  return {
    top: without(el.scrollTop),
    over: whole.map((p) => p.name),
    inside: parts.filter((p) => p.start <= el.scrollTop && !over.includes(p)).map((p) => ({ name: p.name, top: without(headOf(el, p.name) ?? p.start) })),
    seen: parts.map((p) => p.name),
  };
}
/** Puts `el` at the place it is owed: under the parts that ended over it, as
 *  high as they are now, and under one that has come over it since. Where the
 *  part it stood in is gone, nothing of what was read is there: it is put at the
 *  row that part was opened from, or, that gone too, where that row stood. */
function pay(el: Element, pane: Pane) {
  if (!pane.owed) return;
  const { top, over, inside, seen } = pane.owed;
  const parts = partsOf(el);
  const gone = inside.find((i) => !parts.some((p) => p.name === i.name));
  const under = parts.reduce((at, p) => {
    const came = !seen.includes(p.name) && !over.includes(p.within ?? "") && p.start < at;
    return over.includes(p.name) || came ? at + p.height : at;
  }, gone?.top ?? top);
  const to = (gone && headOf(el, gone.name)) ?? under;
  el.scrollTop = to;
  if (Math.abs(el.scrollTop - to) <= 1) pane.owed = null;
}
/** For a test's start. */
export function forgetLists() {
  kept.clear();
  stood.clear();
}

/** A state of a list that is as it was left when the user comes back to it.
 *  `name`: whose list it is and what of it; without one it is the page's own.
 *  `asked`: what an address asks for, which wins over what was kept. */
export function useKept<T>(name: string | undefined, first: T, asked: T | null = null): [T, (next: T) => void] {
  const [value, setValue] = useState(() => {
    if (name !== undefined && asked !== null) stood.set(name, asked);
    return asked ?? (name !== undefined && stood.has(name) ? (stood.get(name) as T) : first);
  });
  return [
    value,
    (next) => {
      if (name !== undefined) stood.set(name, next);
      setValue(next);
    },
  ];
}

/**
 * Opens a list again where it was left. It can still be filling: the place is
 * owed until the list is long enough, or the user scrolls or opens something by
 * hand. `asked`: what of it an address asks for. That is brought to the top
 * where it stands, and where the list was left counts no more.
 */
export function useKeptScroll(name: string, asked: number | null = null) {
  const ref = useRef<HTMLDivElement>(null);
  const pane = useRef<Pane>({ owed: null }).current;
  useLayoutEffect(() => {
    pane.owed = kept.get(name) ?? { top: 0, over: [], inside: [], seen: [] };
  }, [pane, name]);
  useLayoutEffect(() => {
    if (asked === null) return;
    kept.delete(name);
    pane.owed = null;
  }, [pane, name, asked]);
  useLayoutEffect(() => {
    const el = ref.current;
    if (!el) return;
    panes.set(el, pane);
    pay(el, pane);
  });
  const letGo = () => {
    pane.owed = null;
  };
  return {
    ref,
    onScroll: () => {
      if (ref.current && pane.owed === null) kept.set(name, placeOf(ref.current));
    },
    onWheel: letGo,
    onPointerDown: letGo,
    onKeyDown: letGo,
    onClick: letGo,
  };
}

/** What ended at `end` in the list that `el` shows has grown by `by`. Where that
 *  is above the place of the list, also one that is still owed, the place moves
 *  along, and the same lines are seen. */
export function grewAbove(el: Element, end: number, by: number) {
  const pane = panes.get(el);
  if (pane?.owed) return pay(el, pane);
  if (end <= el.scrollTop) el.scrollTop += by;
}

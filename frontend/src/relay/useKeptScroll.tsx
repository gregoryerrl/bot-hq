import { useLayoutEffect, useRef, useState } from "react";

/** Where each list was scrolled to, by its address, for as long as the window lives. */
const kept = new Map<string, number>();
/** What of each list was open, or was read further, by its name, as long. */
const stood = new Map<string, unknown>();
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
 * owed until the list is long enough, or the user scrolls by hand. `asked`:
 * what of it an address asks for. That is brought to the top where it stands,
 * and where the list was left counts no more.
 */
export function useKeptScroll(name: string, asked: number | null = null) {
  const ref = useRef<HTMLDivElement>(null);
  const owed = useRef<number | null>(null);
  useLayoutEffect(() => {
    owed.current = kept.get(name) ?? 0;
  }, [name]);
  useLayoutEffect(() => {
    if (asked === null) return;
    kept.delete(name);
    owed.current = null;
  }, [name, asked]);
  useLayoutEffect(() => {
    const el = ref.current;
    if (!el || owed.current === null) return;
    el.scrollTop = owed.current;
    if (Math.abs(el.scrollTop - owed.current) <= 1) owed.current = null;
  });
  const letGo = () => {
    owed.current = null;
  };
  return {
    ref,
    onScroll: () => {
      if (ref.current && owed.current === null) kept.set(name, ref.current.scrollTop);
    },
    onWheel: letGo,
    onPointerDown: letGo,
  };
}

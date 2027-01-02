import { useLayoutEffect, useRef } from "react";

/** Where each list was scrolled to, by its address, for as long as the window lives. */
const kept = new Map<string, number>();
export const forgetScrolls = () => kept.clear();

/**
 * Opens a list again where it was left. It can still be filling: the place is
 * owed until the list is long enough, or the user scrolls by hand.
 */
export function useKeptScroll(name: string) {
  const ref = useRef<HTMLDivElement>(null);
  const owed = useRef<number | null>(null);
  useLayoutEffect(() => {
    owed.current = kept.get(name) ?? 0;
  }, [name]);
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

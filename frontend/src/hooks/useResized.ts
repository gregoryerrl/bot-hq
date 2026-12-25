import { useLayoutEffect, useRef, type RefObject } from "react";

/** Runs `onResized` whenever the element of `ref` itself changes its size, for
 *  a pane that what stands beside it makes lower or higher: it reports no
 *  scroll by that, and its content is as it was. */
export function useResized(ref: RefObject<HTMLElement | null>, onResized: () => void) {
  const run = useRef(onResized);
  useLayoutEffect(() => {
    run.current = onResized;
  });
  useLayoutEffect(() => {
    if (!ref.current || typeof ResizeObserver === "undefined") return;
    const seen = new ResizeObserver(() => run.current());
    seen.observe(ref.current);
    return () => seen.disconnect();
  }, [ref]);
}

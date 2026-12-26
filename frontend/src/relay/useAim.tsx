import { useEffect, useState, type MouseEvent, type ReactNode } from "react";

/** How far the mouse goes before what has just come takes its clicks. */
const AIMED_PX = 10;

type Place = { x: number; y: number };

/** Where the mouse's last click was, for as long as the mouse is known to
 *  stand there: until it moves on or another window comes to the front. */
let clickedAt: Place | null = null;
window.addEventListener(
  "click",
  (e) => {
    // A click the keyboard makes has no place.
    if (e.detail > 0) clickedAt = { x: e.clientX, y: e.clientY };
  },
  true,
);
window.addEventListener(
  "mousemove",
  (e) => {
    if (e.clientX !== clickedAt?.x || e.clientY !== clickedAt.y) clickedAt = null;
  },
  true,
);
window.addEventListener("blur", () => (clickedAt = null));

/**
 * True until the mouse has moved or its wheel has turned. What has just come,
 * or has just moved, under a mouse that stood still was aimed at by nobody. (A
 * browser also reports a move when only the page under the mouse changed, so
 * the distance counts, not the event.) The distance is from the click that
 * brought it, else from the first move reported since.
 *
 * `standing` names what stands there and above it: when it changes, a button
 * can have moved under the mouse, and the wait starts again. `afterClick`: so
 * does every click of the mouse, for buttons beside rows that open and close.
 */
function useUnaimed(standing: string, afterClick: boolean): boolean {
  const [unaimed, setUnaimed] = useState(true);
  const [stood, setStood] = useState(standing);
  if (stood !== standing) {
    setStood(standing);
    setUnaimed(true);
  }
  useEffect(() => {
    if (!unaimed) return;
    let from = clickedAt;
    const moved = (e: globalThis.MouseEvent) => {
      from ??= { x: e.clientX, y: e.clientY };
      if (Math.hypot(e.clientX - from.x, e.clientY - from.y) > AIMED_PX) setUnaimed(false);
    };
    // The run-out of a scroll from before it came is not a new turn.
    let last = performance.now();
    const turned = () => {
      const now = performance.now();
      if (now - last > 200) setUnaimed(false);
      last = now;
    };
    window.addEventListener("mousemove", moved);
    window.addEventListener("wheel", turned, { passive: true });
    return () => {
      window.removeEventListener("mousemove", moved);
      window.removeEventListener("wheel", turned);
    };
  }, [unaimed, standing]);
  useEffect(() => {
    if (!afterClick || unaimed) return;
    let timer: ReturnType<typeof setTimeout> | undefined;
    // Once the click itself has been taken.
    const clicked = (e: globalThis.MouseEvent) => {
      if (e.detail > 0) timer = setTimeout(() => setUnaimed(true));
    };
    window.addEventListener("click", clicked, true);
    return () => {
      clearTimeout(timer);
      window.removeEventListener("click", clicked, true);
    };
  }, [afterClick, unaimed]);
  return unaimed;
}

/**
 * The wait for the mouse (`useUnaimed`) of the element that takes
 * `onClickCapture`, and the word of it where a click was not taken, so that
 * nothing looks dead. A click the keyboard makes has no `detail`: it is on
 * what holds the focus, and is always taken.
 */
export function useAim(standing: string, { afterClick = false } = {}) {
  const unaimed = useUnaimed(standing, afterClick);
  const [missed, setMissed] = useState<Place | null>(null);
  useEffect(() => {
    if (!unaimed) setMissed(null);
  }, [unaimed]);
  const onClickCapture = (e: MouseEvent) => {
    // A field takes the focus and does nothing else.
    if (!unaimed || e.detail === 0 || (e.target as Element).closest("input, textarea")) return;
    e.preventDefault();
    e.stopPropagation();
    // The second click of the double click that opened it is no try.
    if (e.detail !== 2) setMissed({ x: e.clientX, y: e.clientY });
  };
  // Over the pointer, which has not moved, and whole inside the window's sides.
  const hint: ReactNode = unaimed && missed && (
    <span
      role="status"
      className="rl-missed"
      style={{ left: Math.max(80, Math.min(missed.x, window.innerWidth - 80)), top: missed.y }}
    >
      Move the mouse first
    </span>
  );
  return { unaimed, onClickCapture, hint };
}

import type { ReactNode } from "react";
import { useKept } from "./useKeptScroll";

/** One row that opens: its name and what it holds, its content drawn only once
 *  opened (so J and K do not step through rows nobody sees). `keep`: the name
 *  under which it stays as the user left it, for the way back from a row. */
export function Fold({ name, holds, label, keep, children }: { name: ReactNode; holds: string; label: string; keep?: string; children: ReactNode }) {
  const [open, setOpen] = useKept(keep, false);
  return (
    <section aria-label={label} className="rl-fold">
      <button type="button" className="rl-foldhead" aria-expanded={open} data-rl-item onClick={() => setOpen(!open)}>
        <b>{name}</b> <span className="rl-anote">{holds}</span>
      </button>
      {open && <div className="rl-foldbody">{children}</div>}
    </section>
  );
}

import { useState, type ReactNode } from "react";

/** One row that opens: its name and what it holds, its content drawn only once
 *  opened (so J and K do not step through rows nobody sees). */
export function Fold({ name, holds, label, children }: { name: ReactNode; holds: string; label: string; children: ReactNode }) {
  const [open, setOpen] = useState(false);
  return (
    <section aria-label={label} className="rl-fold">
      <button type="button" className="rl-foldhead" aria-expanded={open} data-rl-item onClick={() => setOpen((o) => !o)}>
        <b>{name}</b> <span className="rl-anote">{holds}</span>
      </button>
      {open && <div className="rl-foldbody">{children}</div>}
    </section>
  );
}

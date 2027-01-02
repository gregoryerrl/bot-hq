import { useState } from "react";
import { Link } from "react-router-dom";
import { cn } from "../lib/cn";
import { criticalHead, type Critical, type CriticalStep } from "./critical";
import { relayCardPath, relayChatPath, relaySessionPath } from "./shellSetting";

const STEP_LABEL: Record<CriticalStep["kind"], string> = {
  card: "Open the card",
  driver: "Open its chat",
  session: "Open the session",
};

export const STEP_PATH: Record<CriticalStep["kind"], (id: string) => string> = {
  card: (id) => relayCardPath(id),
  driver: relayChatPath,
  session: relaySessionPath,
};

/** What is critical, in one line; its list, each with the way to it, opens on
 *  the user's click only. */
export function CriticalStrip({ critical }: { critical: Critical }) {
  const { rows, unread } = critical;
  const [open, setOpen] = useState(false);
  const { words, first } = criticalHead(critical);
  const some = rows.length > 0 || unread.length > 0;
  // A list that emptied is closed: the next row must not open it by itself.
  if (open && !some) setOpen(false);
  return (
    <section
      className={cn("rl-critical", rows.some((r) => r.counted) && "rl-counted")}
      aria-label="Critical"
      onKeyDown={(e) => e.key === "Escape" && setOpen(false)}
    >
      <button
        type="button"
        className="rl-crithead"
        aria-expanded={open && some}
        disabled={!some}
        title={[words, first].filter(Boolean).join(" — ")}
        onClick={() => setOpen(!open)}
      >
        <b>{words}</b>
        {first && <span>{first}</span>}
      </button>
      {open && some && (
        <div className="rl-critlist">
          <ul>
            {rows.map((r) => (
              <li key={r.key} className={r.counted ? undefined : "rl-named"}>
                <span>
                  {r.title && <b>{r.title}: </b>}
                  {r.what}
                </span>
                {r.step && (
                  <Link to={STEP_PATH[r.step.kind](r.step.id)} onClick={() => setOpen(false)}>
                    {STEP_LABEL[r.step.kind]}
                  </Link>
                )}
              </li>
            ))}
          </ul>
          {unread.length > 0 && (
            <p className="rl-alert" role="alert">
              Could not be read: {unread.join(", ")}. Something critical may be missing here.
            </p>
          )}
        </div>
      )}
    </section>
  );
}

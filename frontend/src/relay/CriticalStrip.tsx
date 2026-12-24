import { useState } from "react";
import { Link } from "react-router-dom";
import { cn } from "../lib/cn";
import { criticalHead, type Critical, type CriticalStep } from "./critical";
import { relaySessionPath } from "./shellSetting";

const STEP_LABEL: Record<CriticalStep["kind"], string> = {
  card: "Open the card",
  driver: "Open its chat",
  session: "Open the session",
};

/** What is critical, at the top of the Driver radio: one line of one height,
 *  also when there is nothing, and the whole list over what stands below it
 *  while the user holds it open. So what comes or goes here moves nothing, an
 *  open card's buttons least of all. `onGo` tunes the radio to a card or a
 *  Driver. */
export function CriticalStrip({ critical, onGo }: { critical: Critical; onGo: (step: CriticalStep) => void }) {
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
                {r.step?.kind === "session" ? (
                  <Link to={relaySessionPath(r.step.id)} onClick={() => setOpen(false)}>
                    {STEP_LABEL.session}
                  </Link>
                ) : (
                  r.step && (
                    <button
                      type="button"
                      className="rl-soft"
                      onClick={() => {
                        setOpen(false);
                        onGo(r.step!);
                      }}
                    >
                      {STEP_LABEL[r.step.kind]}
                    </button>
                  )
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

/** The same line on the Desk; the list is the radio's. */
export function CriticalLine({ critical }: { critical: Critical }) {
  const { words, first } = criticalHead(critical);
  return (
    <p
      className={cn("rl-critline", critical.rows.some((r) => r.counted) && "rl-counted")}
      role="status"
      title={[words, first].filter(Boolean).join(" — ")}
    >
      <b>{words}</b>
      {first && ` — ${first}`}
    </p>
  );
}

import { Link } from "react-router-dom";
import { cn } from "../lib/cn";
import { criticalWords, type CriticalRow, type CriticalStep } from "./critical";
import { relaySessionPath } from "./shellSetting";

const STEP_LABEL: Record<CriticalStep["kind"], string> = {
  card: "Open the card",
  driver: "Write to it",
  session: "Open the session",
};

/** What is critical, at the top of the Driver radio: nothing at all while
 *  there is nothing to say. `onGo` tunes the radio to a card or a Driver. */
export function CriticalStrip({
  rows,
  unread,
  onGo,
}: {
  rows: CriticalRow[];
  unread: string[];
  onGo: (step: CriticalStep) => void;
}) {
  const words = criticalWords(rows);
  if (!words && unread.length === 0) return null;
  return (
    <section className={cn("rl-critical", rows.some((r) => r.counted) && "rl-counted")} aria-label="Critical">
      {words && <h3>{words}</h3>}
      <ul>
        {rows.map((r) => (
          <li key={r.key} className={r.counted ? undefined : "rl-named"}>
            <span>
              {r.title && <b>{r.title}: </b>}
              {r.what}
            </span>
            {r.step?.kind === "session" ? (
              <Link to={relaySessionPath(r.step.id)}>{STEP_LABEL.session}</Link>
            ) : (
              r.step && (
                <button type="button" className="rl-soft" onClick={() => onGo(r.step!)}>
                  {STEP_LABEL[r.step.kind]}
                </button>
              )
            )}
          </li>
        ))}
      </ul>
      {unread.length > 0 && (
        <p className="rl-alert" role="alert">
          No answer from {unread.join(", ")}: something critical may be missing here.
        </p>
      )}
    </section>
  );
}

/** The same on the Desk, in one line: the number and the first of them. */
export function CriticalLine({ rows }: { rows: CriticalRow[] }) {
  const first = rows.find((r) => r.counted);
  if (!first) return null;
  const n = rows.filter((r) => r.counted).length;
  return (
    <p className="rl-critline" role="status">
      <b>{n} critical</b> — {first.title && `${first.title}: `}
      {first.what}
      {n > 1 && "; the others stand at the top of the Driver radio"}
    </p>
  );
}

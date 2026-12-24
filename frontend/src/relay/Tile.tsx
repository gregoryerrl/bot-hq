import type { CSSProperties } from "react";
import { useNavigate } from "react-router-dom";
import { cn } from "../lib/cn";
import { formatShort } from "../lib/time";
import { cardLine, type Card } from "./cards";
import { MOVE_LABEL, refLabel, sessionNumbers, type Member, type WorkItem } from "./model";
import { Icon } from "./Pixels";
import { relayCardPath, relaySessionPath, relayTaskPath } from "./shellSetting";

/** Where a member opens: its Relay page (a session's, or a planner task's). */
export function memberPath(m: Member): string {
  return m.kind === "session" ? relaySessionPath(m.id) : relayTaskPath(m.project, m.id);
}

/** `n`: its number among the item's sessions, when there is more than one. */
const memberName = (m: Member, n?: number) =>
  m.kind === "session"
    ? `Session${n ? ` ${n}` : ""}${m.halted ? " · halted" : ""}`
    : `Task ${m.number}${m.held ? " · on hold" : ""}`;

const memberHint = (m: Member, n?: number) =>
  `${m.title} — ${m.reason}${m.kind === "session" && n ? ` (opened ${formatShort(m.openedAt)})` : ""}`;

/** One work item on the Desk. `tone` is its project's colour; `firstCard` the
 *  first card it has in the queue. */
export function Tile({ item, tone, firstCard }: { item: WorkItem; tone: string; firstCard?: Card }) {
  const navigate = useNavigate();
  // What is needed: the card's question before the count of cards.
  const line = firstCard ? cardLine(firstCard) : item.reason;
  const numbers = sessionNumbers(item.members);
  // The member the item's move comes from opens first.
  const lead = item.members.find((m) => m.move === item.move) ?? item.members[0];
  return (
    <article
      className={cn("rl-tile", `rl-${item.move}`)}
      style={{ "--project": tone } as CSSProperties}
      aria-label={item.title}
    >
      <div className="rl-tmeta">
        <span className="rl-proj">
          <i />
          {item.project === undefined ? "Reading the project…" : (item.project ?? "No project")}
        </span>
        {item.ref && <span>{refLabel(item.ref)}</span>}
        <b>{MOVE_LABEL[item.move]}</b>
      </div>
      <button
        type="button"
        className="rl-topic"
        data-rl-item
        title={item.title}
        onClick={() => navigate(memberPath(lead))}
      >
        {/* The clamp sits on this span: WebKit does not clamp a button. */}
        <span className="rl-clamp2">{item.title}</span>
      </button>
      <div className="rl-tileline rl-clamp2" title={firstCard ? `${item.reason}: ${line}` : line}>
        {line}
      </div>
      <div className="rl-tfoot">
        {item.members.map((m) => (
          <button
            key={m.kind === "session" ? m.id : `${m.project}:${m.number}`}
            type="button"
            className="rl-ajump"
            title={memberHint(m, m.kind === "session" ? numbers.get(m.id) : undefined)}
            onClick={() => navigate(memberPath(m))}
          >
            <i className={`rl-dot-${m.move}`} />
            {memberName(m, m.kind === "session" ? numbers.get(m.id) : undefined)}
          </button>
        ))}
        {item.move === "yours" &&
          (firstCard ? (
            <button
              type="button"
              className="rl-next"
              title="Opens the card in the Driver radio"
              onClick={() => navigate(relayCardPath(firstCard.choice_id))}
            >
              Answer <Icon name="arrow" />
            </button>
          ) : (
            <button type="button" className="rl-next" onClick={() => navigate(memberPath(lead))}>
              Open <Icon name="arrow" />
            </button>
          ))}
      </div>
    </article>
  );
}

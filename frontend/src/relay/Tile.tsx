import type { CSSProperties } from "react";
import { useNavigate } from "react-router-dom";
import { cn } from "../lib/cn";
import { MOVE_LABEL, refLabel, type Member, type WorkItem } from "./model";
import { Icon } from "./Pixels";
import { HOSTED_BASE, RELAY_BASE, relaySessionPath } from "./shellSetting";

/** Where a member opens: a session its Relay page, a task its classic page hosted inside Relay. */
export function memberPath(m: Member): string {
  return m.kind === "session"
    ? relaySessionPath(m.id)
    : `${HOSTED_BASE}/projects/${encodeURIComponent(m.project)}/tasks/${m.id}`;
}

const memberName = (m: Member) =>
  m.kind === "session"
    ? `Session${m.halted ? " · halted" : ""}`
    : `Task ${m.number}${m.held ? " · held" : ""}`;

/** One work item on the Desk. `tone` is its project's colour. */
export function Tile({ item, tone, firstCard }: { item: WorkItem; tone: string; firstCard?: string }) {
  const navigate = useNavigate();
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
        {item.title}
      </button>
      <div className="rl-tileline" title={item.reason}>
        {item.reason}
      </div>
      <div className="rl-tfoot">
        {item.members.map((m) => (
          <button
            key={m.kind === "session" ? m.id : `${m.project}:${m.number}`}
            type="button"
            className="rl-ajump"
            title={`${m.title} — ${m.reason}`}
            onClick={() => navigate(memberPath(m))}
          >
            <i className={`rl-dot-${m.move}`} />
            {memberName(m)}
          </button>
        ))}
        {item.move === "yours" &&
          (firstCard ? (
            <button
              type="button"
              className="rl-next"
              onClick={() => navigate(`${RELAY_BASE}/queue?card=${encodeURIComponent(firstCard)}`)}
            >
              Answer in the queue <Icon name="arrow" />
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

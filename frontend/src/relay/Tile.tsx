import type { CSSProperties } from "react";
import { useNavigate } from "react-router-dom";
import type { ActionItemView, SessionDriverView } from "../lib/bindings";
import { cn } from "../lib/cn";
import { docPreview } from "../lib/plainLine";
import { formatShort } from "../lib/time";
import { OnlyYouMark } from "./CardRow";
import { cardLine, type Card } from "./cards";
import { HELD, MOVE_LABEL, refLabel, sessionNumbers, type Member, type WorkItem } from "./model";
import { Icon } from "./Pixels";
import { relayCardPath, relaySessionPath, relayStationDocPath, relayTaskPath } from "./shellSetting";
import { When } from "./When";

/** Where a member opens: its Relay page (a session's, or a planner task's). */
export function memberPath(m: Member): string {
  return m.kind === "session" ? relaySessionPath(m.id) : relayTaskPath(m.project, m.id);
}

/** `n`: its number among the item's sessions, when there is more than one. */
const memberName = (m: Member, n?: number) =>
  m.kind === "session"
    ? `Session${n ? ` ${n}` : ""}${m.stopped ? ` · ${m.stopped}` : ""}`
    : `Task ${m.number}${m.held ? ` · ${HELD.toLowerCase()}` : ""}`;

const memberHint = (m: Member, n?: number) =>
  `${m.title} — ${m.reason}${m.kind === "session" && n ? ` (opened ${formatShort(m.openedAt)})` : ""}`;

/** One work item on the Desk. `tone` is its project's colour; `cards` its open
 *  cards in the queue's order: the first is told and opened; `docs` the open documents for the user of
 *  its sessions, the newest first; `said` the last message a Driver wrote into
 *  one; `taskDriver` what the Driver of its planner task is called;
 *  `forDocs` where the user asked for what is theirs: an item whose move is
 *  another's stands there for its documents, and its mark says so. */
export function Tile({
  item,
  tone,
  cards,
  docs,
  said,
  taskDriver,
  forDocs = false,
}: {
  item: WorkItem;
  tone: string;
  cards: Card[];
  docs: ActionItemView[];
  said?: SessionDriverView;
  taskDriver?: string;
  forDocs?: boolean;
}) {
  const navigate = useNavigate();
  const doc = docs[0];
  const firstCard = cards.at(0);
  // What is needed: the card's question before the count of cards.
  const line = firstCard ? cardLine(firstCard) : item.reason;
  const told = docPreview(said?.said ?? "");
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
        {/* One line, so that the titles of a row start at one height. */}
        <span className="rl-proj" title={item.project ?? undefined}>
          <i />
          <span>{item.project === undefined ? "Reading the project…" : (item.project ?? "No project")}</span>
        </span>
        {item.ref && <span className="rl-ref">{refLabel(item.ref)}</span>}
        {item.since && <When at={item.since} age className="rl-since" />}
        {/* Short, for one line: the tile's row below says whom they are for. */}
        <b>{forDocs && item.move !== "yours" ? `${docs.length} document${docs.length === 1 ? "" : "s"}` : MOVE_LABEL[item.move]}</b>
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
        {firstCard?.user_only_reason && (
          <>
            <OnlyYouMark />
            {" · "}
          </>
        )}
        {line}
      </div>
      {!firstCard?.user_only_reason && cards.some((c) => c.user_only_reason) && (
        <div className="rl-tilenote">
          Another of its cards: <OnlyYouMark />
        </div>
      )}
      {told && (
        // Two lines: a Driver's message often opens with who writes, and when.
        <div className="rl-tilenote rl-clamp2" title={told}>
          Its Driver, <When at={said!.said_at!} age />: {told}
        </div>
      )}
      {taskDriver && (
        <div className="rl-tilenote" title={taskDriver}>
          Its task is directed by {taskDriver}
        </div>
      )}
      {doc && (
        <button
          type="button"
          className="rl-tilenote rl-tiledoc"
          title={`${doc.slug}: ${docPreview(doc.first_line)} — opens in the Driver radio`}
          onClick={() => navigate(relayStationDocPath(doc.id))}
        >
          {/* The name is what is cut, never how many more there are. */}
          <span>Document for you: </span>
          <b>{doc.slug}</b>
          {docs.length > 1 && <span> and {docs.length - 1} more</span>}
        </button>
      )}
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

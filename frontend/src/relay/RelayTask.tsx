import { Link, useParams } from "react-router-dom";
import { TaskPage } from "../app/TaskPage";
import type { TaskView } from "../lib/bindings";
import { sightWords } from "../lib/nativeTasks";
import { BackLink } from "./BackLink";
import { HELD, taskStateWord } from "./model";
import { HOSTED_BASE, relayChatPath } from "./shellSetting";
import { useTaskDrivers } from "./useRelayData";

const classicTaskPath = (project: string, task: string) =>
  `${HOSTED_BASE}/projects/${encodeURIComponent(project)}/tasks/${encodeURIComponent(task)}`;

/** The task in Relay's look: what it is, where it stands, and the ways to the classic pages. */
function RelayTaskHeader({ row, project, task }: { row: TaskView | null; project: string; task: string }) {
  const sight = row?.run ? sightWords(row.run) : null;
  const driverOf = useTaskDrivers();
  const driver = row ? driverOf(project, row.id) : undefined;
  return (
    <header className="rl-taskhead">
      <BackLink />
      <div className="rl-sesstitle">
        <h2>{row ? `#${row.number} ${row.title}` : `Task ${task}`}</h2>
        <span className="rl-achip">{project}</span>
        {row && <span className="rl-achip">{taskStateWord(row)}</span>}
        {row?.hold && <span className="rl-achip">{HELD}</span>}
        {row?.archived_at && <span className="rl-achip">Archived</span>}
        <Link className="rl-sessclassic" to={classicTaskPath(project, task)}>
          Open the classic page
        </Link>
      </div>
      {sight && (
        <p className="rl-sessline">
          Its session: {sight.label}
          {sight.detail ? ` — ${sight.detail}` : ""}
        </p>
      )}
      {driver && (
        <p className="rl-sessline">
          Directed by <Link to={relayChatPath(driver.id)}>{driver.title}</Link>
        </p>
      )}
      <p className="rl-sessline">
        <Link to={`${HOSTED_BASE}/projects/${encodeURIComponent(project)}`}>The project&apos;s planner</Link>
      </p>
    </header>
  );
}

/**
 * Relay's page for one planner task (`/relay/tasks/:project/:task`): Relay's
 * header over the classic task page's own body — its reads, controls, guards
 * and confirmations are that page's, one implementation, drawn in Relay's
 * palette by the `rl-skin` mapping in relay.css (colours and type only). The
 * task's terminal and everything else the classic page offers
 * are there; "Open the classic page" shows it whole.
 */
export function RelayTask() {
  const { task = "" } = useParams<{ project: string; task: string }>();
  return (
    <div className="rl-task rl-hosted rl-skin">
      <TaskPage header={(row, project) => <RelayTaskHeader row={row} project={project} task={task} />} />
    </div>
  );
}

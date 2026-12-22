import { useQueries } from "@tanstack/react-query";
import { invoke } from "@tauri-apps/api/core";
import { useState } from "react";
import { Link } from "react-router-dom";
import { errorMessage, useTauriQuery } from "../hooks/useInvoke";
import type { ClFileContentView, ProjectView, SessionInfo, TaskView } from "../lib/bindings";
import { sightWords, statusWord, tasksByStatus } from "../lib/nativeTasks";
import { formatTimestamp } from "../lib/time";
import { JournalView, useJournal } from "./Journal";
import { HOSTED_BASE } from "./shellSetting";
import { readState, useNativeBoards } from "./useRelayData";

/** Closed sessions drawn at a time (the read itself is whole). */
export const CLOSED_STEP = 50;
const FOCUS_FILE = "focus.md";
const JOURNAL_START = { sinceId: 0 };

const sessionPath = (id: string) => `${HOSTED_BASE}/sessions/${encodeURIComponent(id)}`;
const taskPath = (project: string, task: TaskView) =>
  `${HOSTED_BASE}/projects/${encodeURIComponent(project)}/tasks/${task.id}`;

/** A focus.md scope and the ⛔ lines under it, each as the file has it. */
export interface FocusScope {
  heading: string | null;
  bounds: string[];
}

/**
 * The scope headings (`## `) of a focus.md and the lines that carry ⛔,
 * verbatim and in the file's order: no summary, nothing reworded. ⛔ lines
 * before the first scope heading stand under `heading: null`.
 */
export function focusOutline(content: string): FocusScope[] {
  const out: FocusScope[] = [];
  let current: FocusScope | null = null;
  for (const line of content.split("\n")) {
    if (line.startsWith("## ")) {
      current = { heading: line.slice(3).trim(), bounds: [] };
      out.push(current);
    } else if (line.includes("⛔")) {
      if (!current) {
        current = { heading: null, bounds: [] };
        out.push(current);
      }
      current.bounds.push(line);
    }
  }
  return out;
}

const isNotFound = (e: unknown) => typeof e === "object" && e !== null && (e as { kind?: string }).kind === "NotFound";

/**
 * Records: the projects with their open scopes as focus.md states them, the
 * closed and archived sessions, every planner task, and the whole journal.
 * Each record opens on its classic page, hosted; nothing is excerpted into a
 * summary.
 */
export function Records() {
  const sessionRead = useTauriQuery<SessionInfo[]>("list_sessions");
  const titleOf = (id: string) => sessionRead.data?.find((s) => s.id === id)?.title || undefined;
  const journal = useJournal(JOURNAL_START);
  return (
    <div className="rl-agents rl-records">
      <h2>Records</h2>
      <section aria-labelledby="rl-rec-projects">
        <h3 id="rl-rec-projects">Projects</h3>
        <Projects />
      </section>
      <section aria-labelledby="rl-rec-sessions">
        <h3 id="rl-rec-sessions">Closed sessions</h3>
        <Closed />
      </section>
      <section aria-labelledby="rl-rec-tasks">
        <h3 id="rl-rec-tasks">Planner tasks</h3>
        <Tasks />
      </section>
      <section aria-labelledby="rl-rec-journal">
        <h3 id="rl-rec-journal">The journal</h3>
        <JournalView journal={journal} titleOf={titleOf} label="The whole journal" />
      </section>
    </div>
  );
}

function Projects() {
  const projects = useTauriQuery<ProjectView[]>("list_projects", {});
  const list = projects.data ?? [];
  const focus = useQueries({
    queries: list.map((p) => ({
      queryKey: ["cl_read_file", { project: p.name, filePath: FOCUS_FILE }],
      queryFn: () => invoke<ClFileContentView>("cl_read_file", { project: p.name, filePath: FOCUS_FILE }),
      retry: (n: number, e: unknown) => !isNotFound(e) && n < 1,
    })),
  });
  if (projects.isPending) return <p className="rl-empty">Reading the projects…</p>;
  if (projects.isError)
    return (
      <p className="rl-alert" role="alert">
        Could not read the projects: {errorMessage(projects.error)}
      </p>
    );
  if (list.length === 0) return <p className="rl-empty">No projects.</p>;
  return (
    <>
      <p className="rl-note">
        Each project's open scopes and their ⛔ lines, as its focus.md has them. The whole file is in the{" "}
        <Link to={`${HOSTED_BASE}/cl`}>Context Library</Link>.
      </p>
      {list.map((p, i) => {
        const f = focus[i];
        return (
          <section key={p.name} className="rl-aproject" aria-label={`Project ${p.name}`}>
            <h4>{p.display_name || p.name}</h4>
            {f?.isPending && <p className="rl-empty">Reading its focus.md…</p>}
            {f?.isError &&
              (isNotFound(f.error) ? (
                <p className="rl-empty">No focus.md: no open scope is recorded.</p>
              ) : (
                <p className="rl-alert" role="alert">
                  Could not read its focus.md: {errorMessage(f.error)}
                </p>
              ))}
            {f?.data && <Focus file={f.data} />}
          </section>
        );
      })}
    </>
  );
}

function Focus({ file }: { file: ClFileContentView }) {
  const scopes = focusOutline(file.content);
  return (
    <>
      {file.truncated && (
        <p className="rl-note">The file is larger than the read's 1 MB: only its first 1 MB is outlined here.</p>
      )}
      {scopes.length === 0 && <p className="rl-empty">Its focus.md holds no scope heading.</p>}
      <ul className="rl-scopes">
        {scopes.map((s, i) => (
          <li key={i}>
            {s.heading !== null && <b>{s.heading}</b>}
            {s.bounds.map((line, j) => (
              <pre key={j} className="rl-evdetail">
                {line}
              </pre>
            ))}
          </li>
        ))}
      </ul>
    </>
  );
}

function Closed() {
  const read = useTauriQuery<SessionInfo[]>("list_closed_sessions");
  const [shown, setShown] = useState(CLOSED_STEP);
  if (read.isPending) return <p className="rl-empty">Reading the closed sessions…</p>;
  if (read.isError)
    return (
      <p className="rl-alert" role="alert">
        Could not read the closed sessions: {errorMessage(read.error)}
      </p>
    );
  const all = read.data ?? [];
  if (all.length === 0) return <p className="rl-empty">No closed sessions.</p>;
  return (
    <>
      <ul>
        {all.slice(0, shown).map((s) => (
          <li key={s.id}>
            <Link to={sessionPath(s.id)} className="rl-arow" data-rl-item>
              <span className="rl-atitle">{s.title || "Untitled session"}</span>
              {s.archived && <span className="rl-achip">Archived</span>}
              <span className="rl-anote">{s.closed_at ? `closed ${formatTimestamp(s.closed_at)}` : ""}</span>
            </Link>
          </li>
        ))}
      </ul>
      {all.length > shown && (
        <button type="button" className="rl-soft" onClick={() => setShown((n) => n + CLOSED_STEP)}>
          {all.length - shown} more
        </button>
      )}
    </>
  );
}

function Tasks() {
  const native = useNativeBoards();
  const reads = readState(native.reads);
  if (reads.state === "loading") return <p className="rl-empty">Reading the planner…</p>;
  const boards = native.boards.filter((b) => b.tasks.length > 0);
  return (
    <>
      {reads.state === "failed" && (
        <p role="alert" className="rl-alert">
          Could not read {reads.what.join(", ")}; those tasks are not shown.
        </p>
      )}
      {reads.state === "ready" && boards.length === 0 && <p className="rl-empty">No planner tasks.</p>}
      {boards.map((b) => (
        <section key={b.project.project} className="rl-aproject" aria-label={`Tasks of ${b.project.project}`}>
          <h4>{b.project.project}</h4>
          {tasksByStatus(b.tasks).map((g) => (
            <div key={g.status} className="rl-agroup" data-state={g.status}>
              <h4>
                {g.heading} <b>{g.tasks.length}</b>
              </h4>
              <ul>
                {g.tasks.map((t) => {
                  const sight = t.run ? sightWords(t.run) : null;
                  return (
                    <li key={t.id}>
                      <Link to={taskPath(b.project.project, t)} className="rl-arow" data-rl-item>
                        <span className="rl-anum">#{t.number}</span>
                        <span className="rl-atitle">{t.title}</span>
                        <span className="rl-achip">{statusWord(t.status).label}</span>
                        {t.archived_at && <span className="rl-achip">Archived</span>}
                        {sight && <span className="rl-anote">{sight.label}</span>}
                      </Link>
                    </li>
                  );
                })}
              </ul>
            </div>
          ))}
        </section>
      ))}
    </>
  );
}

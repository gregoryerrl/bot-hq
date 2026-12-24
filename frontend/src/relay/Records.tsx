import { useQueries } from "@tanstack/react-query";
import { invoke } from "@tauri-apps/api/core";
import { useState, type ReactNode } from "react";
import { Link } from "react-router-dom";
import { errorMessage, useTauriQuery } from "../hooks/useInvoke";
import type { ClFileContentView, ProjectView, SessionInfo, TaskView } from "../lib/bindings";
import { sightWords } from "../lib/nativeTasks";
import { formatTimestamp } from "../lib/time";
import { JournalView, useJournal } from "./Journal";
import { taskGroups } from "./model";
import { HOSTED_BASE, relaySessionPath, relayTaskPath } from "./shellSetting";
import { readState, useNativeBoards } from "./useRelayData";

/** Closed sessions drawn at a time (the read itself is whole). */
export const CLOSED_STEP = 50;
const FOCUS_FILE = "focus.md";
const WHOLE_JOURNAL = { sinceAt: null };

const sessionPath = relaySessionPath;
const taskPath = (project: string, task: TaskView) => relayTaskPath(project, task.id);

/** A focus.md scope and the ⛔ lines under it, each as the file has it. */
export interface FocusScope {
  heading: string | null;
  bounds: string[];
}

/** A heading with a day in it: an entry of a log kept in the file, not a scope. */
const DATED =
  /\b20\d\d-\d\d(-\d\d)?\b|\b(Jan(uary)?|Feb(ruary)?|Mar(ch)?|Apr(il)?|May|June?|July?|Aug(ust)?|Sept?(ember)?|Oct(ober)?|Nov(ember)?|Dec(ember)?)\.? \d/;
/** A heading that bounds the scope above it: what is under it is its bounds. */
const BOUNDARY = /^\W*⛔|\bnot (in )?this scope\b/i;

/**
 * The scope headings (`## `) of a focus.md and what bounds each — its ⛔ lines,
 * and all of a "not this scope" section — verbatim and in the file's order: no
 * summary, nothing reworded. Bounds before the first scope stand under
 * `heading: null`. Headings with a day in them are log entries: they and what
 * is under them are counted (`dated`), not listed. Fenced text holds no heading.
 */
export function focusOutline(content: string): { scopes: FocusScope[]; dated: number } {
  const scopes: FocusScope[] = [];
  let dated = 0;
  let inside: "scope" | "bounds" | "dated" = "scope";
  let fenced = false;
  const bound = (line: string) => {
    if (scopes.length === 0) scopes.push({ heading: null, bounds: [] });
    scopes[scopes.length - 1].bounds.push(line);
  };
  for (const line of content.split("\n")) {
    if (/^\s*(```|~~~)/.test(line)) fenced = !fenced;
    if (!fenced && line.startsWith("## ")) {
      const heading = line.slice(3).trim();
      if (BOUNDARY.test(heading)) {
        inside = "bounds";
        bound(heading);
      } else if (DATED.test(heading)) {
        inside = "dated";
        dated += 1;
      } else {
        inside = "scope";
        scopes.push({ heading, bounds: [] });
      }
    } else if (inside === "bounds" ? line.trim() !== "" : inside === "scope" && line.includes("⛔")) {
      bound(line);
    }
  }
  return { scopes, dated };
}

const count = (n: number, one: string, many = `${one}s`) => `${n} ${n === 1 ? one : many}`;

/** What a project's collapsed row says of its focus.md. */
function outlineWords({ scopes, dated }: ReturnType<typeof focusOutline>): string {
  const named = scopes.filter((s) => s.heading !== null).length;
  const parts = [named ? count(named, "scope") : "no scope heading"];
  if (dated > 0) parts.push(count(dated, "dated entry", "dated entries"));
  return parts.join(" · ");
}

const isNotFound = (e: unknown) => typeof e === "object" && e !== null && (e as { kind?: string }).kind === "NotFound";

/**
 * Records: the projects with their open scopes as focus.md states them, the
 * closed and archived sessions, every planner task, and the whole journal from
 * its newest row, with a button to each part. Projects are drawn collapsed.
 * Each record opens on its own page; nothing is excerpted into a summary.
 */
export function Records() {
  const sessionRead = useTauriQuery<SessionInfo[]>("list_sessions");
  const titleOf = (id: string) => sessionRead.data?.find((s) => s.id === id)?.title || undefined;
  const journal = useJournal(WHOLE_JOURNAL);
  const parts: [string, string, ReactNode][] = [
    ["rl-rec-projects", "Projects", <Projects />],
    ["rl-rec-sessions", "Closed sessions", <Closed />],
    ["rl-rec-tasks", "Planner tasks", <Tasks />],
    [
      "rl-rec-journal",
      "The journal",
      <JournalView journal={journal} titleOf={titleOf} label="The whole journal" />,
    ],
  ];
  const goTo = (id: string) => {
    const heading = document.getElementById(id);
    heading?.scrollIntoView();
    heading?.focus({ preventScroll: true });
  };
  return (
    <div className="rl-agents rl-records">
      <header className="rl-rechead">
        <h2>Records</h2>
        <nav className="rl-span" aria-label="Parts of this page">
          {parts.map(([id, title]) => (
            <button key={id} type="button" onClick={() => goTo(id)}>
              {title}
            </button>
          ))}
        </nav>
      </header>
      {parts.map(([id, title, body]) => (
        <section key={id} aria-labelledby={id}>
          <h3 id={id} tabIndex={-1}>
            {title}
          </h3>
          {body}
        </section>
      ))}
    </div>
  );
}

/** One project's row: its name and what it holds, drawn whole once opened (so
 *  J and K do not step through rows nobody sees). */
function Fold({ name, holds, label, children }: { name: string; holds: string; label: string; children: ReactNode }) {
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
  const bare = list.filter((_, i) => focus[i]?.isError && isNotFound(focus[i].error)).map((p) => p.display_name || p.name);
  return (
    <>
      <p className="rl-note">
        Each project's open scopes and their ⛔ lines, as its focus.md has them. The whole file is in the{" "}
        <Link to={`${HOSTED_BASE}/cl`}>Context Library</Link>.
      </p>
      {list.map((p, i) => {
        const f = focus[i];
        const name = p.display_name || p.name;
        if (f?.isError)
          return isNotFound(f.error) ? null : (
            <p key={p.name} className="rl-alert" role="alert">
              Could not read the focus.md of {name}: {errorMessage(f.error)}
            </p>
          );
        if (!f?.data)
          return (
            <p key={p.name} className="rl-empty">
              Reading the focus.md of {name}…
            </p>
          );
        const outline = focusOutline(f.data.content);
        return (
          <Fold key={p.name} name={name} holds={outlineWords(outline)} label={`Project ${p.name}`}>
            <Focus file={f.data} outline={outline} />
          </Fold>
        );
      })}
      {bare.length > 0 && <p className="rl-note">No focus.md, so no open scope on record: {bare.join(", ")}.</p>}
    </>
  );
}

function Focus({ file, outline: { scopes, dated } }: { file: ClFileContentView; outline: ReturnType<typeof focusOutline> }) {
  return (
    <>
      {file.truncated && (
        <p className="rl-note">The file is larger than the read's 1 MB: only its first 1 MB is outlined here.</p>
      )}
      {scopes.length === 0 && <p className="rl-empty">Its focus.md holds no scope heading.</p>}
      {dated > 0 && <p className="rl-note">Headings with a date are entries of a log and are not listed: {dated}.</p>}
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
        <Fold
          key={b.project.project}
          name={b.project.project}
          holds={count(b.tasks.length, "task")}
          label={`Tasks of ${b.project.project}`}
        >
          {taskGroups(b.tasks).map((g) => (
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
                        {t.archived_at && <span className="rl-achip">Archived</span>}
                        {sight && <span className="rl-anote">{sight.label}</span>}
                      </Link>
                    </li>
                  );
                })}
              </ul>
            </div>
          ))}
        </Fold>
      ))}
    </>
  );
}

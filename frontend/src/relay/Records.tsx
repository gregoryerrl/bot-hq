import { useQueries } from "@tanstack/react-query";
import { invoke } from "@tauri-apps/api/core";
import { useState, type ReactNode } from "react";
import { Link } from "react-router-dom";
import { errorMessage, useTauriQuery } from "../hooks/useInvoke";
import type { ClFileContentView, ProjectView, SessionInfo, TaskView } from "../lib/bindings";
import { sightWords } from "../lib/nativeTasks";
import { LIBRARY_ROOT } from "./findModel";
import { Fold } from "./Fold";
import { InlineCode } from "./InlineCode";
import { JournalView, useJournal } from "./Journal";
import { taskGroups } from "./model";
import { NEWEST_CHARS, RelayMarkdown } from "./RelayMarkdown";
import { HOSTED_BASE, relaySessionPath, relayTaskPath } from "./shellSetting";
import { projectWords, readState, useControllers, useDirectedSessions, useNativeBoards, useSessionProjects } from "./useRelayData";
import { When } from "./When";

/** Closed sessions drawn at a time (the read itself is whole). */
export const CLOSED_STEP = 50;
/** Dated entries of a focus.md drawn before the rest is asked for. */
export const DATED_SHOWN = 10;
const FOCUS_FILE = "focus.md";
const WHOLE_JOURNAL = { sinceAt: null };

const sessionPath = relaySessionPath;
const taskPath = (project: string, task: TaskView) => relayTaskPath(project, task.id);

/** A focus.md scope: what stands under its heading, as the file has it, and how
 *  many ⛔ lines are among it. */
export interface FocusScope {
  heading: string | null;
  text: string;
  bounds: number;
}

const DAY =
  "(?:\\b20\\d\\d-\\d\\d(?:-\\d\\d)?\\b|\\b(?:Jan(?:uary)?|Feb(?:ruary)?|Mar(?:ch)?|Apr(?:il)?|May|June?|July?|Aug(?:ust)?|Sept?(?:ember)?|Oct(?:ober)?|Nov(?:ember)?|Dec(?:ember)?)\\.? \\d)";
/** A heading with a day in it: an entry added on that day, which can replace
 *  what a scope says. The day a scope was opened on makes it no entry. */
const DATED = new RegExp(DAY);
const OPENED = new RegExp(`\\bopened (?:on )?${DAY}`, "gi");
const isDated = (heading: string) => DATED.test(heading.replace(OPENED, ""));
/** A heading that bounds the scope above it: it belongs to that scope. */
const BOUNDARY = /^\W*⛔|\bnot (in )?this scope\b/i;

/**
 * The scopes (`## `) of a focus.md, each with its whole text, verbatim and in
 * the file's order: no summary, nothing reworded. A "not this scope" section
 * is part of the scope above it. What stands before the first scope has
 * `heading: null`. Headings with a day in them, entries added to the file, are
 * kept apart (`dated`) in the same shape. Fenced text holds no heading.
 */
export function focusOutline(content: string): { scopes: FocusScope[]; dated: FocusScope[] } {
  const scopes: FocusScope[] = [];
  const dated: FocusScope[] = [];
  let fenced = false;
  let heading: string | null = null;
  let lines: string[] = [];
  let bounds = 0;
  const close = () => {
    // Its blank lines stay: its Markdown depends on them.
    const text = lines.join("\n").replace(/^(\s*\n)+|\s+$/g, "");
    if (heading !== null || text) (heading !== null && isDated(heading) ? dated : scopes).push({ heading, text, bounds });
    lines = [];
    bounds = 0;
  };
  for (const line of content.split("\n")) {
    if (/^\s*(```|~~~)/.test(line)) fenced = !fenced;
    const head = !fenced && line.startsWith("## ") ? line.slice(3).trim() : null;
    if (head !== null && !BOUNDARY.test(head)) {
      close();
      heading = head;
      continue;
    }
    if (head !== null || line.includes("⛔")) bounds++;
    lines.push(line);
  }
  close();
  return { scopes, dated };
}

/** The beginning of a scope's text, cut once it is longer than what is drawn of
 *  any document: at a paragraph, else a line, if one ends in its second half. */
export function firstPart(text: string, max = NEWEST_CHARS): { text: string; cut: boolean } {
  if (text.length <= max) return { text, cut: false };
  const at = [text.lastIndexOf("\n\n", max), text.lastIndexOf("\n", max)].find((i) => i > max / 2) ?? max;
  return { text: text.slice(0, at), cut: true };
}

const count = (n: number, one: string, many = `${one}s`) => `${n} ${n === 1 ? one : many}`;
const datedCount = (n: number) => count(n, "dated entry", "dated entries");

/** What a project's collapsed row says of its focus.md. */
function outlineWords({ scopes, dated }: ReturnType<typeof focusOutline>): string {
  const named = scopes.filter((s) => s.heading !== null).length;
  const parts = [named ? count(named, "scope") : "no scope heading"];
  if (dated.length > 0) parts.push(datedCount(dated.length));
  return parts.join(" · ");
}

const isNotFound = (e: unknown) => typeof e === "object" && e !== null && (e as { kind?: string }).kind === "NotFound";

/**
 * Records: the projects with their open scopes as focus.md states them, the
 * closed and archived sessions, every planner task, and the whole journal from
 * its newest row, with a button to each part and one to Find in record.
 * Projects are drawn collapsed.
 * Each record opens on its own page; nothing is excerpted into a summary.
 */
export function Records({ onFind }: { onFind?: (event: Event) => void }) {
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
        {onFind && (
          <button type="button" className="rl-soft" onClick={(e) => onFind(e.nativeEvent)}>
            Find in record <kbd>/</kbd>
          </button>
        )}
      </header>
      {parts.map(([id, title, body]) => (
        <section key={id} aria-labelledby={id} data-rl-list>
          <h3 id={id} tabIndex={-1}>
            {title}
          </h3>
          {body}
        </section>
      ))}
    </div>
  );
}

function Projects() {
  const projects = useTauriQuery<ProjectView[]>("list_projects", {});
  const drivers = useControllers().controllers.map((c) => c.session_id);
  // A Driver works in the projects of the sessions it directs too.
  const ids = [...new Set([...drivers, ...useDirectedSessions()])];
  const { projectOf } = useSessionProjects(ids);
  const driven = new Set(ids.map((id) => projectOf[id]));
  // The library's own root is listed beside the projects; it is none, and has no scopes.
  const all = (projects.data ?? []).filter((p) => p.name !== LIBRARY_ROOT);
  // What a Driver works on now is looked for first; each part keeps its order.
  const list = [...all.filter((p) => driven.has(p.name)), ...all.filter((p) => !driven.has(p.name))];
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
        Each project's open scopes, as its focus.md has them; ⛔ marks what is not part of one. The whole file is in the{" "}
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
  const [all, setAll] = useState(false);
  // An entry is added at the file's end: the last one first.
  const newest = keyed(dated).reverse();
  const hidden = all ? 0 : Math.max(0, newest.length - DATED_SHOWN);
  return (
    <>
      {file.truncated && (
        <p className="rl-note">The file is larger than the read's 1 MB: only its first 1 MB is outlined here.</p>
      )}
      {!scopes.some((s) => s.heading !== null) && <p className="rl-empty">Its focus.md holds no scope heading.</p>}
      {scopes.length > 0 && newest.length > 0 && (
        <p className="rl-note">{datedCount(newest.length)} below can replace what is said here.</p>
      )}
      <Scopes of={keyed(scopes)} />
      {newest.length > 0 && (
        <>
          <p className="rl-note">
            {datedCount(newest.length)}, the last of the file first{scopes.length > 0 && ": they can replace what stands above"}.
          </p>
          <Scopes of={newest.slice(0, newest.length - hidden)} />
        </>
      )}
      {hidden > 0 && (
        <button type="button" className="rl-soft" onClick={() => setAll(true)}>
          {hidden} earlier
        </button>
      )}
    </>
  );
}

/** Scopes in the file's order, each with a key that stays its own when the file
 *  is written again and others come or go: its heading, counted among equals. */
function keyed(scopes: FocusScope[]): (FocusScope & { key: string })[] {
  const seen = new Map<string | null, number>();
  return scopes.map((s) => {
    const nth = (seen.get(s.heading) ?? 0) + 1;
    seen.set(s.heading, nth);
    return { ...s, key: `${nth} ${s.heading}` };
  });
}

/** One row for each scope, which opens to all the file says under it. */
function Scopes({ of }: { of: ReturnType<typeof keyed> }) {
  return (
    <ul>
      {of.map((s) => {
        const name = s.heading ?? "Before the first scope";
        return (
          <li key={s.key}>
            <Fold name={<InlineCode text={name} />} holds={s.bounds > 0 ? count(s.bounds, "⛔ line") : ""} label={name}>
              <ScopeText text={s.text} />
            </Fold>
          </li>
        );
      })}
    </ul>
  );
}

/** A scope's text; of a very long one its beginning, and the rest when asked. */
function ScopeText({ text }: { text: string }) {
  const [whole, setWhole] = useState(false);
  if (!text) return <p className="rl-note">Nothing stands under this heading.</p>;
  const part = whole ? { text, cut: false } : firstPart(text);
  return (
    <>
      <RelayMarkdown text={part.text} />
      {part.cut && (
        <button type="button" className="rl-soft" onClick={() => setWhole(true)}>
          Show the rest of it
        </button>
      )}
    </>
  );
}

function Closed() {
  const read = useTauriQuery<SessionInfo[]>("list_closed_sessions");
  const [shown, setShown] = useState(CLOSED_STEP);
  // Only the rows drawn: one read each.
  const { projectOf } = useSessionProjects((read.data ?? []).slice(0, shown).map((s) => s.id));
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
      <p className="rl-note">
        Every session here is closed. &quot;Archived&quot; marks one that was also put away when it closed; nothing in it
        differs, and Reopen on its page brings back either.
      </p>
      <ul>
        {all.slice(0, shown).map((s) => (
          <li key={s.id}>
            <Link to={sessionPath(s.id)} className="rl-arow rl-srow" data-rl-item>
              <span className="rl-atitle">{s.title || "Untitled session"}</span>
              <span className="rl-aproj">{projectWords(projectOf[s.id])}</span>
              <span>{s.archived && <span className="rl-achip">Archived</span>}</span>
              <span className="rl-anote">{s.closed_at && <>closed <When at={s.closed_at} /></>}</span>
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
                      <Link to={taskPath(b.project.project, t)} className="rl-arow rl-trow" data-rl-item>
                        <span className="rl-anum">#{t.number}</span>
                        <span className="rl-atitle">{t.title}</span>
                        <span>{t.archived_at && <span className="rl-achip">Archived</span>}</span>
                        <span className="rl-anote">{sight?.label}</span>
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

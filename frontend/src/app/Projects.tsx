import { Link } from "react-router-dom";
import { invoke } from "@tauri-apps/api/core";
import { useTauriQuery } from "../hooks/useInvoke";
import { usePlannerAction, usePlannerHealth } from "../hooks/usePlanner";
import { useState } from "react";
import type { NativeProjectView, ProjectPauseView, ProjectResumeView, ProjectView } from "../lib/bindings";
import { PAUSE_ALL_WORDS, describePause, describeResume, pauseNote, projectCounts, pushWords, type Outcome } from "../lib/nativeTasks";
import { ConfirmDialog } from "../components/ConfirmDialog";
import { MenuBarPreference } from "../components/MenuBarPreference";
import { NoteLines, OutcomeStrip } from "../components/PlannerParts";
import { RelativeTime } from "../components/RelativeTime";
import { Button } from "../components/ui/Button";
import { Card, CardTitle } from "../components/ui/Card";

// ============================================================================
// Projects — the planner's first screen: the projects whose tasks run as
// Claude Code's own sessions, and the registered projects that could.
//
// A project is enabled by making its native checkout: a clone of the remote
// of the repository bot-hq keeps for it, apart from the user's own checkout.
// That can take a while and can fail; both are said.
// ============================================================================

export function Projects() {
  const { health, ready, notice } = usePlannerHealth();
  const enabled = useTauriQuery<NativeProjectView[]>("native_projects", {}, { enabled: ready });
  const registry = useTauriQuery<ProjectView[]>("list_projects", {});
  const action = usePlannerAction();

  const names = new Set((enabled.data ?? []).map((p) => p.project));
  const others = ready && enabled.data ? (registry.data ?? []).filter((p) => !names.has(p.name)) : [];
  const push = pushWords(health?.library_push ?? null);

  // Every enabled project at once: before a change of network, for one. Each project's own
  // answer is kept; the headline says "every session seen stopped" only when each of them did.
  const [askingAll, setAskingAll] = useState(false);
  const pausedWithAll = (enabled.data ?? []).filter((p) => p.paused_by?.endsWith(":all")).length;
  const notPaused = (enabled.data ?? []).filter((p) => p.paused_at === null).length;
  const pauseAll = () => {
    setAskingAll(false);
    return action.run(
      "Pausing every project",
      async () => {
        try {
          return await invoke<ProjectPauseView[]>("native_pause_all", {});
        } finally {
          void enabled.refetch();
        }
      },
      (all): Outcome => {
        const each = all.map(describePause);
        const quiet = all.every((one) => one.quiet);
        return {
          tone: quiet ? "success" : "warning",
          headline: all.length === 0 ? "No project was left to pause" : quiet ? "Every project is paused, and every session of their tasks was seen stopped" : "The projects are paused, but not every session is confirmed stopped",
          code: null,
          lines: each.flatMap((one) => [one.headline, ...one.lines.slice(0, -1)]).concat(
            all.length === 0 ? [] : ["That is of these projects' native tasks only: not the Drivers' own conversations or voice links, and not classic sessions."],
          ),
        };
      },
    );
  };
  const resumeAll = () =>
    action.run(
      "Resuming every project",
      async () => {
        try {
          return await invoke<ProjectResumeView[]>("native_resume_all", {});
        } finally {
          void enabled.refetch();
        }
      },
      (all): Outcome => {
        const each = all.map(describeResume);
        return {
          tone: each.some((one) => one.tone === "warning") ? "warning" : "success",
          headline: all.length === 0 ? "No project was paused with every project" : "The projects that were paused together are resumed",
          code: null,
          lines: each.flatMap((one) => [one.headline, ...one.lines]),
        };
      },
    );

  const enable = (project: string) =>
    action.run(
      `Enabling ${project}`,
      () => invoke<null>("native_project_enable", { project }),
      () => ({
        tone: "success" as const,
        headline: `${project} is enabled`,
        code: null,
        lines: ["Its native checkout is made. Its tasks are the files under tasks/ in its library."],
      }),
    );

  return (
    <div className="mx-auto h-full max-w-3xl overflow-y-auto overflow-x-hidden px-6 py-6">
      <header className="mb-6">
        <h2 className="font-headline-lg text-headline-lg">Projects</h2>
        <p className="mt-1 font-body-md text-body-md text-on-surface-variant">
          Each project's tasks, run as Claude Code sessions of their own.
        </p>
      </header>

      {notice && (
        <div className="mb-4">
          <OutcomeStrip outcome={notice} />
        </div>
      )}
      {action.outcome && (
        <div className="mb-4">
          <OutcomeStrip outcome={action.outcome} onDismiss={action.dismiss} />
        </div>
      )}

      {ready && enabled.isError && (
        <div className="mb-4">
          <OutcomeStrip
            outcome={{ tone: "error", headline: "The projects could not be read", code: null, lines: [enabled.error.message] }}
          >
            <Button size="sm" onClick={() => void enabled.refetch()}>
              Try again
            </Button>
          </OutcomeStrip>
        </div>
      )}

      {/* An unreadable registry is not "no registered projects". */}
      {registry.isError && (
        <div className="mb-4">
          <OutcomeStrip
            outcome={{ tone: "error", headline: "The registered projects could not be read", code: null, lines: [registry.error.message] }}
          >
            <Button size="sm" onClick={() => void registry.refetch()}>
              Try again
            </Button>
          </OutcomeStrip>
        </div>
      )}

      {ready && enabled.data && enabled.data.length > 0 && (
        <div className="mb-3 flex flex-wrap items-center justify-between gap-2 rounded border border-outline-variant px-3 py-2">
          <span className="font-code-sm text-code-sm text-on-surface-variant">
            Pause every project's tasks (before a change of network, for one)
          </span>
          <div className="flex gap-2">
            <Button size="sm" disabled={action.busy !== null || notPaused === 0} onClick={() => setAskingAll(true)}>
              {action.busy === "Pausing every project" ? "Pausing…" : "Pause all"}
            </Button>
            <Button size="sm" variant="primary" disabled={action.busy !== null || pausedWithAll === 0} onClick={() => void resumeAll()}>
              {action.busy === "Resuming every project" ? "Resuming…" : "Resume all"}
            </Button>
          </div>
        </div>
      )}
      <ConfirmDialog
        open={askingAll}
        title="Pause every project's tasks?"
        message={PAUSE_ALL_WORDS}
        confirmLabel="Pause all"
        confirmVariant="danger"
        onConfirm={() => void pauseAll()}
        onCancel={() => setAskingAll(false)}
      />

      {ready && enabled.data && (
        <section className="mb-8 space-y-3" aria-label="Enabled projects">
          {enabled.data.length === 0 && (
            <p className="font-body-md text-body-md text-muted">No project is enabled yet.</p>
          )}
          {enabled.data.map((project) => (
            <Card key={project.project} className="bg-surface">
              <CardTitle>
                <Link to={`/projects/${encodeURIComponent(project.project)}`} className="text-primary hover:underline">
                  {project.project}
                </Link>
              </CardTitle>
              <p className="mt-1 font-code-sm text-code-sm text-on-surface-variant">{projectCounts(project)}</p>
              {pauseNote(project) && <NoteLines notes={[pauseNote(project)!]} className="mt-1" />}
              <p className="mt-1 break-words font-code-sm text-code-sm text-muted" title="Its native checkout">
                {project.checkout_path}
              </p>
            </Card>
          ))}
        </section>
      )}

      {others.length > 0 && (
        <section className="mb-8" aria-label="Projects that are not enabled">
          <h3 className="mb-2 font-headline-md text-headline-md">Not enabled</h3>
          <ul className="space-y-2">
            {others.map((project) => (
              <li
                key={project.name}
                className="flex flex-wrap items-center justify-between gap-3 rounded border border-outline-variant px-3 py-2"
              >
                <div className="min-w-0">
                  <div className="break-words font-body-md text-body-md text-on-surface">{project.name}</div>
                  <div className="break-words font-code-sm text-code-sm text-muted">
                    {project.working_repo_path ?? "It has no repository set, so it cannot be enabled."}
                  </div>
                </div>
                {project.working_repo_path && (
                  <Button size="sm" disabled={action.busy !== null} onClick={() => void enable(project.name)}>
                    {action.busy === `Enabling ${project.name}` ? "Making its checkout…" : "Enable"}
                  </Button>
                )}
              </li>
            ))}
          </ul>
        </section>
      )}

      {ready && (
        <footer className="border-t border-outline-variant pt-3 font-code-sm text-code-sm text-on-surface-variant">
          <span>{push.text}</span>
          {push.at && (
            <>
              {" "}
              <RelativeTime iso={push.at} />
            </>
          )}
          {push.summary && <span className="break-words text-muted"> · {push.summary}</span>}
          <span className="block text-muted">
            This is the whole library's last push, of any project's write. It says nothing about one file.
          </span>
        </footer>
      )}

      {/* The app's own preference, not the planner's: it is offered whatever the planner's standing. */}
      <MenuBarPreference />
    </div>
  );
}

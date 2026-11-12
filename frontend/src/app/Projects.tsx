import { Link } from "react-router-dom";
import { invoke } from "@tauri-apps/api/core";
import { useTauriQuery } from "../hooks/useInvoke";
import { usePlannerAction, usePlannerHealth } from "../hooks/usePlanner";
import type { NativeProjectView, ProjectView } from "../lib/bindings";
import { projectCounts, pushWords } from "../lib/nativeTasks";
import { MenuBarPreference } from "../components/MenuBarPreference";
import { OutcomeStrip } from "../components/PlannerParts";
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

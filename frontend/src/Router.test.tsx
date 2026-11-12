import type { ReactElement } from "react";
import { describe, expect, it, vi } from "vitest";
import { routes } from "./Router";
import { ProjectPlanner } from "./app/ProjectPlanner";
import { Projects } from "./app/Projects";
import { TaskPage } from "./app/TaskPage";

// The screens load xterm (through the terminal pane), which needs a canvas.
vi.mock("@xterm/xterm", () => ({ Terminal: vi.fn() }));
vi.mock("@xterm/addon-fit", () => ({ FitAddon: vi.fn() }));
vi.mock("@xterm/addon-webgl", () => ({ WebglAddon: vi.fn() }));
vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn() }));
vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn(async () => () => {}) }));

/** The screen a path of the shell leads to. */
const screenAt = (path: string) =>
  ((routes[0].children ?? []).find((route) => route.path === path)?.element as ReactElement | undefined)?.type;

describe("the route table", () => {
  it("leads to the planner's screens", () => {
    expect(screenAt("projects")).toBe(Projects);
    expect(screenAt("projects/:project")).toBe(ProjectPlanner);
    expect(screenAt("projects/:project/tasks/:task")).toBe(TaskPage);
  });
});

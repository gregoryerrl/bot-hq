import { createBrowserRouter, RouterProvider, type RouteObject } from "react-router-dom";
import { Shell } from "./app/Shell";
import { Dashboard } from "./app/Dashboard";
import { SessionView } from "./app/SessionView";
import { Settings } from "./app/Settings";
import { ContextLibrary } from "./app/ContextLibrary";
import { PluginManager } from "./app/PluginManager";
import { PluginPanel } from "./app/PluginPanel";
import { ProjectPlanner } from "./app/ProjectPlanner";
import { Projects } from "./app/Projects";
import { TaskPage } from "./app/TaskPage";
import { appRoutes } from "./relay/relayRoutes";

/** The route table: the shell, and the screen each path under it leads to. */
export const routes: RouteObject[] = [
  {
    path: "/",
    element: <Shell />,
    children: [
      { index: true, element: <Dashboard /> },
      { path: "sessions/:sessionId", element: <SessionView /> },
      { path: "settings", element: <Settings /> },
      { path: "cl", element: <ContextLibrary /> },
      { path: "plugins", element: <PluginManager /> },
      { path: "plugins/view/:pluginId", element: <PluginPanel /> },
      // The project planner (native tasks): the projects, one project's
      // tasks, one task.
      { path: "projects", element: <Projects /> },
      { path: "projects/:project", element: <ProjectPlanner /> },
      { path: "projects/:project/tasks/:task", element: <TaskPage /> },
    ],
  },
];

// The shell gate over both shells (Relay slice 1): `routes` above is the
// classic table, unchanged; `appRoutes` adds the `ui_shell` branch and Relay.
const router = createBrowserRouter(appRoutes(routes));

export function Router() {
  return <RouterProvider router={router} />;
}

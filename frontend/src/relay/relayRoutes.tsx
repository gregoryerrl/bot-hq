import { Navigate, type RouteObject } from "react-router-dom";
import { ShellGate } from "./ShellGate";
import { RelayErrorBoundary } from "./RelayErrorBoundary";
import { RelayApp } from "./RelayApp";

/**
 * The application's route table: the shell gate over both shells. `classic`
 * is the classic route table exactly as `Router.tsx` declares it; Relay lives
 * under `/relay`, and hosts the classic pages — imported unchanged — under
 * `/relay/classic` so a session, a task or Settings opens inside the Relay
 * frame and the classic links inside them keep working.
 */
export function appRoutes(classic: RouteObject[]): RouteObject[] {
  const classicPages = classic[0]?.children ?? [];
  return [
    {
      element: <ShellGate />,
      children: [
        ...classic,
        {
          path: "relay",
          element: (
            <RelayErrorBoundary>
              <RelayApp />
            </RelayErrorBoundary>
          ),
          children: [
            { index: true, element: <RelayHome /> },
            { path: "classic", children: classicPages },
            { path: "*", element: <Navigate to="/relay" replace /> },
          ],
        },
      ],
    },
  ];
}

function RelayHome() {
  return null;
}

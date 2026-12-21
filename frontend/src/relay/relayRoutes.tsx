import { lazy, Suspense } from "react";
import type { RouteObject } from "react-router-dom";
import { ShellGate } from "./ShellGate";
import { RelayErrorBoundary } from "./RelayErrorBoundary";

/**
 * Relay itself loads lazily, INSIDE its error boundary: nothing of Relay is
 * evaluated while the classic shell boots, so a Relay module that fails to
 * load or to initialise can only reach the boundary's plain "Back to the
 * classic UI" — never the classic shell (EYES, review of `48383e8`).
 */
const RelayApp = lazy(() => import("./RelayApp"));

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
          path: "relay/*",
          element: (
            <RelayErrorBoundary>
              <Suspense fallback={null}>
                <RelayApp classicPages={classicPages} />
              </Suspense>
            </RelayErrorBoundary>
          ),
        },
      ],
    },
  ];
}

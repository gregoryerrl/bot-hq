import { useQueryClient } from "@tanstack/react-query";
import { useState } from "react";
import { Navigate, Outlet, useNavigate, useRoutes, type RouteObject } from "react-router-dom";
import { errorMessage } from "../hooks/useInvoke";
import { cn } from "../lib/cn";
import { Desk } from "./Desk";
import { Queue } from "./Queue";
import { Radio } from "./Radio";
import "./relay.css";
import { UI_SHELL_QUERY_KEY, setUiShell } from "./shellSetting";
import { Ticker, useTickerFeed } from "./Ticker";
import { TopBar } from "./TopBar";

/** Rollback layer 2(a): Relay's own way back to the classic interface. */
export function useBackToClassic() {
  const queryClient = useQueryClient();
  const navigate = useNavigate();
  const [error, setError] = useState<string | null>(null);
  const back = async () => {
    setError(null);
    try {
      await setUiShell("classic");
      queryClient.setQueryData(UI_SHELL_QUERY_KEY, "classic");
      navigate("/", { replace: true });
    } catch (e) {
      setError(errorMessage(e));
    }
  };
  return { back, error };
}

/** A hosted classic page sits on the classic background, as it would at home. */
function Hosted() {
  return (
    <div className="rl-hosted bg-background text-on-surface">
      <Outlet />
    </div>
  );
}

/**
 * The Relay shell's frame and its pages (relative to `/relay`). The hosted
 * classic pages are the classic route table's own children, under `classic`,
 * imported unchanged.
 */
export default function RelayApp({ classicPages }: { classicPages: RouteObject[] }) {
  const { back, error } = useBackToClassic();
  const [calm, setCalm] = useState(false);
  useTickerFeed();
  const page = useRoutes([
    { index: true, element: <Desk /> },
    { path: "queue", element: <Queue /> },
    { path: "classic", element: <Hosted />, children: classicPages },
    { path: "*", element: <Navigate to="/relay" replace /> },
  ]);
  return (
    <div className={cn("relay", calm && "rl-calm")}>
      <TopBar calm={calm} onCalm={() => setCalm((c) => !c)} onBack={() => void back()} backError={error} />
      <div className="rl-main">
        <main className="rl-center">
          <div className="rl-scroll">{page}</div>
          <Ticker />
        </main>
        <aside className="rl-radio" aria-label="Project Drivers">
          <Radio />
        </aside>
      </div>
    </div>
  );
}

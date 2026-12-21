import { useQueryClient } from "@tanstack/react-query";
import { useState } from "react";
import { Navigate, Outlet, useNavigate, useRoutes, type RouteObject } from "react-router-dom";
import { errorMessage } from "../hooks/useInvoke";
import { cn } from "../lib/cn";
import "./relay.css";
import { UI_SHELL_QUERY_KEY, setUiShell } from "./shellSetting";
import { Ticker, useTickerFeed } from "./Ticker";
import { TopBar } from "./TopBar";
import { useNeeds } from "./useRelayData";
import { Vista } from "./Vista";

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

/** The Desk: the vista over the work (the work items come with the next
 *  commit). */
function DeskPage() {
  const { waiting } = useNeeds();
  return (
    <div className="rl-desk">
      <Vista waiting={waiting.length} />
    </div>
  );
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
    { index: true, element: <DeskPage /> },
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
        <aside className="rl-radio" aria-label="Project Drivers" />
      </div>
    </div>
  );
}

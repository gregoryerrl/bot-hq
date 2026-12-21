import { useQueryClient } from "@tanstack/react-query";
import { useState } from "react";
import { Navigate, useNavigate, useRoutes, type RouteObject } from "react-router-dom";
import { errorMessage } from "../hooks/useInvoke";
import { UI_SHELL_QUERY_KEY, setUiShell } from "./shellSetting";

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

/**
 * The Relay shell's frame and its pages (relative to `/relay`). The hosted
 * classic pages are the classic route table's own children, under `classic`.
 */
export default function RelayApp({ classicPages }: { classicPages: RouteObject[] }) {
  const { back, error } = useBackToClassic();
  const page = useRoutes([
    { index: true, element: null },
    { path: "classic", children: classicPages },
    { path: "*", element: <Navigate to="/relay" replace /> },
  ]);
  return (
    <div className="relay">
      <header>
        <button type="button" onClick={() => void back()}>
          Back to the classic UI
        </button>
        {error && <span role="alert">Could not switch: {error}</span>}
      </header>
      <main>{page}</main>
    </div>
  );
}

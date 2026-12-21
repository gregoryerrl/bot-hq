import { Navigate, Outlet, useLocation } from "react-router-dom";
import { useTauriQuery } from "../hooks/useInvoke";
import { UI_SHELL_KEY, gateTarget, parseUiShell } from "./shellSetting";

/**
 * The one boot-time branch between the two shells (Relay slice 1). It reads
 * the `ui_shell` setting and, when the location belongs to the other shell,
 * moves it there — search, hash and navigation state included. Nothing else
 * of the classic shell changes: with the setting unset, `classic`, unknown or
 * unreadable, every classic path renders exactly as before.
 *
 * The read is the same `get_app_setting` query the classic Settings page
 * uses, so `configuration:changed` (a controller's `set_setting`) and
 * `session:resync` refetch it, and the window follows a rollback live.
 */
export function ShellGate() {
  const { data, isPending, isError } = useTauriQuery<string | null>("get_app_setting", {
    key: UI_SHELL_KEY,
  });
  const location = useLocation();
  // Wait for the first read rather than flash the wrong shell.
  if (isPending) return null;
  const shell = isError ? "classic" : parseUiShell(data);
  const target = gateTarget(shell, location);
  if (target !== null) return <Navigate to={target} replace state={location.state} />;
  return <Outlet />;
}

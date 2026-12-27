import { useCallback } from "react";
import { Link, parsePath, useLocation, useNavigate, type LinkProps, type NavigateOptions } from "react-router-dom";
import { gateTarget, RELAY_BASE } from "../relay/shellSetting";

/** Shared pages link straight to the shell gate's destination. Visiting the
 * classic path first would unmount the entire Relay frame for a redirect. */
function useClassicPath() {
  const { pathname } = useLocation();
  const relay = pathname === RELAY_BASE || pathname.startsWith(`${RELAY_BASE}/`);
  return useCallback((to: string, state: unknown) => {
    if (!relay || !to.startsWith("/")) return to;
    const { pathname = "/", search = "", hash = "" } = parsePath(to);
    return gateTarget("relay", { pathname, search, hash, state }) ?? to;
  }, [relay]);
}

export function ClassicLink({ to, ...props }: LinkProps & { to: string }) {
  const path = useClassicPath();
  return <Link {...props} to={path(to, props.state)} />;
}

export function useClassicNavigate() {
  const navigate = useNavigate();
  const path = useClassicPath();
  return useCallback((to: string, options?: NavigateOptions) =>
    navigate(path(to, options?.state), options), [navigate, path]);
}

import { Link } from "react-router-dom";
import { Settings } from "../app/Settings";
import { HOSTED_BASE } from "./shellSetting";

/**
 * Relay's Settings page (`/relay/settings`, `?tab=` as the classic page):
 * Relay's tab rail over the classic Settings panels themselves — one
 * implementation of every form, drawn on the classic background. The
 * classic Settings page stays reachable, hosted.
 */
export function RelaySettings() {
  return (
    <div className="rl-settings">
      <header className="rl-setthead">
        <h2>Settings</h2>
        <Link className="rl-sessclassic" to={`${HOSTED_BASE}/settings`}>
          Open the classic page
        </Link>
      </header>
      <div className="rl-settbody rl-hosted bg-background text-on-surface">
        <Settings rail="relay" />
      </div>
    </div>
  );
}

import { Link } from "react-router-dom";
import { Settings } from "../app/Settings";
import { HOSTED_BASE } from "./shellSetting";

/**
 * Relay's Settings page (`/relay/settings`, `?tab=` as the classic page):
 * Relay's tab rail over the classic Settings panels themselves — one
 * implementation of every form, in Relay's palette (`rl-skin`). The classic
 * Settings page stays reachable, hosted.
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
      <div className="rl-settbody rl-hosted rl-skin">
        <Settings rail="relay" />
      </div>
    </div>
  );
}

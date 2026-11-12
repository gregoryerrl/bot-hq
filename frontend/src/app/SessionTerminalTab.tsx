import { useCallback } from "react";
import { invoke } from "@tauri-apps/api/core";
import type { TerminalOpenView } from "../lib/bindings";
import { TerminalPane } from "../components/TerminalPane";

// ============================================================================
// SessionTerminalTab — the session container's "Terminal" subtab: the
// terminal pane over the session's PTY (core/terminal.rs). The shell runs in
// the session's working repo — the same tree the agents mutate — so the user
// can watch (and type) alongside agent-driven commands. Mounted on first
// activation and kept mounted after, so the buffer survives tab switches.
//
// The shell is kept under the session's id: `terminal_open` makes or finds
// it and returns its scrollback with where that ends in the shell's output,
// and the pane does the rest (`TerminalPane`).
// ============================================================================

export function SessionTerminalTab({
  sessionId,
  active,
}: {
  sessionId: string;
  /** Whether the Terminal subtab is the visible one. A hidden container
   * measures 0×0, so fitting is deferred until (re)activation. */
  active: boolean;
}) {
  const open = useCallback(async () => {
    const view = await invoke<TerminalOpenView>("terminal_open", { sessionId });
    return { key: sessionId, snapshot_b64: view.snapshot_b64, end: view.end, terminal: view.terminal };
  }, [sessionId]);
  // Keyed by the session: another session's shell is another pane.
  return <TerminalPane key={sessionId} open={open} knownKey={sessionId} active={active} label="Session terminal" />;
}

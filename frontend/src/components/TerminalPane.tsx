import { useEffect, useRef } from "react";
import { invoke } from "@tauri-apps/api/core";
import { Terminal } from "@xterm/xterm";
import { FitAddon } from "@xterm/addon-fit";
import { WebglAddon } from "@xterm/addon-webgl";
import "@xterm/xterm/css/xterm.css";
import { useTauriEvent } from "../hooks/useTauriEvent";
import { errorMessage } from "../hooks/useInvoke";
import { XTERM_THEME } from "../lib/xtermTheme";

// ============================================================================
// TerminalPane — an xterm.js view over one terminal of the app's registry
// (core/terminal.rs): a session's shell, or a task's own terminal client.
// Which terminal it is, is the caller's to say: `open` makes or finds it and
// answers with its key and a scrollback snapshot.
//
// Data flow: the snapshot (base64) is replayed first; live output arrives as
// coalesced `terminal:output` events (base64 chunks) carrying the key of the
// terminal they belong to; keystrokes go out through `terminal_input`; the
// fit addon reports geometry via `terminal_resize`. All three go by the key.
//
// One pane is one opening: mount it under a React `key` that changes when
// the terminal to show does. The terminal behind it outlives the pane, and
// is replayed through the snapshot on the next mount.
// ============================================================================

/** What an opening answers with: the terminal's key in the registry, and its
 *  scrollback so far. */
export interface TerminalOpening {
  key: string;
  snapshot_b64: string;
}

/**
 * The most chunks kept while the terminal's key is not known yet. Until the
 * opening answers, output of EVERY terminal is kept (whose it is cannot be
 * told), so the oldest is let go beyond this. A program that draws its whole
 * screen again on a resize (the pane reports its size right after opening)
 * recovers from a dropped chunk by itself.
 */
export const EARLY_OUTPUT_MAX = 4096;

function b64ToBytes(b64: string): Uint8Array {
  const bin = atob(b64);
  const bytes = new Uint8Array(bin.length);
  for (let i = 0; i < bin.length; i++) bytes[i] = bin.charCodeAt(i);
  return bytes;
}

export function TerminalPane({
  open,
  knownKey,
  active,
  label,
}: {
  /** Makes or finds the terminal. Called once per mount. */
  open: () => Promise<TerminalOpening>;
  /** The terminal's key, when the caller knows it before the opening answers
   * (a session's shell is kept under the session's id). Input and output go
   * by it from the first moment. */
  knownKey?: string;
  /** Whether the pane is the visible one. A hidden container measures 0×0,
   * so fitting is deferred until (re)activation. */
  active: boolean;
  /** The pane's accessible name. */
  label: string;
}) {
  const containerRef = useRef<HTMLDivElement>(null);
  const termRef = useRef<Terminal | null>(null);
  const fitRef = useRef<FitAddon | null>(null);
  const webglRef = useRef<WebglAddon | null>(null);
  const openRef = useRef(open);
  openRef.current = open;
  // The key output is read by and input is sent under. `null` until the
  // opening has said it, unless the caller knew it beforehand.
  const keyRef = useRef<string | null>(knownKey ?? null);
  // An opening that failed has no terminal: nothing is written for it.
  const failedRef = useRef(false);
  // Events that arrive before the snapshot replay finishes queue here, so
  // live chunks can't render ahead of the history they follow.
  const readyRef = useRef(false);
  const queueRef = useRef<{ key: string; bytes: Uint8Array }[]>([]);
  // True while xterm parses the snapshot. xterm answers the terminal queries
  // it reads (device attributes `ESC[c`, cursor position `ESC[6n`, the OSC
  // 10/11 colour queries a CLI like `gh` sends) through `onData`, and the
  // snapshot is HISTORY: each query in it was answered when it ran, or went
  // unanswered with no view open. Answering again on every remount typed
  // `ESC[?1;2c` and the like onto the shell's command line (the user's report,
  // reproduced with a captured tty). Nothing xterm emits during the replay is
  // sent to the PTY; live chunks queued behind it are answered as usual.
  const replayingRef = useRef(false);

  const fitAndReport = () => {
    const term = termRef.current;
    const fit = fitRef.current;
    if (!term || !fit) return;
    fit.fit();
    const key = keyRef.current;
    if (key === null) return;
    invoke("terminal_resize", {
      sessionId: key,
      cols: term.cols,
      rows: term.rows,
    }).catch(() => {
      // Terminal not up yet (or already gone) — the next open/resize catches up.
    });
  };

  // One terminal instance per mounted pane. Created on mount, disposed on
  // unmount; the terminal behind it outlives this component and is replayed
  // via the snapshot on the next mount.
  useEffect(() => {
    const el = containerRef.current;
    if (!el) return;
    const term = new Terminal({
      fontFamily: '"JetBrains Mono", ui-monospace, monospace',
      fontSize: 12,
      theme: XTERM_THEME,
      scrollback: 5000,
      cursorBlink: true,
    });
    const fit = new FitAddon();
    term.loadAddon(fit);
    term.open(el);
    termRef.current = term;
    fitRef.current = fit;
    // GPU-accelerated rendering for fast streaming output (agent build logs) —
    // xterm's DOM renderer is the slow path there. Load after open() so the
    // renderer is attached; on WebGL context loss dispose the addon and xterm
    // transparently falls back to the DOM renderer. If WebGL2 is unavailable
    // (older GPU, or the jsdom test env), the try/catch leaves the default DOM
    // renderer in place — identical behavior to before.
    try {
      const webgl = new WebglAddon();
      webgl.onContextLoss(() => {
        webgl.dispose();
        webglRef.current = null;
      });
      term.loadAddon(webgl);
      webglRef.current = webgl;
    } catch {
      // WebGL unavailable → DOM renderer (the default). Nothing to do.
    }
    keyRef.current = knownKey ?? null;
    failedRef.current = false;
    readyRef.current = false;
    replayingRef.current = false;
    queueRef.current = [];

    const send = (data: string) => {
      const key = keyRef.current;
      if (key === null) return;
      invoke("terminal_input", { sessionId: key, data }).catch(() => {
        // Dead terminal: the next opening makes it anew.
      });
    };
    const dataSub = term.onData((data) => {
      if (replayingRef.current) return;
      send(data);
    });
    // A key the user types while the replay runs: `onData` is muted then,
    // and `onKey` fires only for the keyboard, never for xterm's answers
    // (EYES, s-3158eb35). A paste during the replay is still dropped.
    const keySub = term.onKey(({ key }) => {
      if (!replayingRef.current) return;
      send(key);
    });

    let disposed = false;
    openRef
      .current()
      .then((opening) => {
        if (disposed) return;
        keyRef.current = opening.key;
        replayingRef.current = true;
        term.write(b64ToBytes(opening.snapshot_b64), () => {
          replayingRef.current = false;
          // Flush this terminal's live chunks that raced the replay, in
          // arrival order; what was kept of other terminals is let go.
          for (const chunk of queueRef.current) {
            if (chunk.key === opening.key) term.write(chunk.bytes);
          }
          queueRef.current = [];
          readyRef.current = true;
        });
        fitAndReport();
      })
      .catch((e) => {
        if (disposed) return;
        failedRef.current = true;
        queueRef.current = [];
        term.writeln(`[failed to open terminal: ${errorMessage(e)}]`);
      });

    return () => {
      disposed = true;
      dataSub.dispose();
      keySub.dispose();
      webglRef.current?.dispose();
      webglRef.current = null;
      term.dispose();
      termRef.current = null;
      fitRef.current = null;
    };
    // Once per mount: the caller remounts the pane for another terminal.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  useTauriEvent<{ session_id: string; data: string; seq: number }>(
    "terminal:output",
    (payload) => {
      if (failedRef.current) return;
      const key = keyRef.current;
      if (key !== null && payload.session_id !== key) return;
      const bytes = b64ToBytes(payload.data);
      if (!readyRef.current) {
        const queue = queueRef.current;
        queue.push({ key: payload.session_id, bytes });
        if (queue.length > EARLY_OUTPUT_MAX) queue.splice(0, queue.length - EARLY_OUTPUT_MAX);
      } else {
        termRef.current?.write(bytes);
      }
    },
    [],
  );

  // Re-fit when the pane becomes visible (hidden → active) and when the
  // container resizes while visible (split drag, window resize).
  useEffect(() => {
    if (!active) return;
    fitAndReport();
    const el = containerRef.current;
    if (!el) return;
    const ro = new ResizeObserver(() => fitAndReport());
    ro.observe(el);
    return () => ro.disconnect();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [active]);

  return <div ref={containerRef} aria-label={label} className="h-full w-full bg-surface px-2 pt-2" />;
}

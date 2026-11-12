import { useEffect, useRef } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import { Terminal } from "@xterm/xterm";
import { FitAddon } from "@xterm/addon-fit";
import { WebglAddon } from "@xterm/addon-webgl";
import "@xterm/xterm/css/xterm.css";
import { errorMessage } from "../hooks/useInvoke";
import type { TerminalOpenView } from "../lib/bindings";
import { step, type Chunk, type Cursor } from "../lib/terminalStream";
import { XTERM_THEME } from "../lib/xtermTheme";

// ============================================================================
// TerminalPane — an xterm.js view over one terminal of the app's registry
// (core/terminal.rs): a session's shell, or a task's own terminal client.
// Which terminal it is, is the caller's to say: `open` makes or finds it and
// answers with its key, a scrollback snapshot, and where that snapshot ends.
//
// Data flow: the snapshot (base64) is replayed first; live output arrives as
// coalesced `terminal:output` events (base64 chunks) carrying the key of the
// terminal they belong to; keystrokes go out through `terminal_input`; the
// fit addon reports geometry via `terminal_resize`. All three go by the key.
//
// **The snapshot and the events are places in one stream.** The backend keeps
// output for a later snapshot before it sends it on, so an event can hold
// bytes the snapshot holds too, or span its end. Each event says where it
// begins and which terminal it is of, the snapshot where it ends: what the
// pane does with a piece is `lib/terminalStream.ts`'s to say. The pane
//
// - listens for output BEFORE it opens the terminal, so nothing printed after
//   the snapshot has nowhere to arrive;
// - writes only what is new of a piece, so nothing is shown twice and no
//   terminal query is given to xterm a second time (xterm would answer it,
//   and the answer is typed into the program);
// - and when a piece is missing, reads the terminal anew (`terminal_snapshot`,
//   which makes and starts nothing) and shows it from that. It never writes
//   past a hole.
//
// One pane is one opening: mount it under a React `key` that changes when
// the terminal to show does. The terminal behind it outlives the pane, and
// is replayed through the snapshot on the next mount.
// ============================================================================

/** What an opening answers with: the terminal's key in the registry, its
 *  scrollback so far, where that ends in the terminal's output, and which
 *  terminal it is (`TerminalOpenView.end` / `.terminal`). */
export interface TerminalOpening {
  key: string;
  snapshot_b64: string;
  end: number;
  terminal: number;
}

/** A `terminal:output` event. */
interface OutputPayload {
  session_id: string;
  data: string;
  seq: number;
  start: number;
  terminal: number;
}

/**
 * The most chunks kept while the pane cannot write them yet. Until the
 * opening answers, output of EVERY terminal is kept (whose it is cannot be
 * told), so the oldest is let go beyond this. That leaves a hole in what is
 * kept of this terminal, which is seen as any hole is: the terminal is read
 * anew.
 */
export const EARLY_OUTPUT_MAX = 4096;

/** How often in a row the terminal is read anew before the pane gives up
 *  following it: a reading that does not close the hole is not repeated
 *  without end. */
export const RESYNCS_IN_A_ROW_MAX = 3;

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
  /** Makes or finds the terminal. Called once per mount, after the pane
   * listens for output. */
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
  // The key input is sent and the size is reported under. `null` until the
  // opening has said it, unless the caller knew it beforehand.
  const keyRef = useRef<string | null>(knownKey ?? null);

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
  //
  // Everything the stream is followed with lives in THIS run of the effect,
  // not in refs: a callback that xterm or the backend makes after the pane is
  // gone (or, under StrictMode, after the effect ran again) can then reach
  // nothing the next run reads, and `disposed` keeps it from writing.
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

    let disposed = false;
    let unlisten: UnlistenFn | undefined;
    let key: string | null = knownKey ?? null;
    keyRef.current = key;
    // Where the pane stands in the terminal's output. `null` until a snapshot
    // has been replayed.
    let cursor: Cursor | null = null;
    // Whether output is written as it comes. While it is not (no snapshot
    // yet, or one is being replayed or read anew) output is kept in `queue`,
    // so live chunks can't render ahead of the history they follow.
    let ready = false;
    let queue: (Chunk & { key: string })[] = [];
    let resyncs = 0;
    // True while xterm parses a snapshot. xterm answers the terminal queries
    // it reads (device attributes `ESC[c`, cursor position `ESC[6n`, the OSC
    // 10/11 colour queries a CLI like `gh` sends) through `onData`, and a
    // snapshot is HISTORY: each query in it was answered when it ran, or went
    // unanswered with no view open. Answering again on every remount typed
    // `ESC[?1;2c` and the like onto the shell's command line (the user's
    // report, reproduced with a captured tty). Nothing xterm emits during a
    // replay is sent to the PTY; what follows the snapshot is written only
    // from the snapshot's end on, so it is new, and is answered as usual.
    let replaying = false;

    const stopListening = () => {
      unlisten?.();
      unlisten = undefined;
    };

    // An opening that failed, or a terminal that can no longer be followed:
    // the pane says so, and stops listening. Nothing more is written for it
    // (it is never made ready again; a piece that was already on its way is
    // kept and let go with the pane).
    const fail = (line: string) => {
      ready = false;
      queue = [];
      stopListening();
      // Nor is it typed into any more: a terminal that cannot be read is not written to blind.
      key = null;
      keyRef.current = null;
      term.writeln(line);
    };

    // Read the terminal anew and show it from that: a piece of its output
    // never came. What arrives meanwhile is kept, and judged against what is
    // read.
    const resync = () => {
      const asked = key;
      if (asked === null) return;
      resyncs += 1;
      if (resyncs > RESYNCS_IN_A_ROW_MAX) {
        fail("[bot-hq: this terminal's output could not be followed. Open it again to see it as it is.]");
        return;
      }
      ready = false;
      invoke<TerminalOpenView>("terminal_snapshot", { sessionId: asked })
        .then((view) => {
          if (disposed) return;
          show({ key: asked, snapshot_b64: view.snapshot_b64, end: view.end, terminal: view.terminal }, true);
        })
        .catch((e) => {
          if (disposed) return;
          fail(`[bot-hq: this terminal can no longer be read (${errorMessage(e)}). What is shown above may be missing a piece.]`);
        });
    };

    const apply = (chunk: Chunk & { key: string }) => {
      if (cursor === null) return;
      const next = step(cursor, chunk);
      if (next.kind === "resync") {
        // It is judged again against what is read.
        queue.unshift(chunk);
        resync();
        return;
      }
      if (next.kind === "write") {
        cursor = next.cursor;
        term.write(next.bytes);
      }
      // A piece of the terminal that is shown has found its place in what is
      // shown (new, or held already): the pane follows that terminal again,
      // and a hole that comes later is a hole of its own.
      if (chunk.terminal === cursor.terminal) resyncs = 0;
    };

    const drain = () => {
      while (ready && queue.length > 0) apply(queue.shift() as Chunk & { key: string });
    };

    // Replay a snapshot, then go on from its end with what was kept.
    const show = (shown: TerminalOpening, anew: boolean) => {
      key = shown.key;
      keyRef.current = shown.key;
      ready = false;
      replaying = true;
      if (anew) term.reset();
      term.write(b64ToBytes(shown.snapshot_b64), () => {
        // xterm makes this call later: after the pane is gone it changes nothing.
        if (disposed) return;
        replaying = false;
        cursor = { terminal: shown.terminal, next: shown.end };
        // What was kept of other terminals is let go.
        queue = queue.filter((chunk) => chunk.key === shown.key);
        ready = true;
        drain();
      });
    };

    const onOutput = (payload: OutputPayload) => {
      if (disposed) return;
      if (key !== null && payload.session_id !== key) return;
      const chunk = {
        key: payload.session_id,
        terminal: payload.terminal,
        start: payload.start,
        bytes: b64ToBytes(payload.data),
      };
      if (!ready) {
        queue.push(chunk);
        if (queue.length > EARLY_OUTPUT_MAX) queue.splice(0, queue.length - EARLY_OUTPUT_MAX);
      } else {
        apply(chunk);
      }
    };

    const send = (data: string) => {
      if (key === null) return;
      invoke("terminal_input", { sessionId: key, data }).catch(() => {
        // Dead terminal: the next opening makes it anew.
      });
    };
    const dataSub = term.onData((data) => {
      if (replaying) return;
      send(data);
    });
    // A key the user types while a replay runs: `onData` is muted then,
    // and `onKey` fires only for the keyboard, never for xterm's answers
    // (EYES, s-3158eb35). A paste during a replay is still dropped.
    const keySub = term.onKey(({ key: typed }) => {
      if (!replaying) return;
      send(typed);
    });

    // Listen first, open second: the snapshot is taken once the opening is
    // asked for, and everything the terminal prints after that reaches a
    // listener that is already there.
    listen<OutputPayload>("terminal:output", (event) => onOutput(event.payload))
      .then((un) => {
        if (disposed) {
          un();
          return undefined;
        }
        unlisten = un;
        return openRef.current();
      })
      .then((opening) => {
        if (opening === undefined || disposed) return;
        show(opening, false);
        fitAndReport();
      })
      .catch((e) => {
        if (!disposed) fail(`[failed to open terminal: ${errorMessage(e)}]`);
      });

    return () => {
      disposed = true;
      stopListening();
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

import { useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { useQueryClient } from "@tanstack/react-query";
import { errorMessage, useTauriQuery } from "../hooks/useInvoke";
import { useTauriEvent } from "../hooks/useTauriEvent";
import type { MenuBarView } from "../lib/bindings";
import { OutcomeStrip } from "./PlannerParts";
import { Button } from "./ui/Button";

// ============================================================================
// The one preference of the menu bar: keep bot-hq running, with an icon in
// the menu bar, when its window is closed. Off unless it is switched on.
//
// The app decides everything (`src/menu_bar.rs`): this shows how it stands
// and asks for a switching. It is shown as on only once the app says so, and
// what the app refuses is said in the app's own words. On a system where
// bot-hq has no menu bar icon the app says "not supported", and nothing is
// shown here.
// ============================================================================

const KEY = ["menu_bar_get", {}] as const;

export function MenuBarPreference() {
  const read = useTauriQuery<MenuBarView>("menu_bar_get", {});
  const queryClient = useQueryClient();
  const [busy, setBusy] = useState(false);
  const [refused, setRefused] = useState<string | null>(null);
  // What is read first can be from before the app had put a saved "on" into effect, or had
  // found out that it cannot. The app says when how it stands has changed: it is read again.
  const readAgain = useRef(read.refetch);
  readAgain.current = read.refetch;
  useTauriEvent<null>("menu-bar:changed", () => void readAgain.current());

  if (read.isError) {
    return (
      <p className="mt-6 break-words font-code-sm text-code-sm text-warning">
        Whether bot-hq is kept in the menu bar could not be asked: {read.error.message}
      </p>
    );
  }
  const view = read.data;
  if (!view || !view.supported) return null;

  const switchTo = async (on: boolean) => {
    setBusy(true);
    setRefused(null);
    try {
      // The answer is how it stands afterwards.
      queryClient.setQueryData(KEY, await invoke<MenuBarView>("menu_bar_set", { on }));
    } catch (e) {
      setRefused(errorMessage(e));
      // What was left as it was is the app's to say: it is read again.
      await read.refetch();
    } finally {
      setBusy(false);
    }
  };

  const on = view.wanted === "on";
  return (
    <section className="mt-6 border-t border-outline-variant pt-3" aria-label="When the window is closed">
      <label className="flex items-center gap-2">
        <input
          type="checkbox"
          className="size-4 accent-primary"
          checked={on}
          disabled={busy}
          onChange={(e) => void switchTo(e.target.checked)}
        />
        <span className="font-body-md text-body-md text-on-surface">Keep bot-hq running in the menu bar when its window is closed</span>
      </label>
      <p className="mt-1 font-code-sm text-code-sm text-muted">
        Closing the window then only hides it: bot-hq goes on checking tasks and delivering their messages, and its sessions go on too. Its icon in the
        menu bar says when tasks were last checked, and has "Show bot-hq" and "Quit bot-hq". A voice meeting that is open in the window is paused before
        the window is hidden. While this is off, closing the window ends bot-hq, as it always has.
      </p>
      {view.effective && (
        <p className="mt-1 font-code-sm text-code-sm text-on-surface-variant">It is on: bot-hq's icon is in the menu bar, and closing the window hides it.</p>
      )}
      {view.trouble && (
        <div className="mt-2">
          <OutcomeStrip outcome={{ tone: "warning", headline: "It is not in effect", code: null, lines: [view.trouble] }}>
            {on && !view.effective && (
              <Button size="sm" disabled={busy} onClick={() => void switchTo(true)}>
                Try again
              </Button>
            )}
          </OutcomeStrip>
        </div>
      )}
      {refused && (
        <div className="mt-2">
          <OutcomeStrip outcome={{ tone: "error", headline: "It was not switched", code: null, lines: [refused] }} onDismiss={() => setRefused(null)} />
        </div>
      )}
    </section>
  );
}

import { useQueryClient } from "@tanstack/react-query";
import { useState } from "react";
import { useTauriQuery, errorMessage } from "../hooks/useInvoke";
import { UI_SHELL_KEY, UI_SHELL_QUERY_KEY, parseUiShell, setUiShell, type UiShell } from "./shellSetting";

/**
 * The classic Settings page's one Relay control: which interface the window
 * shows. Choosing Relay moves the window there (the shell gate follows the
 * cached setting); the way back is the same control inside Relay.
 */
export function ShellChoice() {
  const queryClient = useQueryClient();
  const { data } = useTauriQuery<string | null>("get_app_setting", { key: UI_SHELL_KEY });
  const current = parseUiShell(data);
  const [error, setError] = useState<string | null>(null);
  const choose = async (shell: UiShell) => {
    setError(null);
    try {
      await setUiShell(shell);
      queryClient.setQueryData(UI_SHELL_QUERY_KEY, shell);
    } catch (e) {
      setError(errorMessage(e));
    }
  };
  return (
    <section className="mt-gutter rounded-lg border border-outline-variant bg-surface-container p-4">
      <h3 className="font-headline-md text-headline-md text-on-surface">Interface</h3>
      <fieldset className="mt-3 flex flex-col gap-2">
        <legend className="sr-only">Interface shell</legend>
        {(
          [
            ["classic", "Classic — this interface"],
            ["relay", "Relay — the new desk, queue and Driver radio (being built; the classic interface stays one click away)"],
          ] as const
        ).map(([value, label]) => (
          <label key={value} className="flex items-center gap-2">
            <input
              type="radio"
              name="ui-shell"
              value={value}
              checked={current === value}
              onChange={() => void choose(value)}
              className="size-4 accent-primary"
            />
            <span className="font-body-md text-body-md text-on-surface">{label}</span>
          </label>
        ))}
      </fieldset>
      {error && (
        <p className="mt-2 font-code-sm text-code-sm text-error">Could not switch: {error}</p>
      )}
    </section>
  );
}

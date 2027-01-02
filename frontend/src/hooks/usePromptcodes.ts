import { useMemo } from "react";
import { useTauriQuery } from "./useInvoke";

/** The user's `/` promptcodes, for every box that expands them: the session
 *  composer (`useSessionComposer`) and Relay's message boxes. */
export function usePromptcodes(): { code: string; prompt: string }[] {
  // ideas.md 2026-08-24: `/` promptcodes — user-configured code → prompt pairs
  // (Settings → Promptcodes, `app_settings` key "promptcodes"). Parsed
  // defensively: a malformed value reads as "none configured".
  const { data: promptcodesRaw = null } = useTauriQuery<string | null>(
    "get_app_setting",
    { key: "promptcodes" },
  );
  return useMemo(() => {
    if (!promptcodesRaw) return [];
    try {
      const parsed = JSON.parse(promptcodesRaw) as unknown;
      if (!Array.isArray(parsed)) return [];
      return parsed.filter(
        (c): c is { code: string; prompt: string } =>
          typeof c === "object" &&
          c !== null &&
          typeof (c as { code?: unknown }).code === "string" &&
          typeof (c as { prompt?: unknown }).prompt === "string" &&
          (c as { code: string }).code.trim() !== "",
      );
    } catch {
      return [];
    }
  }, [promptcodesRaw]);
}

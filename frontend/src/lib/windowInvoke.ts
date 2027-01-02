import {
  invoke as tauriInvoke,
  type InvokeArgs,
  type InvokeOptions,
} from "@tauri-apps/api/core";

export * from "@tauri-apps/api/core";

/** Keep the original invoke result. Report only the name of a rejected
 * app-window command, and never report a failure of the reporter itself. */
export async function invoke<T>(command: string, args?: InvokeArgs, options?: InvokeOptions): Promise<T> {
  try {
    return await tauriInvoke<T>(command, args, options);
  } catch (error) {
    if (command !== "report_window_command_error") {
      void Promise.resolve()
        .then(() => tauriInvoke("report_window_command_error", { command }))
        .catch(() => {});
    }
    throw error;
  }
}

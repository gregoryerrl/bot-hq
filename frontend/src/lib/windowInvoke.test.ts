import { beforeEach, describe, expect, it, vi } from "vitest";

const core = vi.hoisted(() => ({ invoke: vi.fn() }));
vi.mock("@tauri-apps/api/core", () => core);

import { invoke } from "./windowInvoke";

describe("window command failure reporting", () => {
  beforeEach(() => core.invoke.mockReset());

  it("reports the command name once and preserves the original rejection", async () => {
    const error = { kind: "DbError", message: "private details" };
    const args = { value: "private request" };
    core.invoke.mockRejectedValueOnce(error).mockRejectedValueOnce("warning transport failed");

    await expect(invoke("list_sessions", args)).rejects.toBe(error);

    expect(core.invoke.mock.calls).toEqual([
      ["list_sessions", args, undefined],
      ["report_window_command_error", { command: "list_sessions" }],
    ]);
  });

  it("does not report a successful command", async () => {
    core.invoke.mockResolvedValueOnce([1]);
    await expect(invoke("list_sessions")).resolves.toEqual([1]);
    expect(core.invoke).toHaveBeenCalledTimes(1);
  });
});

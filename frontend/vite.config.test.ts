// @vitest-environment node
import { spawnSync } from "node:child_process";
import { mkdtempSync, readdirSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { expect, it } from "vitest";

it("leaves nothing of a test run in the temp folder", () => {
  // A run of its own, whose temp folder holds nothing else.
  const tmp = mkdtempSync(join(tmpdir(), "bot-hq-vitest-"));
  try {
    const env = Object.fromEntries(Object.entries(process.env).filter(([name]) => !name.startsWith("VITEST")));
    const run = spawnSync(process.execPath, ["node_modules/vitest/vitest.mjs", "run", "src/lib/time.test.ts"], {
      env: { ...env, TMPDIR: tmp, TMP: tmp, TEMP: tmp },
      encoding: "utf8",
    });
    expect(run.stdout + run.stderr).toMatch(/Test Files .*1 passed/);
    expect(readdirSync(tmp)).toEqual([]);
  } finally {
    rmSync(tmp, { recursive: true, force: true });
  }
}, 120_000);

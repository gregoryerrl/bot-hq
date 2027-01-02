// @vitest-environment node
import { spawnSync } from "node:child_process";
import { mkdirSync, mkdtempSync, readdirSync, rmSync, symlinkSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { expect, it } from "vitest";
import { isTestRunFolder, removeRunFolder, windowCommandErrors } from "./vite.config";

it("takes for a test run's folder only what vitest makes: its own name, directly in the temp folder", () => {
  const name = "V1StGXR8_Z5jdHi6B-myT";
  const tmp = "/var/tmp/T";
  expect(isTestRunFolder(`${tmp}/${name}`, `${tmp}/`)).toBe(true);
  for (const other of [
    `/home/project/${name}`,
    tmp,
    `${tmp}/`,
    `${tmp}/${name}/..`,
    `${tmp}/${name}/${name}`,
    `${tmp}/../${name}`,
    `${tmp}/${name}x`,
    `${tmp}/vitest`,
    `${tmp}/V1StGXR8.Z5jdHi6B-myT`,
    name,
    "",
  ]) {
    expect(isTestRunFolder(other, tmp), other).toBe(false);
  }
  // A temp folder whose own name has that shape is not taken for one either.
  expect(isTestRunFolder(`/${name}`, `/${name}`)).toBe(false);
});

it("removes the folder where it really stands, and none that a link leads to elsewhere", () => {
  const name = "V1StGXR8_Z5jdHi6B-myT";
  const base = mkdtempSync(join(tmpdir(), "bot-hq-vitest-"));
  try {
    const [tmp, other] = [join(base, "tmp"), join(base, "other")];
    for (const dir of [join(tmp, name), join(other, name), join(other, "in")]) mkdirSync(dir, { recursive: true });
    symlinkSync(join(other, "in"), join(tmp, "out"), "junction");
    symlinkSync(tmp, join(other, "back"), "junction");
    // Spelled as if it stood in the temp folder; the link's own parent is meant.
    removeRunFolder(`${tmp}/out/../${name}`, tmp);
    expect(readdirSync(other)).toContain(name);
    removeRunFolder(join(other, name), tmp);
    expect(readdirSync(other)).toContain(name);
    removeRunFolder(join(other, "back", name), tmp);
    expect(readdirSync(tmp)).toEqual(["out"]);
    // One that is gone already is no error.
    removeRunFolder(join(tmp, name), tmp);
    removeRunFolder(join(base, "none", name), tmp);
  } finally {
    rmSync(base, { recursive: true, force: true });
  }
});

it("leaves nothing of a test run in the temp folder", () => {
  // A run of its own, whose temp folder holds nothing else.
  const tmp = mkdtempSync(join(tmpdir(), "bot-hq-vitest-"));
  try {
    const env = Object.fromEntries(Object.entries(process.env).filter(([name]) => !name.startsWith("VITEST")));
    const run = spawnSync(process.execPath, ["node_modules/vitest/vitest.mjs", "run", "src/lib/time.test.ts"], {
      env: { ...env, TMPDIR: tmp, TMP: tmp, TEMP: tmp },
      encoding: "utf8",
      // This test's own limit cannot end a call that waits for the run.
      timeout: 100_000,
    });
    expect(run.stdout + run.stderr).toMatch(/Test Files .*1 passed/);
    expect(run.status).toBe(0);
    expect(readdirSync(tmp)).toEqual([]);
  } finally {
    rmSync(tmp, { recursive: true, force: true });
  }
}, 120_000);

it("routes app IPC imports through the window warning wrapper", () => {
  const wrap = join(import.meta.dirname, "src", "lib", "windowInvoke.ts");
  const resolve = (from: string) => windowCommandErrors.resolveId("@tauri-apps/api/core", from);
  expect(resolve(join(import.meta.dirname, "src", "app", "Projects.tsx"))).toBe(wrap.split("\\").join("/"));
  expect(resolve(wrap)).toBeUndefined();
  expect(resolve(join(import.meta.dirname, "node_modules", "plugin", "index.js"))).toBeUndefined();
});

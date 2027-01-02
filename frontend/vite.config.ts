/// <reference types="vitest/config" />
import { defineConfig, normalizePath, type Plugin } from "vite";
import react from "@vitejs/plugin-react";
import { realpathSync, rmSync } from "fs";
import { tmpdir } from "os";
import path from "path";

/** Is this the folder that vitest makes for one run: directly in the temp
 *  folder, under a name as `nanoid()` gives it? */
export function isTestRunFolder(folder: string, tmp: string): boolean {
  const at = path.resolve(folder);
  return path.dirname(at) === path.resolve(tmp) && /^[A-Za-z0-9_-]{21}$/.test(path.basename(at));
}

/** Removes that folder, and nothing else. Judged is the place on the disk, not
 *  its spelling (a link in it can lead elsewhere), and what was judged goes. */
export function removeRunFolder(folder: string, tmp: string): void {
  let parent: string;
  let root: string;
  try {
    parent = realpathSync.native(path.dirname(folder));
    root = realpathSync.native(tmp);
  } catch {
    return;
  }
  const at = path.join(parent, path.basename(folder));
  if (isTestRunFolder(at, root)) rmSync(at, { recursive: true, force: true });
}

/** Vitest hands its workers each module it has transformed as a file, in a
 *  folder of the run's own under the system's temp folder, and does not remove
 *  it (feedback #297: 4.5 GiB of them in two days). It goes with the run. Which
 *  folder it is, vitest keeps to itself: one that is not as expected is left
 *  alone, and `vite.config.test.ts` fails when another version keeps it
 *  elsewhere. */
const removeTestRunFolder: Plugin = {
  name: "remove-test-run-folder",
  configureVitest({ vitest }) {
    const folder = (vitest as unknown as { _tmpDir?: string })._tmpDir;
    if (folder) process.once("exit", () => removeRunFolder(folder, tmpdir()));
  },
};

// App code and the generated command bindings import the same public SDK
// entry. Observe that boundary without changing the native IPC bootstrap or
// intercepting calls made internally by third-party Tauri plugins.
export const windowCommandErrors = {
  name: "window-command-errors",
  enforce: "pre",
  apply: (_config, { mode }) => mode !== "test",
  resolveId(id, importer) {
    if (id !== "@tauri-apps/api/core" || !importer) return;
    const source = normalizePath(path.resolve(import.meta.dirname, "src")) + "/";
    const wrapper = source + "lib/windowInvoke.ts";
    const from = normalizePath(importer.split("?", 1)[0]);
    if (from.startsWith(source) && from !== wrapper) return wrapper;
  },
} satisfies Plugin;

export default defineConfig({
  plugins: [react(), removeTestRunFolder, windowCommandErrors],
  // Tauri serves the bundled frontend from a non-root origin; absolute
  // asset URLs (`/assets/...`) fail with "Could not connect to the server"
  // in the production webview. Relative paths resolve correctly.
  base: "./",
  resolve: {
    alias: {
      "@": path.resolve(import.meta.dirname, "./src"),
    },
  },
  clearScreen: false,
  // Vite 5's old default; Vite 8's Safari 16.4+ floor would drop older WebKitGTK webviews.
  build: {
    target: ["es2020", "edge88", "firefox78", "chrome87", "safari14"],
  },
  server: {
    port: 1420,
    strictPort: true,
    // The `webview_*` MCP snippets live beside their Rust wrapper; the jsdom
    // fixture (`lib/webviewSnippets.test.ts`) imports those exact bytes.
    fs: { allow: [".", "../src/signaling/webview"] },
  },
  test: {
    globals: true,
    environment: "jsdom",
    setupFiles: ["./src/test-setup.ts"],
    // The limit is there to catch a test that hangs. Vitest's own 5 seconds also
    // caught tests that only ran on a loaded machine.
    testTimeout: 20_000,
    // Vitest replaces CSS imports with empty strings unless told otherwise;
    // `lib/fonts.test.ts` reads the real `index.css` (raw) to check every
    // `@font-face` source against `public/`, so that one file is let through;
    // `relay/relayCss.test.ts` reads Relay's stylesheets the same way.
    css: { include: [/src\/index\.css/, /src\/relay\/\w+\.css/] },
  },
});

// Vite config for the Tauri shell spike. Builds the existing SolidJS renderer (plus the spike entry)
// WITHOUT electron-vite. Workspace packages (@codebot/*) are not linked in node_modules of this worktree,
// so they are aliased from each package.json "exports" map.
import { readdirSync, readFileSync } from "node:fs";
import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import solidPlugin from "@solidjs/vite-plugin";
import tailwindcss from "@tailwindcss/vite";
import { defineConfig } from "vite";
import { releaseSolidRefs } from "../../../scripts/solid-ref-vite-plugin";

const here = dirname(fileURLToPath(import.meta.url));
const repo = resolve(here, "../../..");

function workspaceAliases() {
  const aliases: { find: RegExp; replacement: string }[] = [];
  for (const pkg of readdirSync(resolve(repo, "packages"))) {
    if (pkg === "whatsapp") continue;
    const manifest = JSON.parse(readFileSync(resolve(repo, "packages", pkg, "package.json"), "utf8"));
    for (const [key, target] of Object.entries<unknown>(manifest.exports ?? {})) {
      if (typeof target !== "string") continue;
      const name = key === "." ? manifest.name : `${manifest.name}/${key.slice(2)}`;
      const escaped = name.replace(/[.*+?^${}()|[\]\\/]/g, "\\$&");
      aliases.push({ find: new RegExp(`^${escaped}$`), replacement: resolve(repo, "packages", pkg, target) });
    }
  }
  return aliases;
}

// WebKit drops the Electron-only `-webkit-app-region` declaration. For the Tauri build only, mirror every such
// declaration into a custom property that survives, so `src/window-drag.ts` can find the drag areas. The renderer
// CSS is untouched (Electron keeps reading `-webkit-app-region`).
const mirrorAppRegion = {
  postcssPlugin: "codebot-mirror-app-region",
  Declaration(decl: {
    prop: string;
    value: string;
    parent?: {
      insertAfter: (a: unknown, b: unknown) => void;
      some: (f: (n: { prop?: string }) => boolean) => boolean;
    };
  }) {
    if (decl.prop !== "-webkit-app-region" || !decl.parent) return;
    if (decl.parent.some((node) => node.prop === "--codebot-app-region")) return;
    decl.parent.insertAfter(decl, { prop: "--codebot-app-region", value: decl.value, type: "decl" });
  },
};

export default defineConfig({
  css: { postcss: { plugins: [mirrorAppRegion] } },
  plugins: [solidPlugin({ performanceTracks: false }), releaseSolidRefs(), tailwindcss({ optimize: false })],
  root: here,
  base: "./",
  // The renderer's public folder (as in the Electron build): `/velm/` holds the Velm web bundle when
  // `scripts/stage-velm-web.ts` staged it (CODEBOT_VELM), so the Velm iframe is same-origin with the app.
  publicDir: resolve(repo, "src/renderer/public"),
  define: { __CODEBOT_PERF_PROBES__: "false" },
  optimizeDeps: { exclude: ["@norbert_bodziony/bloub", "@norbert_bodziony/bloub/plush"] },
  resolve: {
    dedupe: ["solid-js", "@solidjs/web"],
    alias: [
      // The preload bundle imports "electron"; in Tauri it gets the invoke/event shim.
      { find: /^electron$/, replacement: resolve(here, "src/electron-shim.ts") },
      ...workspaceAliases(),
    ],
  },
  server: { port: 5199, strictPort: true, fs: { allow: [repo, "/Users/ibrahimbisen"] } },
  build: {
    outDir: resolve(here, "dist"),
    emptyOutDir: true,
    target: "safari16",
    chunkSizeWarningLimit: 6000,

    rollupOptions: {
      input: {
        main: resolve(here, "index.html"),
        "team-webrtc": resolve(here, "team-webrtc.html"),
        stopped: resolve(here, "stopped.html"),
      },
    },
  },
});

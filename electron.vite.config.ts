import { mkdirSync, writeFileSync } from "node:fs";
import { resolve } from "node:path";
import solidPlugin from "@solidjs/vite-plugin";
import tailwindcss from "@tailwindcss/vite";
import { defineConfig, externalizeDepsPlugin } from "electron-vite";
import type { Plugin } from "vite";
import { devWorktree } from "./scripts/dev-worktree-vite-plugin";
import { releaseSolidRefs } from "./scripts/solid-ref-vite-plugin";

const rendererPort = readRendererPort(process.env.CODEBOT_DEV_RENDERER_PORT);

const devWatch = { exclude: ["**/node_modules/**"] };

const benchBuild = process.env.CODEBOT_BENCH_BUILD === "1";
const perfProbesDefine = { __CODEBOT_PERF_PROBES__: JSON.stringify(benchBuild) };

const SIGNALS_CHUNK = "signals";

const benchRendererOutput = {
  manualChunks: (id: string) => (id.includes("/@solidjs/signals/") ? SIGNALS_CHUNK : undefined),
  chunkFileNames: (chunk: { name: string }) =>
    chunk.name === SIGNALS_CHUNK ? "assets/signals/dist/[name]-[hash].js" : "assets/[name]-[hash].js",
};

export default defineConfig({
  main: {
    define: perfProbesDefine,
    plugins: [
      benchBuildMarker(),
      externalizeDepsPlugin({
        exclude: [
          "@codebot/brand",
          "@codebot/contracts",
          "@codebot/i18n",
          "@codebot/logging",
          "@codebot/team-client",
          "@codebot/telemetry",
          "@codebot/user-errors",
          "@codebot/whatsapp",
        ],
      }),
    ],
    build: {
      watch: devWatch,
      rollupOptions: {
        external: ["jimp", "sharp", "audio-decode", "link-preview-js"],
        input: {
          start: resolve("src/main/start.ts"),
          index: resolve("src/main/index.ts"),
          "agent-database-host": resolve("src/backend/agent-data/agent-database-host.ts"),
          "voice-transcription-host": resolve("src/main/voice-transcription-host.ts"),
          "voice-speech-host": resolve("src/main/voice-speech-host.ts"),
          "process-launcher-host": resolve("src/main/process-launcher-host.ts"),
          "usage-report-worker": resolve("src/backend/database/usage-report-worker.ts"),
        },
        output: { charset: "ascii", comments: { jsdoc: false } },
      },
    },
  },
  preload: {
    plugins: [externalizeDepsPlugin({ exclude: ["@codebot/contracts"] })],
    build: {
      watch: devWatch,
      rollupOptions: {
        input: {
          index: resolve("src/preload/index.ts"),
          teamWebrtc: resolve("src/preload/team-webrtc.ts"),
          browserPage: resolve("src/preload/browser-page.ts"),
          livePage: resolve("src/preload/live-page.ts"),
        },
        output: {
          charset: "ascii",
          comments: { jsdoc: false },
          format: "cjs",
          entryFileNames: "[name].cjs",
        },
      },
    },
  },
  renderer: {
    define: perfProbesDefine,
    plugins: [
      solidPlugin({
        performanceTracks: false,
        observe: benchBuild,
        ...(benchBuild ? { solid: { sourceNames: { locations: true } } } : {}),
      }),
      releaseSolidRefs(),
      tailwindcss({ optimize: false }),
      devWorktree(resolve(".")),
    ],
    optimizeDeps: {
      exclude: ["@norbert_bodziony/bloub", "@norbert_bodziony/bloub/plush"],
    },
    resolve: {
      dedupe: ["solid-js", "@solidjs/web"],
    },
    worker: { rollupOptions: { output: { charset: "ascii", comments: { jsdoc: false } } } },
    ...(rendererPort ? { server: { port: rendererPort, strictPort: true } } : {}),
    build: {
      rollupOptions: {
        input: {
          index: resolve("src/renderer/index.html"),
          helper: resolve("src/renderer/helper.html"),
          browserPip: resolve("src/renderer/browser-pip.html"),
          browserPipControls: resolve("src/renderer/browser-pip-controls.html"),
          browserWindow: resolve("src/renderer/browser-window.html"),
          teamWebrtc: resolve("src/renderer/team-webrtc.html"),
          serverSetup: resolve("src/renderer/server-setup.html"),
        },
        output: { charset: "ascii", comments: { jsdoc: false }, ...(benchBuild ? benchRendererOutput : {}) },
      },
      ...(benchBuild ? { minify: false } : {}),
    },
  },
});

function benchBuildMarker(): Plugin {
  return {
    name: "codebot-bench-build-marker",
    apply: "build",
    writeBundle(options) {
      if (!benchBuild || !options.dir) return;
      mkdirSync(options.dir, { recursive: true });
      writeFileSync(
        resolve(options.dir, "bench-build.json"),
        `${JSON.stringify({ perfProbes: true, solidObserve: true, builtAt: new Date().toISOString() })}\n`,
      );
    },
  };
}

function readRendererPort(value: string | undefined): number | undefined {
  if (value === undefined) return undefined;
  const port = Number(value);
  if (!Number.isInteger(port) || port < 1_024 || port > 65_535) {
    throw new Error("CODEBOT_DEV_RENDERER_PORT must be an integer from 1024 to 65535.");
  }
  return port;
}

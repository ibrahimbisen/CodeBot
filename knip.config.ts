import { readdirSync, readFileSync } from "node:fs";
import { join } from "node:path";
import type { KnipConfig } from "knip";

const CSS_IMPORT = /@import\s+["']([^"']+)["']/g;

function compileCss(text: string): string {
  return [...text.matchAll(CSS_IMPORT)].map(([, specifier]) => `import "${specifier}";`).join("\n");
}

const RENDERER_ROOT = "src/renderer";
const PAGE_MODULE = /<script\b[^>]*\bsrc=["']\/([^"']+)["']/g;

function rendererPageModules(): string[] {
  const root = join(import.meta.dirname, RENDERER_ROOT);
  return readdirSync(root)
    .filter((name) => name.endsWith(".html"))
    .flatMap((name) => [...readFileSync(join(root, name), "utf8").matchAll(PAGE_MODULE)])
    .map(([, source]) => `${RENDERER_ROOT}/${source}`);
}

const config: KnipConfig = {
  compilers: { css: compileCss },
  ignoreIssues: {
    "packages/contracts/src/team-protocol/v*.ts": ["exports", "types"],
    "packages/contracts/src/team-protocol/*-v*.ts": ["exports", "types"],
    "packages/contracts/src/team-protocol/provider-aware-codec.ts": ["exports", "types"],
    "src/backend/migrations/[0-9]*.ts": ["exports"],
    "apps/auth-api/src/lib/plugin-catalog.generated.ts": ["exports", "types"],
    "apps/auth-api/src/bun/compat/*.ts": ["exports", "types"],
  },
  ignoreBinaries: [
    "xterm",
    "ssh-keygen",
    "openssl",
    "ssh-keyscan",
    "ssh-add",
    "cmake",
    "ccache",
    "otool",
    "swift",
    "install_name_tool",
    "ldd",
    "readelf",
    "taskkill.exe",
    "tasklist",
    "cloudflared",
    "sqlite3",
    "ditto",
    "say",
    "pgrep",
    "screencapture",
    "osascript",
    "mkfifo",
    "browser-harness",
    "vm_stat",
    "dbus-run-session",
    "xcode-select",
    "sips",
    "iconutil",
    "Xvfb",
    "xdpyinfo",
    "openbox",
    "wmctrl",
    "picom",
    "ffmpeg",
    "gdbus",
    "import",
    "nvidia-smi",
    "rustc",
    "cygpath",
    "pacman",
    "dpkg",
    "dpkg-query",
  ],
  workspaces: {
    ".": {
      entry: ["scripts/**/*.ts", "tools/**/*.ts", "src/renderer/stories/prototype-support.tsx"],
      project: ["src/**/*.{ts,tsx,css}", "scripts/**/*.ts", "tools/**/*.ts"],
      ignore: ["src/renderer/public/velm/**"],
      "electron-vite": { entry: rendererPageModules() },
      ignoreDependencies: [
        // browser-views-chrome.test.ts decodes pictures with sharp, which a dependency of a dependency installs.
        "sharp",
        "@speed-highlight/core",
        "class-variance-authority",
        "marked",
        "solid-recharts",
        "solid-sonner",
        "@noble/hashes",
        "@cacheable/node-cache",
        "@hapi/boom",
        "@noble/curves",
        "async-mutex",
        "long",
        "lru-cache",
        "music-metadata",
        "p-queue",
        "pino",
        "protobufjs",
      ],
      ignoreUnresolved: ["scripts/.+\\.ts", "^src/index\\.ts$"],
    },
    "apps/auth-api": {
      entry: ["*.ts", "src/email-relay-entry.ts", "scripts/*.ts"],
      project: ["src/**/*.{ts,tsx,css}", "test/**/*.ts", "scripts/**/*.ts", "*.ts"],
      ignoreDependencies: ["cloudflare"],
    },
    "apps/site-router": {
      project: ["src/**/*.ts"],
    },
    "packages/whatsapp": {
      entry: ["src/*.ts", "scripts/*.ts"],
      project: ["src/**/*.ts", "scripts/*.ts"],
      ignoreDependencies: [
        "@cacheable/node-cache",
        "@hapi/boom",
        "async-mutex",
        "long",
        "lru-cache",
        "music-metadata",
        "p-queue",
        "pino",
        "protobufjs",
        "ws",
        "@types/ws",
      ],
    },
    "packages/*": {
      project: ["src/**/*.{ts,tsx,css}"],
    },
  },
};

export default config;

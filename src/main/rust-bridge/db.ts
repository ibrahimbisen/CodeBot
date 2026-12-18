// biome-ignore-all lint/nursery/noUnsafeTypeAssertion: `process.resourcesPath` is an Electron addition to `process`.
import { spawn } from "node:child_process";
import { existsSync } from "node:fs";
import { join } from "node:path";
import type {
  AgentDatabaseHostMessage,
  AgentDatabaseHostProcess,
} from "../../backend/agent-data/agent-database-protocol";
import { onJsonLines } from "./json-lines";

/** Off by default. Set CODEBOT_RUST_DB=1 to run the shared-data host as the Rust binary `codebot-db-host`. */
export function rustDatabaseHostEnabled(env: NodeJS.ProcessEnv = process.env): boolean {
  const value = env.CODEBOT_RUST_DB?.trim().toLowerCase();
  return value === "1" || value === "true" || value === "on";
}

const OUTPUT_TAIL_CHARS = 1_900;

export function resolveRustDatabaseHostBinary(env: NodeJS.ProcessEnv = process.env): string {
  if (env.CODEBOT_DB_HOST_BIN) return env.CODEBOT_DB_HOST_BIN;
  const name = process.platform === "win32" ? "codebot-db-host.exe" : "codebot-db-host";
  const resources = (process as { resourcesPath?: string }).resourcesPath;
  const candidates = [
    ...(resources ? [join(resources, "bin", name)] : []),
    ...(env.CARGO_TARGET_DIR
      ? [join(env.CARGO_TARGET_DIR, "release", name), join(env.CARGO_TARGET_DIR, "debug", name)]
      : []),
    join(process.cwd(), "target", "release", name),
    join(process.cwd(), "target", "debug", name),
  ];
  return candidates.find((candidate) => existsSync(candidate)) ?? candidates[0] ?? name;
}

/** Same contract as the utilityProcess host: lines in, lines out, a first `ready` line, kill on a blocked statement. */
export function spawnRustAgentDatabaseHost(binary = resolveRustDatabaseHostBinary()): AgentDatabaseHostProcess {
  const child = spawn(binary, [], { stdio: ["pipe", "pipe", "pipe"], windowsHide: true });
  let output = "";
  const messageListeners: ((message: AgentDatabaseHostMessage) => void)[] = [];
  child.stderr.on("data", (chunk: Buffer) => {
    output = (output + chunk.toString()).slice(-OUTPUT_TAIL_CHARS);
  });
  child.stdin.on("error", () => {});
  // Not node:readline: it also ends a line at U+2028/U+2029, which serde_json writes raw (a stored row's text).
  onJsonLines(child.stdout, (line) => {
    let message: AgentDatabaseHostMessage;
    try {
      message = JSON.parse(line);
    } catch {
      return;
    }
    for (const listener of messageListeners) listener(message);
  });
  return {
    send: (request) => {
      child.stdin.write(`${JSON.stringify(request)}\n`);
    },
    onMessage: (listener) => {
      messageListeners.push(listener);
    },
    onExit: (listener) => {
      let reported = false;
      const report = (code: number | null) => {
        if (reported) return;
        reported = true;
        listener(code);
      };
      child.once("exit", report);
      child.once("error", () => report(null));
    },
    recentOutput: () => output.trim(),
    kill: () => {
      child.kill("SIGKILL");
    },
  };
}

export type RustDbArea =
  | "memory"
  | "roster"
  | "usage"
  | "threads"
  | "routines"
  | "mcp"
  | "workflows"
  | "channels"
  | "agentstate"
  | "browser"
  | "messaging"
  | "projects"
  | "routineextras"
  | "mailbox"
  | "crm";

export const RUST_DB_AREAS: readonly RustDbArea[] = [
  "memory",
  "roster",
  "usage",
  "threads",
  "routines",
  "mcp",
  "workflows",
  "channels",
  "agentstate",
  "browser",
  "messaging",
  "projects",
  "routineextras",
  "mailbox",
  "crm",
];

/**
 * Per-area switches for the Rust-owned parts of `codebot.db` (69bec9a41:docs/rust-migration/main-db-plan.md). All off by
 * default: `CODEBOT_RUST_DB_MEMORY`, `CODEBOT_RUST_DB_ROSTER`, `CODEBOT_RUST_DB_USAGE`, `CODEBOT_RUST_DB_THREADS`, `CODEBOT_RUST_DB_ROUTINES`.
 * One area on never breaks the others: TS keeps its own connection for every area that is still off.
 */
export function rustDbAreaEnabled(area: RustDbArea, env: NodeJS.ProcessEnv = process.env): boolean {
  const value = env[`CODEBOT_RUST_DB_${area.toUpperCase()}`]?.trim().toLowerCase();
  return value === "1" || value === "true" || value === "on";
}

export function anyRustDbArea(env: NodeJS.ProcessEnv = process.env): boolean {
  return RUST_DB_AREAS.some((area) => rustDbAreaEnabled(area, env));
}

/** The `CODEBOT_RUST_DB_*` entries of `env`, to pass on to the helper process. */
export function rustDbAreaEnv(env: NodeJS.ProcessEnv = process.env): Record<string, string> {
  return Object.fromEntries(
    RUST_DB_AREAS.filter((area) => rustDbAreaEnabled(area, env)).map((area) => [
      `CODEBOT_RUST_DB_${area.toUpperCase()}`,
      "1",
    ]),
  );
}

import { existsSync, readFileSync, statSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import type { IpcCounts } from "./electron-app";
import { REPO } from "./paths";

export const TAURI_IPC_DOC = join(REPO, "crates", "tauri-shell", "tools", "tauri-ipc.md");

const STATUSES = ["TAURI", "TAURI-FLAG", "PORT", "SHELL-FEAT"] as const;
export type TauriStatus = (typeof STATUSES)[number] | "unknown";

const ROW = /^\| `([^`]+)` \| (?:request|event) \|.*\| (TAURI|TAURI-FLAG|PORT|SHELL-FEAT)(?: \([^|]*\))? \|\s*$/u;

export interface ScenarioCoverage {
  scenario: string;
  channels: number;
  counts: Record<TauriStatus, number>;
  notTauri: Array<{ channel: string; status: TauriStatus; calls: number }>;
}

export interface TauriCoverage {
  doc: string;
  docChangedAt: string | null;
  scenarios: ScenarioCoverage[];
}

export function tauriStatuses(file = TAURI_IPC_DOC): Map<string, TauriStatus> | null {
  if (!existsSync(file)) return null;
  const statuses = new Map<string, TauriStatus>();
  for (const line of readFileSync(file, "utf8").split("\n")) {
    const match = ROW.exec(line);
    const channel = match?.[1];
    const status = STATUSES.find((name) => name === match?.[2]);
    if (channel && status) statuses.set(channel, status);
  }
  return statuses.size > 0 ? statuses : null;
}

function emptyCounts(): Record<TauriStatus, number> {
  return { TAURI: 0, "TAURI-FLAG": 0, PORT: 0, "SHELL-FEAT": 0, unknown: 0 };
}

function isCounts(value: unknown): value is IpcCounts {
  if (typeof value !== "object" || value === null) return false;
  return ["invoke", "send", "push"].every((kind) => {
    const bucket = Object.entries(value).find(([key]) => key === kind)?.[1];
    return typeof bucket === "object" && bucket !== null;
  });
}

export function readIpcFile(file: string): Map<string, IpcCounts> | null {
  if (!existsSync(file)) return null;
  const parsed: Record<string, IpcCounts | null> | null = JSON.parse(readFileSync(file, "utf8"));
  if (typeof parsed !== "object" || parsed === null) return null;
  const scenarios = new Map<string, IpcCounts>();
  for (const [name, value] of Object.entries(parsed)) if (isCounts(value)) scenarios.set(name, value);
  return scenarios;
}

export function scenarioCoverage(
  scenario: string,
  counts: IpcCounts,
  statuses: Map<string, TauriStatus>,
): ScenarioCoverage | null {
  const calls = new Map<string, number>();
  for (const bucket of [counts.invoke, counts.send, counts.push]) {
    for (const [channel, count] of Object.entries(bucket)) calls.set(channel, (calls.get(channel) ?? 0) + count);
  }
  if (calls.size === 0) return null;
  const totals = emptyCounts();
  const notTauri: ScenarioCoverage["notTauri"] = [];
  for (const [channel, count] of [...calls].sort(([left], [right]) => left.localeCompare(right))) {
    const status = statuses.get(channel) ?? "unknown";
    totals[status] += 1;
    if (status !== "TAURI") notTauri.push({ channel, status, calls: count });
  }
  return { scenario, channels: calls.size, counts: totals, notTauri };
}

export function tauriCoverage(ipc: Map<string, IpcCounts>, file = TAURI_IPC_DOC): TauriCoverage | null {
  const statuses = tauriStatuses(file);
  if (!statuses) return null;
  const scenarios: ScenarioCoverage[] = [];
  for (const [scenario, counts] of ipc) {
    const coverage = scenarioCoverage(scenario, counts, statuses);
    if (coverage) scenarios.push(coverage);
  }
  return { doc: file, docChangedAt: statSync(file).mtime.toISOString(), scenarios };
}

export function coverageMarkdown(coverage: TauriCoverage, source: string): string {
  const lines = [
    "# Tauri coverage of the e2e scenarios",
    "",
    `IPC channels that each scenario used in the Electron app (${source}), with their status in`,
    `\`${coverage.doc.replace(`${REPO}/`, "")}\` (changed ${coverage.docChangedAt ?? "?"}). TAURI = the Tauri shell answers the`,
    "channel today. A scenario can run on Tauri when every channel it uses is TAURI (events included).",
    "",
    "| scenario | channels | TAURI | TAURI-FLAG | PORT | SHELL-FEAT | unknown |",
    "|---|---|---|---|---|---|---|",
  ];
  for (const row of coverage.scenarios) {
    const counts = row.counts;
    lines.push(
      `| ${row.scenario} | ${row.channels} | ${counts.TAURI} | ${counts["TAURI-FLAG"]} | ${counts.PORT} | ${counts["SHELL-FEAT"]} | ${counts.unknown} |`,
    );
  }
  lines.push("", "## Channels that Tauri does not answer yet", "");
  for (const row of coverage.scenarios) {
    if (row.notTauri.length === 0) continue;
    const list = row.notTauri.map(
      (entry) => `\`${entry.channel}\`${entry.status === "PORT" ? "" : ` (${entry.status})`}`,
    );
    lines.push(`- ${row.scenario} (${row.notTauri.length}): ${list.join(", ")}`);
  }
  return `${lines.join("\n")}\n`;
}

function mergeIpc(files: Array<Map<string, IpcCounts>>): Map<string, IpcCounts> {
  const merged = new Map<string, IpcCounts>();
  for (const file of files) {
    for (const [scenario, counts] of file) {
      const total = merged.get(scenario) ?? { invoke: {}, send: {}, push: {} };
      for (const kind of ["invoke", "send", "push"] as const) {
        for (const [channel, count] of Object.entries(counts[kind])) {
          total[kind][channel] = (total[kind][channel] ?? 0) + count;
        }
      }
      merged.set(scenario, total);
    }
  }
  return merged;
}

export function writeTauriCoverage(runDir: string, profiles = ["off", "all"]): TauriCoverage | null {
  const used: string[] = [];
  const files: Array<Map<string, IpcCounts>> = [];
  for (const profile of profiles) {
    const ipc = readIpcFile(join(runDir, "profiles", profile, "ipc.json"));
    if (!ipc) continue;
    used.push(profile);
    files.push(ipc);
  }
  if (files.length === 0) return null;
  const coverage = tauriCoverage(mergeIpc(files));
  if (!coverage) return null;
  const source = `flag sets ${used.map((name) => `\`${name}\``).join(" and ")}, merged`;
  writeFileSync(join(runDir, "tauri-coverage.json"), `${JSON.stringify(coverage, null, 2)}\n`);
  writeFileSync(join(runDir, "tauri-coverage.md"), coverageMarkdown(coverage, source));
  return coverage;
}

import { dlopen, FFIType } from "bun:ffi";
import { execFileSync } from "node:child_process";
import { appendFileSync, readFileSync } from "node:fs";
import { homedir } from "node:os";
import { join } from "node:path";
import { isDynamicRecord } from "@codebot/contracts/runtime-values";
import { readScriptArguments } from "./script-arguments";

const USAGE = `Usage:
  bun scripts/window-memory-log.ts --out=<file> [--hours=24] [--every=5]
  bun scripts/window-memory-log.ts --report=<file>

Reads the memory of the installed app every few minutes and adds one line to the file. The report shows one row for
each app version and app start. The script only reads: it uses ps, footprint and the health log of the app.`;

const APP = "/Applications/CodeBot.app";
const HEALTH = join(homedir(), "Library/Application Support/CodeBot/logs/main/health.ndjson");
const MINUTE = 60_000;

const parsed = readScriptArguments({
  usage: USAGE,
  options: {
    out: { type: "string" },
    report: { type: "string" },
    hours: { type: "string", default: "24" },
    every: { type: "string", default: "5" },
  },
});
if (!parsed) process.exit(0);

interface Sample {
  at: string;
  version: string;
  app: number;
  upHours: number;
  page?: number;
  pageHours?: number;
  pageMb: number;
  pageMallocMb: number;
  pages: number;
  logWindowMb: number | null;
  workingAgents: number | null;
}

const run = (command: string, args: string[]) => execFileSync(command, args, { encoding: "utf8", maxBuffer: 64 << 20 });
const megabytes = (amount = "0", unit = "MB") =>
  Number(amount) * (unit === "GB" ? 1024 : unit === "MB" ? 1 : unit === "KB" ? 1 / 1024 : 1 / 1048576);
const middle = (values: number[]) => values.toSorted((left, right) => left - right)[values.length >> 1] ?? 0;

function numberIn(value: unknown, key: string): number | null {
  return isDynamicRecord(value) && typeof value[key] === "number" ? value[key] : null;
}

function lastHealth(): { windowMb: number | null; workingAgents: number | null } {
  const line = readFileSync(HEALTH, "utf8").trimEnd().split("\n").at(-1) ?? "{}";
  return {
    windowMb: numberIn(JSON.parse(line), "windowMb"),
    workingAgents: numberIn(JSON.parse(line), "workingAgents"),
  };
}

function hoursOf(time: string): number {
  const [days, clock] = time.includes("-") ? time.split("-") : ["0", time];
  const seconds = (clock ?? "0").split(":").reduce((sum, part) => sum * 60 + Number(part), 0);
  return Number(days) * 24 + seconds / 3_600;
}

function sample(ownerOf: (pid: number) => number): Sample | null {
  const processes = run("ps", ["-axo", "pid=,etime=,comm="])
    .split("\n")
    .map((row) => /^\s*(\d+)\s+(\S+)\s+(.+)$/u.exec(row))
    .filter((row) => row !== null)
    .map(([, pid, time, name]) => ({ pid: Number(pid), time: time ?? "0", name: name ?? "" }));
  const app = processes.find((entry) => entry.name.startsWith(`${APP}/Contents/MacOS/codebot-tauri-shell`));
  if (!app) return null;
  const pages = processes
    .filter((entry) => entry.name.endsWith("com.apple.WebKit.WebContent") && ownerOf(entry.pid) === app.pid)
    .map((entry) => {
      const text = run("footprint", [String(entry.pid)]);
      const total = /Footprint: ([\d.]+) (KB|MB|GB)/u.exec(text);
      const malloc = /^\s*([\d.]+) (B|KB|MB|GB)\s.*WebKit Malloc/mu.exec(text);
      return {
        pid: entry.pid,
        hours: hoursOf(entry.time),
        mb: megabytes(total?.[1], total?.[2]),
        malloc: megabytes(malloc?.[1], malloc?.[2]),
      };
    })
    .toSorted((left, right) => right.mb - left.mb);
  const health = lastHealth();
  return {
    at: new Date().toISOString(),
    version: run("defaults", ["read", `${APP}/Contents/Info`, "CFBundleShortVersionString"]).trim(),
    app: app.pid,
    upHours: Math.round(hoursOf(app.time) * 100) / 100,
    page: pages[0]?.pid ?? 0,
    pageHours: Math.round((pages[0]?.hours ?? 0) * 100) / 100,
    pageMb: Math.round(pages[0]?.mb ?? 0),
    pageMallocMb: Math.round(pages[0]?.malloc ?? 0),
    pages: pages.length,
    logWindowMb: health.windowMb,
    workingAgents: health.workingAgents,
  };
}

function isSample(value: unknown): value is Sample {
  return isDynamicRecord(value) && typeof value.version === "string" && typeof value.pageMb === "number";
}

function report(file: string): void {
  const starts = new Map<string, Sample[]>();
  const lines = readFileSync(file, "utf8").trimEnd().split("\n");
  for (const value of lines.map((line) => JSON.parse(line)).filter(isSample)) {
    const key = `${value.version} (app ${value.app}, page ${value.page ?? "not known"})`;
    starts.set(key, [...(starts.get(key) ?? []), value]);
  }
  const rows = [...starts].map(([start, samples]) => {
    const part = Math.max(1, Math.floor(samples.length / 4));
    const pages = samples.map((entry) => entry.pageMb);
    const up = samples.map((entry) => entry.pageHours ?? entry.upHours);
    const hours = middle(up.slice(-part)) - middle(up.slice(0, part));
    const growth = middle(pages.slice(-part)) - middle(pages.slice(0, part));
    return [
      start,
      `${samples.length} samples, page open for ${Math.round((up.at(-1) ?? 0) * 10) / 10} h`,
      `page first ${pages[0]} MB, middle ${middle(pages)} MB, highest ${Math.max(...pages)} MB, last ${pages.at(-1)} MB`,
      hours >= 1 ? `growth ${Math.round(growth / hours)} MB each hour` : "too short for a growth number",
      `health log middle ${middle(samples.map((entry) => entry.logWindowMb ?? 0))} MB`,
    ].join("\n  ");
  });
  process.stdout.write(`${rows.join("\n")}\n`);
}

if (parsed.values.report) report(parsed.values.report);
else {
  const out = parsed.values.out;
  if (!out) throw new Error("Give --out=<file> or --report=<file>.");
  const system = dlopen("/usr/lib/libSystem.B.dylib", {
    responsibility_get_pid_responsible_for_pid: { args: [FFIType.i32], returns: FFIType.i32 },
  });
  const end = Date.now() + Number(parsed.values.hours) * 60 * MINUTE;
  for (;;) {
    try {
      const found = sample((pid) => system.symbols.responsibility_get_pid_responsible_for_pid(pid));
      if (found) appendFileSync(out, `${JSON.stringify(found)}\n`);
    } catch (error) {
      process.stderr.write(`${String(error).slice(0, 200)}\n`);
    }
    const wait = Number(parsed.values.every) * MINUTE;
    if (Date.now() + wait > end) break;
    await Bun.sleep(wait);
  }
}

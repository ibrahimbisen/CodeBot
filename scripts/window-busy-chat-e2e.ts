import { execFileSync } from "node:child_process";
import { mkdtempSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { say, sleep } from "./chat-e2e-support";
import { World, waitForTurn } from "./server-connection-e2e/world";

const number = (name: string, fallback: number) => Number(process.env[name] ?? fallback);
const MINUTES = number("WB_MINUTES", 20);
const WARM_UP_MINUTES = number("WB_WARM_UP_MINUTES", 8);
const AGENTS = number("WB_AGENTS", 6);
const REPORT_SECONDS = number("WB_REPORT_SECONDS", 3);
const SAMPLE_SECONDS = number("WB_SAMPLE_SECONDS", 60);
const CROWD_HELPERS = number("WB_HELPERS", 0);
const GROWTH_LIMIT_MB = number("WB_GROWTH_LIMIT_MB", 60);
const COLLECT = process.env.WB_COLLECT !== "0";
const FREE_FLOOR_PERCENT = 12;
const MESSAGE_LIMIT = 300;

const world = new World({ noClientApp: true });
const run = (command: string, args: string[]) => execFileSync(command, args, { encoding: "utf8", maxBuffer: 64 << 20 });

const megabytes = (amount = "0", unit = "B") =>
  Number(amount) * (unit === "GB" ? 1024 : unit === "MB" ? 1 : unit === "KB" ? 1 / 1024 : 1 / 1048576);

function footprint(pid: number): { total: number; malloc: number } {
  let text = "";
  try {
    text = run("footprint", ["-p", String(pid)]);
  } catch {
    return { total: 0, malloc: 0 };
  }
  const total = /Footprint: ([\d.]+) (B|KB|MB|GB)/u.exec(text);
  let malloc = 0;
  for (const line of text.split("\n")) {
    const row = /^\s*([\d.]+) (B|KB|MB|GB)\s.*?\s\d+\s{2,}WebKit Malloc/u.exec(line);
    if (row) malloc += megabytes(row[1], row[2]);
  }
  return { total: megabytes(total?.[1], total?.[2]), malloc };
}

async function ownPage(): Promise<number> {
  const { webContent: pid } = await world.host.call<{ webContent: number }>(
    `async () => window.__TAURI__.core.invoke("shell_test_processes")`,
  );
  if (!pid) throw new Error("no page process");
  return pid;
}

const COUNT_EVENTS = `async () => {
  window.__eventBytes = 0;
  const json = Response.prototype.json;
  Response.prototype.json = async function () {
    if (!this.url.includes("app_events_read")) return json.call(this);
    const text = await this.text();
    window.__eventBytes += text.length;
    return JSON.parse(text);
  };
  return true;
}`;
const TAKE_EVENT_BYTES = `async () => { const bytes = window.__eventBytes; window.__eventBytes = 0; return bytes; }`;
const HELD_MESSAGES = `async () => {
  const rows = document.querySelectorAll(".conversation-scroll:not(.agent-thread-scroll) .virtual-chat-row");
  return Math.max(-1, ...[...rows].map((row) => Number(row.dataset.index))) + 1;
}`;
const COLLECT_GARBAGE = `async () => {
  for (let round = 0; round < 2; round += 1) {
    await window.__TAURI__.core.invoke("shell_test_collect");
    await new Promise((done) => setTimeout(done, 1500));
  }
  return true;
}`;

interface Row {
  minute: number;
  windowMb: number;
  mallocMb: number;
  eventKbPerSecond: number;
  messages: number;
}

const rows: Row[] = [];
let sampledAt = Date.now();

async function sample(pid: number, started: number): Promise<void> {
  if (COLLECT) await world.host.call(COLLECT_GARBAGE);
  const { total, malloc } = footprint(pid);
  const bytes = await world.host.call<number>(TAKE_EVENT_BYTES);
  const now = Date.now();
  const row = {
    minute: Math.round((now - started) / 6_000) / 10,
    windowMb: Math.round(total),
    mallocMb: Math.round(malloc),
    eventKbPerSecond: Math.round(bytes / 1024 / ((now - sampledAt) / 1_000)),
    messages: await world.host.call<number>(HELD_MESSAGES),
  };
  sampledAt = now;
  rows.push(row);
  say(JSON.stringify(row));
}

const send = (agentId: string, text: string) =>
  world.host.call(
    `async ({ agentId, text }) => { await window.codebot.agent.sendMessage({ agentId, text, clientMessageId: crypto.randomUUID() }); return true; }`,
    { agentId, text },
  );

const middle = (values: number[]) => values.toSorted((left, right) => left - right)[values.length >> 1] ?? 0;

let failed = false;
try {
  await waitForTurn(1);
  world.runDir = mkdtempSync(join(process.env.CODEBOT_E2E_RUN_ROOT ?? tmpdir(), "busy-chat-"));
  world.accountPort = 0;
  await world.startAccount();
  world.closers.push(() => world.service.stop());
  await world.startHostApp();
  const ids: string[] = [];
  for (let index = 0; index < AGENTS; index += 1)
    ids.push(
      await world.host.call<string>(
        `async (name) => (await window.codebot.agent.createAgent({ name, description: "Test", avatarSeed: crypto.randomUUID(), avatarHue: null, avatarColor: null, initialMessage: "hello" }, "local")).id`,
        `Busy ${index + 1}`,
      ),
    );
  await sleep(15_000);
  await world.host.call(COUNT_EVENTS);
  const working = ids.at(-1) ?? "";
  const opened = await world.host.call<boolean>(
    `async (name) => { const row = [...document.querySelectorAll(".agent-row")].find((row) => row.textContent.includes(name)); row?.click(); return !!row; }`,
    `Busy ${AGENTS}`,
  );
  if (!opened) throw new Error("the chat of the working agent did not open");
  const pid = await ownPage();
  const started = Date.now();
  if (CROWD_HELPERS)
    await send(ids[0] ?? "", `[claude crowd] seconds=${Math.round(MINUTES * 60)} helpers=${CROWD_HELPERS}`);
  let sampleAt = started;
  while (Date.now() < started + MINUTES * 60_000) {
    await send(working, "[claude soak] work").catch((error) => say(String(error)));
    if (Date.now() >= sampleAt) {
      sampleAt += SAMPLE_SECONDS * 1_000;
      await sample(pid, started);
      const free = Number(/free percentage: (\d+)/u.exec(run("memory_pressure", ["-Q"]))?.[1] ?? "100");
      if (free < FREE_FLOOR_PERCENT) throw new Error(`only ${free}% of the memory is free`);
    }
    await sleep(REPORT_SECONDS * 1_000);
  }
  const warm = rows.filter((row) => row.minute >= WARM_UP_MINUTES);
  if (warm.length < 6) throw new Error("the run is too short");
  const third = Math.floor(warm.length / 3);
  const growth =
    middle(warm.slice(-third).map((row) => row.mallocMb)) - middle(warm.slice(0, third).map((row) => row.mallocMb));
  const events = middle(warm.map((row) => row.eventKbPerSecond));
  say(JSON.stringify({ growthMb: growth, eventKbPerSecond: events }));
  const messages = Math.max(...rows.map((row) => row.messages));
  if (messages > MESSAGE_LIMIT) throw new Error(`the open chat holds ${messages} messages`);
  if (COLLECT && growth > GROWTH_LIMIT_MB) throw new Error(`the window memory grew ${growth} MB after the warm-up`);
} catch (error) {
  failed = true;
  say(`ERROR ${error instanceof Error ? (error.stack ?? error.message) : String(error)}`);
} finally {
  await world.stop();
}
say(`RESULT: ${failed ? "FAIL" : "PASS"}`);
process.exit(failed ? 1 : 0);

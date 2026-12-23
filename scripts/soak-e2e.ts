import { execFileSync } from "node:child_process";
import { chmodSync, mkdtempSync, readFileSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { Checks } from "./account-e2e-support";
import { SHELL, say, sleep } from "./chat-e2e-support";
import { World, waitForTurn } from "./server-connection-e2e/world";

const OWNER = "Ada Owner";
const MINUTES = Number(process.env.SOAK_MINUTES ?? "30");
const AGENTS = Number(process.env.SOAK_AGENTS ?? "6");
const SEND_EVERY_MS = Number(process.env.SOAK_SEND_MS ?? "20000");
const SWITCH_CHATS = process.env.SOAK_SWITCH_CHATS !== "0";
const FREE_FLOOR_PERCENT = 25;
const checks = new Checks();
const wrapper = join(mkdtempSync(join(tmpdir(), "soak-")), "codebot-tauri-shell-soak");
writeFileSync(wrapper, `#!/bin/sh\nulimit -S -n 256\nexec "${SHELL}" "$@"\n`);
chmodSync(wrapper, 0o755);
const world = new World({ noClientApp: true, hostShell: wrapper });

const run = (command: string, args: string[]) => execFileSync(command, args, { encoding: "utf8" });

interface Row {
  minute: number;
  files: number;
  threads: number;
  memoryMb: number;
  children: number;
  answerMs: number;
  hooks: number;
  slowestHookMs: number;
  windowMb: number;
  mallocMb: number;
  graphicsMb: number;
  otherPagesMb: number;
  dom: number;
  intervals: number;
  objectUrls: number;
  framesPerSecond: number;
  animations: number;
}

interface PageCounts {
  dom: number;
  intervals: number;
  objectUrls: number;
  frames: number;
  animations: number;
}

const webContent = () =>
  run("ps", ["-axo", "pid=,comm="])
    .split("\n")
    .filter((row) => row.endsWith("com.apple.WebKit.WebContent"))
    .map((row) => Number(row.trim().split(/\s+/u)[0]));
let others = new Set<number>();

const megabytes = (amount: string, unit: string) =>
  Number(amount) * (unit === "GB" ? 1024 : unit === "MB" ? 1 : unit === "KB" ? 1 / 1024 : 1 / 1048576);

function footprint(pid: number): { total: number; malloc: number; graphics: number } {
  let total = 0;
  let malloc = 0;
  let graphics = 0;
  let text = "";
  try {
    text = run("footprint", ["-p", String(pid)]);
  } catch {
    return { total, malloc, graphics };
  }
  for (const line of text.split("\n")) {
    const whole = /Footprint: ([\d.]+) (B|KB|MB|GB)/u.exec(line);
    if (whole) total = megabytes(whole[1] ?? "0", whole[2] ?? "B");
    const row = /^\s*([\d.]+) (B|KB|MB|GB)\s.*\s{3,}(\S.*)$/u.exec(line);
    if (!row) continue;
    const size = megabytes(row[1] ?? "0", row[2] ?? "B");
    if (row[3] === "WebKit Malloc") malloc += size;
    if (row[3]?.includes("(graphics)")) graphics += size;
  }
  return { total, malloc, graphics };
}

const COUNTERS = `async () => {
  if (!window.__soak) {
    const soak = (window.__soak = { intervals: new Set(), urls: new Set(), frames: 0 });
    const every = window.setInterval.bind(window);
    const stopEvery = window.clearInterval.bind(window);
    window.setInterval = (...args) => { const id = every(...args); soak.intervals.add(id); return id; };
    window.clearInterval = (id) => { soak.intervals.delete(id); stopEvery(id); };
    const create = URL.createObjectURL.bind(URL);
    const revoke = URL.revokeObjectURL.bind(URL);
    URL.createObjectURL = (value) => { const url = create(value); soak.urls.add(url); return url; };
    URL.revokeObjectURL = (url) => { soak.urls.delete(url); revoke(url); };
    const frame = window.requestAnimationFrame.bind(window);
    window.requestAnimationFrame = (callback) => frame((at) => { soak.frames += 1; callback(at); });
  }
  const soak = window.__soak;
  const frames = soak.frames;
  soak.frames = 0;
  return { dom: document.getElementsByTagName("*").length, intervals: soak.intervals.size, objectUrls: soak.urls.size, frames, animations: document.getAnimations().length };
}`;

const openChat = (index: number) =>
  world.host.call(
    `async (index) => { const rows = [...document.querySelectorAll("[data-chat-id]")]; const row = rows[index % Math.max(rows.length, 1)]; (row?.querySelector("button") ?? row)?.click(); return rows.length; }`,
    index,
  );

function hooks(): { asked: number; slowest: number } {
  let asked = 0;
  let slowest = 0;
  for (const line of readFileSync(join(world.host.dir, "claude.jsonl"), "utf8").split("\n")) {
    if (!line.includes('"soak"')) continue;
    const entry: { asked: number; slowest: number } = JSON.parse(line);
    asked += entry.asked;
    slowest = Math.max(slowest, entry.slowest);
  }
  return { asked, slowest };
}

async function measure(minute: number): Promise<Row> {
  const pid = String(world.host.child.pid);
  const started = Date.now();
  await world.online(OWNER, 60_000);
  const answer = await world.ask(OWNER, "GET", "/v1/agents");
  if (answer.status !== 200) throw new Error(`the host answered ${answer.status}`);
  const answerMs = Date.now() - started;
  const files = run("lsof", ["-n", "-P", "-p", pid])
    .split("\n")
    .filter((row) => /^\S+\s+\d+\s+\S+\s+\d/u.test(row)).length;
  const threads = run("ps", ["-M", "-p", pid]).trim().split("\n").length - 1;
  const memoryMb = Math.round(Number(run("ps", ["-o", "rss=", "-p", pid]).trim()) / 1024);
  const children = run("ps", ["-axo", "ppid="])
    .split("\n")
    .filter((row) => row.trim() === pid).length;
  const { asked, slowest } = hooks();
  const pages = webContent()
    .filter((id) => !others.has(id))
    .map(footprint)
    .sort((left, right) => right.total - left.total);
  const [main = { total: 0, malloc: 0, graphics: 0 }, ...rest] = pages;
  const counts = await world.host.call<PageCounts>(COUNTERS);
  return {
    minute,
    files,
    threads,
    memoryMb,
    children,
    answerMs,
    hooks: asked,
    slowestHookMs: slowest,
    windowMb: Math.round(main.total),
    mallocMb: Math.round(main.malloc),
    graphicsMb: Math.round(main.graphics),
    otherPagesMb: Math.round(rest.reduce((sum, page) => sum + page.total, 0)),
    dom: counts.dom,
    intervals: counts.intervals,
    objectUrls: counts.objectUrls,
    framesPerSecond: Math.round(counts.frames / 60),
    animations: counts.animations,
  };
}

let passed = false;
const rows: Row[] = [];
try {
  await waitForTurn(1);
  await world.start();
  others = new Set(webContent());
  await world.startHost();
  await world.startPage();
  await world.addPeer(OWNER);
  await world.online(OWNER);
  const ids: string[] = [];
  for (let index = 0; index < AGENTS; index += 1) {
    ids.push(
      await world.host.call<string>(
        `async (name) => (await window.codebot.agent.createAgent({ name, description: "Test", avatarSeed: crypto.randomUUID(), avatarHue: null, avatarColor: null, initialMessage: "hello" }, "local")).id`,
        `Soak ${index + 1}`,
      ),
    );
  }
  await world.host.call<PageCounts>(COUNTERS);
  const start = Date.now();
  let next = start;
  while (Date.now() - start < MINUTES * 60_000) {
    const sending = Date.now();
    for (const agentId of ids) {
      await world.host
        .call(
          `async (agentId) => { await window.codebot.agent.sendMessage({ agentId, text: "[claude soak] work", clientMessageId: crypto.randomUUID() }); return true; }`,
          agentId,
        )
        .catch((error) => say(`send: ${String(error)}`));
    }
    if (Date.now() >= next) {
      const row = await measure(Math.round((Date.now() - start) / 60_000));
      rows.push(row);
      say(JSON.stringify(row));
      next += 60_000;
      if (SWITCH_CHATS) await openChat(rows.length);
      const free = Number(/free percentage: (\d+)/u.exec(run("memory_pressure", ["-Q"]))?.[1] ?? "100");
      if (free < FREE_FLOOR_PERCENT) {
        say(`stopping: only ${free}% of the memory is free`);
        break;
      }
    }
    await sleep(Math.max(1_000, SEND_EVERY_MS - (Date.now() - sending)));
  }
  const middle = rows[Math.floor(rows.length / 3)];
  const last = rows.at(-1);
  if (!middle || !last) throw new Error("the soak was too short to compare");
  checks.add("agents asked hooks", last.hooks > 0, { hooks: last.hooks });
  checks.add("open files stay flat", last.files <= middle.files + 20, { middle: middle.files, last: last.files });
  checks.add("threads stay flat", last.threads <= middle.threads + 10, { middle: middle.threads, last: last.threads });
  checks.add("the host answers in time to the end", Math.max(...rows.map((row) => row.answerMs)) < 10_000);
  checks.add("no hook answer took 10 seconds", last.slowestHookMs < 10_000, { slowest: last.slowestHookMs });
  passed = await checks.writeReport("soak");
} catch (error) {
  say(`ERROR ${error instanceof Error ? (error.stack ?? error.message) : String(error)}`);
} finally {
  say(JSON.stringify(rows));
  await world.stop();
}
say(`RESULT: ${passed ? "PASS" : "FAIL"}`);
process.exit(passed ? 0 : 1);

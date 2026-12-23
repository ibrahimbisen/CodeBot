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
const SEND_EVERY_MS = 20_000;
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
}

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
  return { minute, files, threads, memoryMb, children, answerMs, hooks: asked, slowestHookMs: slowest };
}

let passed = false;
const rows: Row[] = [];
try {
  await waitForTurn(1);
  await world.start();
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

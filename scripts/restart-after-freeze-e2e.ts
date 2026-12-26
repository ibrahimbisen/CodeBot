/**
 * "Restart after a crash or freeze" with a hidden test app on its own data folder: the app is stopped with SIGSTOP, the
 * watcher ends it and starts it again, and the agent that worked gets one message. Then a crash (SIGKILL) and a normal
 * quit. macOS. The times are short (`CODEBOT_SHELL_TEST_RESTART`).
 *
 *   cargo build -p codebot-tauri-shell && bun x vite build --config crates/tauri-shell/web/vite.config.ts
 *   CODEBOT_E2E_SHELL_BIN=<the built program> bun scripts/restart-after-freeze-e2e.ts
 *
 * It signals only processes that run the program under test with this test's data folder.
 */
import { spawn, spawnSync } from "node:child_process";
import { existsSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { SHELL, say, sleep, startOwner, until } from "./chat-e2e-support";

const root = mkdtempSync(join(tmpdir(), "codebot-restart-e2e-"));
const userData = join(root, "user-data");
const guard = join(userData, "restart-guard");
const notifications = join(root, "notifications.jsonl");
const failures: string[] = [];
const check = (name: string, ok: boolean, detail = "") => {
  say(`${ok ? "ok  " : "FAIL"} ${name}${detail ? ` (${detail})` : ""}`);
  if (!ok) failures.push(name);
};
const text = (file: string) => (existsSync(file) ? readFileSync(file, "utf8") : "");
function json<T>(name: string): T {
  const value: T = JSON.parse(text(join(guard, name)) || "null");
  return value;
}
const ps = (...args: string[]) => spawnSync("ps", args, { encoding: "utf8" }).stdout.trim();

interface Row {
  pid: number;
  parent: number;
  state: string;
  rss: number;
  command: string;
}
const processes = (): Row[] =>
  ps("-axo", "pid=,ppid=,state=,rss=,command=")
    .split("\n")
    .flatMap((line) => {
      const found = /^\s*(\d+)\s+(\d+)\s+(\S+)\s+(\d+)\s+(.*)$/u.exec(line);
      if (!found) return [];
      const [, pid, parent, state, rss, command = ""] = found;
      return [{ pid: Number(pid), parent: Number(parent), state: state ?? "", rss: Number(rss), command }];
    });
const alive = (pid: number) => processes().some((row) => row.pid === pid && !row.state.startsWith("Z"));
const watchers = () => processes().filter((row) => row.command.includes(`--codebot-restart-watcher ${userData}`));
/** The app processes of this test: the program under test that the data folder's lock or heartbeat knows. */
const copies = () =>
  processes().filter((row) => row.command === SHELL && !row.state.startsWith("Z") && ofThisTest(row.pid));
const ofThisTest = (pid: number) => spawnSync("lsof", ["-p", `${pid}`], { encoding: "utf8" }).stdout.includes(userData);
const heartbeat = () => json<{ pid: number; beat: number } | null>("heartbeat.json");
const childrenOf = (pid: number): Row[] => {
  const all = processes();
  const found: Row[] = [];
  const parents = [pid];
  for (let parent = parents.pop(); parent !== undefined; parent = parents.pop())
    for (const row of all.filter(
      (one) => one.parent === parent && !one.command.includes("--codebot-restart-watcher"),
    )) {
      found.push(row);
      parents.push(row.pid);
    }
  return found;
};
/** Signals the app of this test only: the program under test, registered in this test's data folder. */
function signalApp(signal: NodeJS.Signals): number {
  const pid = heartbeat()?.pid ?? 0;
  const row = processes().find((one) => one.pid === pid);
  if (pid <= 1 || !row?.command.startsWith(SHELL)) throw new Error(`Not the app of this test: ${pid} ${row?.command}`);
  process.kill(pid, signal);
  return pid;
}
const newApp = (old: number, label: string) =>
  until(
    label,
    async () => heartbeat(),
    (value) => value !== null && value.pid !== old && value.beat > 0,
    150_000,
  );
/** The turns that the fake Claude got with the automatic message, by its last words. */
const sent = () =>
  text(join(root, "claude.jsonl"))
    .split("\n")
    .filter((line) => line.startsWith('{"turn":') && line.includes("start them again if you still need them")).length;

/** A process that is not the app's: it must live through every restart. */
const foreign = spawn("/bin/sleep", ["900"], { stdio: "ignore" });
let steps: { stop(): unknown } | undefined;

try {
  const environment = { CODEBOT_SHELL_TEST_RESTART: "2,30,15,5", CODEBOT_TEST_NOTIFICATIONS_FILE: notifications };
  const app = await startOwner(root, "http://127.0.0.1:1", SHELL, environment);
  steps = app.steps;
  if (!(await app.steps.waitForHello(120_000))) throw new Error(`The page did not start. See ${app.log}.`);
  const call = <R>(source: string, arg?: unknown) => app.steps.run<R>(source, arg ?? null, 60_000);
  const agentId = await call<string>(
    `async () => (await window.codebot.agent.createAgent({ name: "Worker", description: "Test", avatarSeed: "seed", avatarHue: null, avatarColor: null, initialMessage: "[claude long] do the work" }, "local")).id`,
  );
  const works = () =>
    until(
      "the list of working agents",
      async () => text(join(guard, "working.json")),
      (list) => list.includes(agentId),
    );
  await works();
  const first = heartbeat()?.pid ?? 0;
  check("one watcher for the data folder", watchers().length === 1, `${watchers().length}`);
  check(
    "the watcher is not in the app's process group",
    ps("-o", "pgid=", "-p", `${watchers()[0]?.pid}`) !== ps("-o", "pgid=", "-p", `${first}`),
  );
  const before = childrenOf(first);
  check(
    "the agent has a process",
    before.some((row) => row.command.includes("fake-claude")),
    `${before.length} children`,
  );
  say(`     watcher memory: ${Math.round((watchers()[0]?.rss ?? 0) / 1024)} MB`);

  say("--- freeze (SIGSTOP)");
  const stoppedAt = Date.now();
  signalApp("SIGSTOP");
  await newApp(first, "the app after the freeze");
  const second = heartbeat()?.pid ?? 0;
  check(
    "a frozen app is ended and started again",
    !alive(first) && second !== first,
    `${Math.round((Date.now() - stoppedAt) / 1000)} s`,
  );
  check(
    "the children of the frozen app are ended",
    before.every((row) => !alive(row.pid)),
  );
  check("a foreign process is not touched", alive(foreign.pid ?? 0));
  await until(
    "the message to the agent",
    async () => sent(),
    (count) => count >= 1,
    90_000,
  );
  await sleep(30_000);
  check("the agent is told once", sent() === 1, `${sent()}`);
  check(
    "one notification",
    text(notifications).split("CodeBot froze and was restarted. 1 agent continues.").length === 2,
    text(notifications).slice(0, 300),
  );
  check("still one watcher", watchers().length === 1, `${watchers().length}`);
  say(`     watcher memory: ${Math.round((watchers()[0]?.rss ?? 0) / 1024)} MB`);

  say("--- watcher gone");
  const gone = watchers()[0]?.pid ?? 0;
  process.kill(gone, "SIGKILL");
  await until(
    "a new watcher",
    async () => watchers(),
    (list) => list.length === 1 && list[0]?.pid !== gone,
    30_000,
  );
  check("the app starts its watcher again", true);

  /** A new long turn of the agent; answers the processes of the app then. */
  const work = async () => {
    const pid = heartbeat()?.pid ?? 0;
    const listed = async () => text(join(guard, "working.json")).includes(agentId);
    await until("the agent is idle", listed, (there) => !there, 60_000);
    await app.steps.run(
      `async (agentId) => { await window.codebot.agent.sendMessage({ agentId, text: "[claude long] more work", mode: "queue" }, "local"); return true; }`,
      agentId,
      60_000,
    );
    await works();
    await sleep(8_000);
    return childrenOf(pid);
  };

  say("--- freeze of a process that runs (every worker of the runtime blocks)");
  const busy = await work();
  writeFileSync(join(guard, "test-block-runtime"), "");
  await until(
    "the block",
    async () => existsSync(join(guard, "test-block-runtime")),
    (there) => !there,
    30_000,
  );
  check(
    "the frozen process is not stopped",
    !(processes().find((row) => row.pid === second)?.state ?? "T").startsWith("T"),
  );
  await newApp(second, "the app after the block");
  const third = heartbeat()?.pid ?? 0;
  check("an app that runs but does not work is ended and started again", !alive(second) && third !== second);
  check("its children are ended", busy.length > 0 && busy.every((row) => !alive(row.pid)), `${busy.length}`);
  await until(
    "the second message",
    async () => sent(),
    (count) => count >= 2,
    90_000,
  );
  await sleep(20_000);
  check("the agent is told once more", sent() === 2, `${sent()}`);

  say("--- force quit of a frozen app, then a start by the person");
  const held = await work();
  signalApp("SIGSTOP");
  await sleep(5_000);
  signalApp("SIGKILL");
  await sleep(2_000);
  const own = await startOwner(root, "http://127.0.0.1:1", SHELL, environment);
  steps = own.steps;
  await newApp(third, "the app that the person started");
  const fourth = heartbeat()?.pid ?? 0;
  await until(
    "the third message",
    async () => sent(),
    (count) => count >= 3,
    90_000,
  );
  await sleep(30_000);
  check("after a force quit and a start by the person, the agent is told once", sent() === 3, `${sent()}`);
  check("no second copy beside it", fourth === own.child.pid && copies().length === 1, `${copies().length}`);
  check(
    "the children of the force quit app are ended",
    held.length > 0 && held.every((row) => !alive(row.pid)),
    `${held.length}`,
  );

  say("--- crash (SIGKILL), no agent works");
  signalApp("SIGKILL");
  await newApp(fourth, "the app after the crash");
  await sleep(30_000);
  check("a crashed app starts again, and an idle agent gets nothing", sent() === 3, `${sent()}`);
  check(
    "notification of the crash",
    text(notifications).includes("CodeBot stopped unexpectedly and was restarted. No agent was working."),
  );

  say("--- normal quit (SIGTERM)");
  const last = signalApp("SIGTERM");
  await until(
    "the quit",
    async () => alive(last),
    (running) => !running,
    60_000,
  );
  await until(
    "the watcher ends",
    async () => watchers().length,
    (count) => count === 0,
    30_000,
  );
  await sleep(20_000);
  check("a normal quit is not followed by a start", heartbeat()?.pid === last && copies().length === 0);
  say(text(join(guard, "watcher.log")));
} finally {
  // Only what runs with this test's data folder.
  for (const row of watchers()) process.kill(row.pid, "SIGKILL");
  const pid = heartbeat()?.pid ?? 0;
  const left = processes().find((row) => row.pid === pid && row.command.startsWith(SHELL));
  if (left) {
    for (const row of childrenOf(pid)) process.kill(row.pid, "SIGKILL");
    process.kill(pid, "SIGKILL");
  }
  foreign.kill();
  await steps?.stop();
  if (failures.length === 0 && !process.env.CODEBOT_E2E_KEEP) rmSync(root, { recursive: true, force: true });
  else say(`The test folder stays: ${root}`);
}
say(failures.length === 0 ? "passed" : `FAILED: ${failures.join(", ")}`);
process.exit(failures.length === 0 ? 0 : 1);

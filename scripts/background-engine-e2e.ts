import { type ChildProcess, spawnSync } from "node:child_process";
import { existsSync, mkdirSync, mkdtempSync, readFileSync, renameSync, rmSync, writeFileSync } from "node:fs";
import { createConnection } from "node:net";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { SHELL, say, sleep, startOwner, until } from "./chat-e2e-support";

const root = mkdtempSync(join(tmpdir(), "codebot-background-e2e-"));
const userData = join(root, "user-data");
const background = join(userData, "background");
const preference = join(userData, "codebot-app-behavior-preference-v1.json");
const failures: string[] = [];
const report: { name: string; ok: boolean; detail: string }[] = [];
const check = (name: string, ok: boolean, detail = "") => {
  say(`${ok ? "ok  " : "FAIL"} ${name}${detail ? ` (${detail})` : ""}`);
  report.push({ name, ok, detail });
  if (!ok) failures.push(name);
};
const text = (file: string) => (existsSync(file) ? readFileSync(file, "utf8") : "");
const json = <T>(file: string): T | null => {
  const value: T | null = JSON.parse(text(file) || "null");
  return value;
};
const lines = (file: string, part: string) =>
  text(file)
    .split("\n")
    .filter((line) => line.includes(part)).length;
const alive = (pid: number) => {
  const state = spawnSync("ps", ["-o", "state=", "-p", `${pid}`], { encoding: "utf8" }).stdout.trim();
  return state !== "" && !state.startsWith("Z");
};
const owner = () => Number(text(join(userData, "migration", "app.lock")).split("\n")[0] ?? 0);
const endpoint = () => text(join(userData, "migration", "app.lock")).split("\n")[1] ?? "";
const service = () =>
  json<{ label: string; registered: boolean; starts: number }>(join(background, "test-service.json"));
type App = Awaited<ReturnType<typeof startOwner>>;

const jobs: ChildProcess[] = [];
const extras: ChildProcess[] = [];
const ends: string[] = [];
let job: ChildProcess | null = null;
let launchd: NodeJS.Timeout | undefined;

function playLaunchd(app: App) {
  let seen = 0;
  let again = false;
  launchd = setInterval(() => {
    const state = service();
    if (!state) return;
    if (!state.registered) {
      job?.kill("SIGTERM");
      again = false;
      return;
    }
    const asked = state.starts !== seen;
    seen = state.starts;
    if (job || (!asked && !again)) return;
    again = false;
    const started = app.again(["--codebot-background"], "codebot-tauri-shell");
    job = started;
    jobs.push(started);
    started.once("exit", (code, signal) => {
      ends.push(`${started.pid}:${code ?? signal}`);
      if (job === started) job = null;
      again = code !== 0;
    });
  }, 500);
}

const exited = (child: ChildProcess) => child.exitCode !== null || child.signalCode !== null;
const waiting = () => job !== null && !exited(job) && job.pid !== owner();

let steps: { stop(): unknown } | undefined;

try {
  const environment = {
    CODEBOT_SHELL_TEST_BACKGROUND: "app.codebot.desktop.engine.test",
    CODEBOT_SHELL_TEST_RESTART: "2,600,15,5",
    CODEBOT_TEST_NOTIFICATIONS_FILE: join(root, "notifications.jsonl"),
  };
  const app = await startOwner(root, "http://127.0.0.1:1", SHELL, environment);
  steps = app.steps;
  if (!(await app.steps.waitForHello(120_000))) throw new Error(`The page did not start. See ${app.log}.`);
  const call = <R>(source: string, arg?: unknown) => app.steps.run<R>(source, arg ?? null, 60_000);
  const page = () =>
    until(
      "the page answers",
      () => app.steps.run<boolean>(`async () => Boolean(window.codebot)`, null, 5_000),
      (value) => value,
      120_000,
    );
  const get = () =>
    call<{ backgroundEngine: boolean | null; quitGuard: string | null }>(
      `async () => window.codebot.getAppBehaviorPreference()`,
    );
  const set = (backgroundEngine: boolean) =>
    call<{ backgroundEngine: boolean | null; quitGuard: string | null }>(
      `async (value) => window.codebot.setAppBehaviorPreference({ backgroundEngine: value })`,
      backgroundEngine,
    );
  const menu = (id: string) => call(`async (id) => window.__TAURI__.core.invoke("shell_test_menu", { id })`, id);
  const takenOver = (old: number) =>
    until(
      "another process owns the data folder",
      async () => owner(),
      (pid) => pid !== old && alive(pid),
      90_000,
    );

  say("--- switch off");
  const first = owner();
  const before = await get();
  await sleep(3_000);
  check("the switch is off at first", before.backgroundEngine === false, JSON.stringify(before));
  check("off: no background folder and no service", !existsSync(background));
  check("off: one app process", jobs.length === 0 && owner() === first);

  say("--- a save that fails turns nothing on");
  const saved = text(preference);
  if (saved) renameSync(preference, `${preference}.keep`);
  mkdirSync(preference);
  const refusedSave = await set(true).then(
    () => "",
    (error: unknown) => String(error),
  );
  rmSync(preference, { recursive: true });
  if (saved) renameSync(`${preference}.keep`, preference);
  check("failed save: an error and no service", refusedSave !== "" && !service(), refusedSave.slice(0, 120));
  check("failed save: the switch stays off", (await get()).backgroundEngine === false);

  say("--- macOS refuses the service");
  mkdirSync(background, { recursive: true });
  writeFileSync(join(background, "test-service.json"), JSON.stringify({ refused: true }));
  const refused = await set(true).then(
    () => "",
    (error: unknown) => String(error),
  );
  check("refused: the user is told where to allow it", refused.includes("Login Items"), refused.slice(0, 160));
  check("refused: the switch stays off", (await get()).backgroundEngine === false);
  rmSync(background, { recursive: true });

  say("--- switch on while an agent works");
  const agentId = await call<string>(
    `async () => (await window.codebot.agent.createAgent({ name: "Worker", description: "Test", avatarSeed: "seed", avatarHue: null, avatarColor: null, initialMessage: "[claude long] do the work" }, "local")).id`,
  );
  const works = () =>
    until(
      "the agent works",
      async () => text(join(userData, "restart-guard", "working.json")),
      (list) => list.includes(agentId),
    );
  await works();
  playLaunchd(app);
  const on = await set(true);
  check("on: the switch is on", on.backgroundEngine === true && service()?.registered === true);
  check("on: the quit warning is not offered", on.quitGuard === null);
  await until(
    "the waiting copy",
    async () => text(join(background, "background.log")),
    (log) => log.includes("this one waits"),
  );
  check("on: the app was not restarted", owner() === first && waiting());
  await works();

  say("--- Command+Q closes the windows only");
  await menu("app-quit");
  await sleep(3_000);
  check("after Command+Q the same process runs", alive(first) && owner() === first);
  check("after Command+Q the windows are closed", lines(app.log, "CodeBot runs in the background") === 1);
  await works();

  say("--- the Command+Q keys in a window");
  const press = () =>
    call(`async (event) => window.__TAURI__.core.invoke("shell_test_input", { events: [event] })`, {
      kind: "key",
      chars: "q",
      code: 12,
      modifiers: ["meta"],
      queued: true,
    });
  await press();
  await sleep(500);
  await press();
  await sleep(8_000);
  check("Command+Q twice in a window does not end CodeBot", alive(first) && owner() === first);
  check("Command+Q in a window closes the windows", lines(app.log, "CodeBot runs in the background") >= 2);
  await works();

  say("--- a second start shows the window");
  const second = app.again();
  extras.push(second);
  await until("the second start ends", async () => exited(second), Boolean, 30_000);
  check("the second start ends at once", second.exitCode === 0, `${second.exitCode}`);
  await until(
    "the window",
    async () => lines(app.log, "the window is opened from the background"),
    (count) => count === 1,
    20_000,
  );
  check("one process owns the data folder", owner() === first);

  if (process.platform === "darwin") {
    say("--- a quit request from the system (Dock, Activity Monitor)");
    const script = `ObjC.import("AppKit"); $.NSRunningApplication.runningApplicationWithProcessIdentifier(${first}).terminate`;
    const sent = spawnSync("osascript", ["-l", "JavaScript", "-e", script], { encoding: "utf8", timeout: 20_000 });
    await sleep(5_000);
    check("a system quit request keeps CodeBot running", alive(first), `${sent.stdout.trim()} ${sent.stderr.trim()}`);
    check(
      "the request reached the app",
      lines(app.log, "a quit request closed the windows") === 1,
      `${lines(app.log, "a quit request closed the windows")}`,
    );
    check("the request names its sender", lines(app.log, "a quit request from the system") === 1);
  }

  say("--- the service is turned off in System Settings");
  const serviceFile = join(background, "test-service.json");
  const allowed = text(serviceFile);
  writeFileSync(serviceFile, JSON.stringify({ ...JSON.parse(allowed), refused: true }));
  const disallowed = await get();
  check(
    "turned off by macOS: the switch and the quit warning behave as off",
    disallowed.backgroundEngine === false && disallowed.quitGuard !== null,
    JSON.stringify(disallowed),
  );
  writeFileSync(serviceFile, allowed);
  await get();

  say("--- the page process of the window is killed");
  const killed = await call<number>(
    `async () => (await window.__TAURI__.core.invoke("shell_test_processes")).webContent`,
  );
  process.kill(killed, "SIGKILL");
  await sleep(3_000);
  await page();
  check("after the page ended, the same process runs", owner() === first && alive(first));
  await works();
  check("the page works again", true);

  say("--- the app is killed while an agent works");
  const killedAt = Date.now();
  process.kill(first, "SIGKILL");
  const taken = await takenOver(first);
  check(
    "the waiting copy takes over",
    taken === jobs.at(-1)?.pid,
    `${Math.round((Date.now() - killedAt) / 1000)} s, pid ${taken}`,
  );
  await page();
  await until(
    "the message to go on",
    async () => lines(join(root, "claude.jsonl"), "start them again if you still need them"),
    (count) => count >= 1,
    90_000,
  );
  await sleep(15_000);
  const told = lines(join(root, "claude.jsonl"), "start them again if you still need them");
  check("the agent is told to go on exactly once", told === 1, `${told}`);
  const count = () => (json<number[]>(join(background, "takeovers.json")) ?? []).length;
  await sleep(3_000);
  check("the takeover is counted and stays counted", count() === 1, `${count()}`);
  const command = () => spawnSync("ps", ["-o", "command=", "-p", `${owner()}`], { encoding: "utf8" }).stdout.trim();
  check("the service copy shows its full program path", command().startsWith(`${SHELL} `), command());
  check("the takeover has no visible window", lines(app.log, "the window is opened from the background") === 1);

  say("--- the service copy is killed");
  const serviceOwner = owner();
  const killedAgain = Date.now();
  process.kill(serviceOwner, "SIGKILL");
  const restarted = await takenOver(serviceOwner);
  check(
    "launchd starts it again",
    restarted === jobs.at(-1)?.pid,
    `${Math.round((Date.now() - killedAgain) / 1000)} s`,
  );
  await page();
  await sleep(3_000);
  check("a restart of the service copy is counted too", count() === 2, `${count()}`);

  say("--- SIGTERM");
  process.kill(restarted, "SIGTERM");
  const afterStop = await takenOver(restarted);
  check(
    "a stopped service copy starts again",
    ends.some((end) => end === `${restarted}:75`),
    ends.join(" "),
  );
  await page();

  say("--- an older and a newer version start");
  const send = (version: string) =>
    new Promise<string>((resolve, reject) => {
      const socket = createConnection(endpoint());
      socket.once("error", reject);
      socket.once("data", (data) => {
        socket.end();
        resolve(String(data).trim());
      });
      socket.write(`${JSON.stringify({ argv: [SHELL], cwd: "/", version })}\n`);
    });
  check("an older start is answered", (await send("0.0.1")) === "ok");
  await sleep(3_000);
  check("an older start restarts nothing", owner() === afterStop && alive(afterStop));
  check("a newer start is answered", (await send("999.0.0")) === "ok");
  await sleep(2_000);
  check("a newer start is noticed", lines(app.log, "a newer CodeBot was started") === 1);
  await sleep(20_000);
  const afterNewer = owner();
  say(`     after the newer start: owner ${afterStop} -> ${afterNewer}`);
  if (afterNewer !== afterStop) await takenOver(afterStop);
  await page();

  say("--- Quit CodeBot Completely");
  const whole = owner();
  await menu("app-quit-completely");
  await until(
    "the app ends",
    async () => alive(whole),
    (running) => !running,
    60_000,
  );
  await sleep(25_000);
  check("quit completely: nothing runs", !jobs.some((child) => !exited(child)) && !alive(owner()), ends.join(" "));
  const login = app.again(["--codebot-background"]);
  extras.push(login);
  await until("the sign-in start ends", async () => exited(login), Boolean, 30_000);
  check("quit completely: a start at sign-in stays stopped", login.exitCode === 0, `${login.exitCode}`);

  say("--- the user opens CodeBot again");
  const opened = app.again();
  extras.push(opened);
  await until(
    "the app",
    async () => owner(),
    (pid) => pid === opened.pid,
    60_000,
  );
  await page();
  await until("the waiting copy", async () => waiting(), Boolean, 30_000);
  check("after an open the service runs again", waiting() && !existsSync(join(background, "stopped")));

  say("--- switch off with a working agent");
  await call(
    `async (agentId) => { await window.codebot.agent.sendMessage({ agentId, text: "[claude long] more work", mode: "queue" }, "local"); return true; }`,
    agentId,
  );
  await works();
  const off = await set(false);
  check("off: the switch is off", off.backgroundEngine === false && off.quitGuard !== null);
  await until("the service ends", async () => job === null, Boolean, 30_000);
  check("off: the app and the agent go on", owner() === opened.pid);
  await works();
  check("off: the setting is gone from the file", !text(preference).includes("backgroundEngine"));
  process.kill(opened.pid ?? 0, "SIGTERM");
  await until("the quit", async () => exited(opened), Boolean, 60_000);
  await sleep(20_000);
  check("off: a quit is not followed by a start", job === null && !alive(owner()));

  say("--- too many starts");
  if (launchd) clearInterval(launchd);
  writeFileSync(preference, JSON.stringify({ version: 1, menuBar: true, backgroundEngine: true }));
  writeFileSync(join(background, "takeovers.json"), JSON.stringify(Array(5).fill(Date.now())));
  const looping = app.again(["--codebot-background"]);
  extras.push(looping);
  await until("the start ends", async () => exited(looping), Boolean, 30_000);
  check("after five starts in 10 minutes it stays stopped", looping.exitCode === 0, `${looping.exitCode}`);

  say("--- a data folder that takes no lock");
  rmSync(join(background, "takeovers.json"));
  rmSync(join(userData, "migration"), { recursive: true });
  writeFileSync(join(userData, "migration"), "not a folder");
  const locked = app.again(["--codebot-background"]);
  extras.push(locked);
  await until("the start ends", async () => exited(locked), Boolean, 30_000);
  check("without a lock nothing opens the folder", locked.exitCode === 75, `${locked.exitCode}`);
  say(text(join(background, "background.log")));
} finally {
  if (launchd) clearInterval(launchd);
  for (const child of [...jobs, ...extras]) if (!exited(child)) child.kill("SIGKILL");
  const pid = owner();
  if (pid > 1 && alive(pid)) process.kill(pid, "SIGKILL");
  for (const line of spawnSync("ps", ["-axo", "pid=,command="], { encoding: "utf8" }).stdout.split("\n"))
    if (line.includes(`--codebot-restart-watcher ${userData}`)) process.kill(Number.parseInt(line, 10), "SIGKILL");
  await steps?.stop();
  mkdirSync(".codebot-build/background-engine", { recursive: true });
  writeFileSync(".codebot-build/background-engine/report.json", JSON.stringify(report, null, 2));
  if (failures.length === 0 && !process.env.CODEBOT_E2E_KEEP) rmSync(root, { recursive: true, force: true });
  else say(`The test folder stays: ${root}`);
}
say(failures.length === 0 ? "passed" : `FAILED: ${failures.join(", ")}`);
process.exit(failures.length === 0 ? 0 : 1);

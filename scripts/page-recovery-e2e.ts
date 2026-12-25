import { execFileSync } from "node:child_process";
import { readFileSync } from "node:fs";
import { Checks } from "./account-e2e-support";
import { say, sleep, stoppedByPageRule } from "./chat-e2e-support";
import { until, World, waitForTurn } from "./server-connection-e2e/world";

const OWNER = "Ada Owner";
const checks = new Checks();
const world = new World({ noClientApp: true });

function pages(window: string): Array<{ pid: number; path: string }> {
  const log = readFileSync(world.host.log, "utf8")
    .replaceAll(String.fromCharCode(27), "")
    .replace(/\[[0-9;]*m/gu, "");
  return log
    .split("\n")
    .filter((line) => line.includes("The content process of a page."))
    .map((line) => ({
      window: /window=([\w-]+)/u.exec(line)?.[1] ?? "",
      pid: Number(/pid=(\d+)/u.exec(line)?.[1] ?? 0),
      path: /path=(\S+)/u.exec(line)?.[1] ?? "",
    }))
    .filter((entry) => entry.window === window);
}

function kill(pid: number): void {
  const command = execFileSync("ps", ["-o", "comm=", "-p", String(pid)], { encoding: "utf8" });
  if (!command.includes("WebKit.WebContent")) throw new Error(`pid ${pid} is not a web content process`);
  process.kill(pid, "SIGKILL");
}

async function killAndAwaitNext(window: string): Promise<{ path: string; seconds: number }> {
  const before = pages(window).length;
  const last = pages(window).at(-1);
  if (!last) throw new Error(`no content process of ${window} is in the log`);
  const started = Date.now();
  kill(last.pid);
  const next = await until(
    `${window} loads again`,
    async () => pages(window)[before] ?? null,
    (entry) => entry !== null,
    90_000,
  );
  return { path: next?.path ?? "", seconds: (Date.now() - started) / 1_000 };
}

async function serves(): Promise<boolean> {
  return (await world.ask(OWNER, "GET", "/v1/compatibility").catch(() => null))?.status === 200;
}

async function back(ms: number): Promise<number> {
  const started = Date.now();
  await world.online(OWNER, ms);
  return (Date.now() - started) / 1_000;
}

let passed = false;
try {
  await waitForTurn(1);
  await world.start();
  await world.startHost();
  await world.startPage();
  await world.addPeer(OWNER);
  await world.online(OWNER);
  checks.add("a client connects to the host", await serves());

  const link = await killAndAwaitNext("team-webrtc");
  await sleep(3_000);
  const linkBack = await back(120_000);
  checks.add("the host connection page comes back and the client connects again", await serves(), {
    pageSeconds: link.seconds,
    clientSeconds: linkBack,
  });

  const paths: string[] = [];
  const waits: number[] = [];
  for (let attempt = 0; attempt < 4; attempt += 1) {
    const next = await killAndAwaitNext("main");
    paths.push(next.path);
    waits.push(Math.round(next.seconds));
    await sleep(1_000);
  }
  checks.add(
    "the main page loads again three times, each time later",
    paths.slice(0, 3).every((path) => path !== "/stopped.html") && (waits[2] ?? 0) >= 7,
    { paths, waits },
  );
  checks.add("after that the window shows the stop screen", paths[3] === "/stopped.html", paths);
  checks.add("the client stays served while the main page is stopped", await serves());

  const before = pages("main").length;
  await world.host
    .call(`async () => { setTimeout(() => document.getElementById("reload").click(), 100); return true; }`)
    .catch((error) => say(`click: ${String(error)}`));
  const reloaded = await until(
    "the Reload button loads the app",
    async () => pages("main")[before] ?? null,
    (entry) => entry !== null,
    30_000,
  ).catch(() => null);
  checks.add(
    "Reload on the stop screen loads the app",
    reloaded !== null && reloaded.path !== "/stopped.html",
    reloaded,
  );

  world.host.freeze(true);
  let droppedAfter = -1;
  try {
    const started = Date.now();
    while (Date.now() - started < 170_000) {
      await sleep(5_000);
      const state = (await world.states(OWNER)).at(-1) ?? "";
      if (!state.startsWith("online")) {
        droppedAfter = (Date.now() - started) / 1_000;
        break;
      }
    }
  } finally {
    world.host.freeze(false);
  }
  checks.add("a hung app closes the connection of the client", droppedAfter >= 0, { seconds: droppedAfter });
  await sleep(5_000);
  const after = await back(180_000);
  checks.add("after the hang the client connects again", await serves(), { seconds: after });
  checks.add("the page rule stops nothing on these pages", stoppedByPageRule().length === 0, stoppedByPageRule());
  passed = await checks.writeReport("page-recovery");
} catch (error) {
  say(`ERROR ${error instanceof Error ? (error.stack ?? error.message) : String(error)}`);
} finally {
  await world.stop();
}
say(`RESULT: ${passed ? "PASS" : "FAIL"}`);
process.exit(passed ? 0 : 1);

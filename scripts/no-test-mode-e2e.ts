// The program of a release has no test mode (`crates/os/src/test_mode.rs`). Another program can start the app with every
// variable, argument, link and file that it likes. This test does that with the ways of the tests, and looks for what
// they do: a script in the window, a report file, a trace of the calls, a port to the pages.
//
//   bun scripts/no-test-mode-e2e.ts <program>                a release: none of them works
//   bun scripts/no-test-mode-e2e.ts --test-build <program>   the opposite: shows that this test sees each way
//   bun scripts/no-test-mode-e2e.ts --refusal <program>      only that a release does not start in the test mode
//
// The app opens its real window with the keys of the computer, so this runs only on a test machine (GitHub Actions).
// `scripts/release/check-no-test-mode.sh` checks each release without a start.

import { spawn, spawnSync } from "node:child_process";
import { closeSync, existsSync, mkdirSync, openSync, readdirSync, readFileSync, writeFileSync } from "node:fs";
import { mkdtemp } from "node:fs/promises";
import { createServer } from "node:http";
import { connect } from "node:net";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { parseArgs } from "node:util";
import { makeFolders } from "../e2e/harness/environment";
import { freePort } from "../e2e/harness/ports";
import { Checks } from "./account-e2e-support";
import { endApp, say, screenPicture, sleep, systemEnvironment } from "./chat-e2e-support";

const { values, positionals } = parseArgs({
  options: { "test-build": { type: "boolean", default: false }, refusal: { type: "boolean", default: false } },
  allowPositionals: true,
});
const program = resolve(positionals[0] ?? "");
if (!positionals[0] || !existsSync(program)) throw new Error("Give the program.");
const testBuild = values["test-build"];
if (!values.refusal && !process.env.GITHUB_ACTIONS)
  throw new Error("This test opens the real app. It runs on GitHub only.");

const WATCH_MS = 45_000;
const checks = new Checks();
const runDir = await mkdtemp(join(process.env.CODEBOT_E2E_RUN_ROOT ?? tmpdir(), "no-test-mode-"));

async function place(name: string) {
  const folders = await makeFolders(join(runDir, name));
  const userData = join(folders.root, "user-data");
  const reports = join(folders.root, "reports");
  for (const folder of [userData, reports]) mkdirSync(folder, { recursive: true });
  return { folders, userData, reports };
}

async function refusal(): Promise<void> {
  const { folders, userData, reports } = await place("refusal");
  const answer = spawnSync(program, [], {
    cwd: folders.workspace,
    env: {
      ...systemEnvironment(folders),
      CODEBOT_USER_DATA: userData,
      CODEBOT_SHELL_TEST: "1",
      SPIKE_REPORT_DIR: reports,
    },
    timeout: 20_000,
    encoding: "utf8",
  });
  checks.add("a release that is asked for the test mode ends at once", answer.status === 2, {
    status: answer.status,
    signal: answer.signal,
  });
  if (process.platform !== "win32")
    checks.add("it tells why", answer.stderr.includes("it has no test mode"), answer.stderr.slice(0, 300));
  checks.add(
    "it writes nothing",
    readdirSync(userData).length + readdirSync(reports).length === 0,
    readdirSync(userData),
  );
}

const listens = (port: number) =>
  new Promise<boolean>((done) => {
    const socket = connect(port, "127.0.0.1");
    socket.once("connect", () => {
      socket.destroy();
      done(true);
    });
    socket.once("error", () => done(false));
  });

async function everyWay(): Promise<void> {
  const { folders, userData, reports } = await place("ways");
  const told = new Set<string>();
  const site = createServer((request, response) => {
    told.add(request.url ?? "");
    response.writeHead(204, { "Access-Control-Allow-Origin": "*" }).end();
  });
  await new Promise<void>((done) => site.listen(0, "127.0.0.1", done));
  const address = site.address();
  const origin = `http://127.0.0.1:${typeof address === "object" && address ? address.port : 0}`;
  const port = await freePort();
  const script = join(folders.root, "page.js");
  writeFileSync(
    script,
    `new Image().src = "${origin}/script"; fetch("${origin}/script", { mode: "no-cors" });
window.__TAURI__.core.invoke("spike_report", { kind: "from-the-script", data: "{}" });`,
  );
  const variables = {
    CODEBOT_SHELL_TEST_RENDER: "1",
    CODEBOT_SHELL_TEST_SHOW: "1",
    CODEBOT_SHELL_TEST_OPEN_PATHS: script,
    CODEBOT_SAFE_STORAGE_TEST_PASSWORD: "chosen-by-another-program",
    SPIKE_EVAL_FILE: script,
    SPIKE_REPORT_DIR: reports,
    SPIKE_TRACE: "1",
    WEBKIT_INSPECTOR_SERVER: `127.0.0.1:${port}`,
    WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS: `--remote-debugging-port=${port}`,
  };
  const lines = Object.entries({ CODEBOT_SHELL_TEST: "1", ...variables }).map(([name, value]) => `${name}=${value}\n`);
  for (const folder of [userData, folders.workspace, folders.home]) writeFileSync(join(folder, ".env"), lines.join(""));
  const words = ["--test-mode", "--shell-test=1", "--codebot-shell-test", `--spike-eval-file=${script}`];
  const log = join(folders.root, "shell.log");
  const output = openSync(log, "w");
  const child = spawn(program, [...words, `--remote-debugging-port=${port}`, `codebot://test-mode?script=${script}`], {
    cwd: folders.workspace,
    stdio: ["ignore", output, output],
    detached: true,
    env: {
      ...systemEnvironment(folders),
      ...variables,
      CODEBOT_USER_DATA: userData,
      SPIKE_MODE: testBuild ? "app" : "mock",
    },
  });
  closeSync(output);
  let open = false;
  const end = Date.now() + WATCH_MS;
  while (Date.now() < end && child.exitCode === null) {
    open ||= await listens(port);
    await sleep(500);
  }
  screenPicture(join(reports, "screen.png"));
  const text = readFileSync(log, "utf8");
  checks.add("the app runs", child.exitCode === null && text.length > 0, {
    exit: child.exitCode,
    log: text.slice(-500),
  });
  const wanted = testBuild ? "works" : "does not work";
  checks.add(`a script in the window ${wanted}`, told.has("/script") === testBuild, [...told]);
  const files = readdirSync(reports).filter((name) => name.endsWith(".json"));
  checks.add(`a report file ${wanted}`, testBuild ? files.includes("from-the-script.json") : files.length === 0, files);
  checks.add(`a trace of the calls ${wanted}`, text.includes("[ipc] ") === testBuild, text.split("\n").length);
  // WebView2 takes no variables in a program of an administrator, as on GitHub, so there the port says nothing.
  if (testBuild && process.platform === "win32") say(`a port to the pages: ${open}`);
  else if (process.platform !== "darwin") checks.add(`a port to the pages ${wanted}`, open === testBuild, open);
  endApp(child);
  await sleep(5_000);
  endApp(child, true);
  site.close();
}

if (!testBuild) await refusal();
if (!values.refusal) await everyWay();
say(`run folder ${runDir}`);
for (const entry of checks.list) if (!entry.passed) say(`FAILED ${entry.name}: ${JSON.stringify(entry.detail)}`);
const passed = await checks.writeReport(testBuild ? "no-test-mode-test-build" : "no-test-mode");
say(`RESULT: ${passed ? "PASS" : "FAIL"}`);
process.exit(passed ? 0 : 1);

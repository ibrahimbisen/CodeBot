import { chmodSync, existsSync, mkdirSync, readdirSync, readFileSync, writeFileSync } from "node:fs";
import { mkdtemp } from "node:fs/promises";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { Checks } from "./account-e2e-support";
import { endApp, SHELL, say, sleep, startOwner, until } from "./chat-e2e-support";
import { waitForTurn } from "./server-connection-e2e/world";

function appFolder(): string {
  if (SHELL.endsWith("/AppRun")) return dirname(SHELL);
  return SHELL.endsWith(".AppImage") ? join(tmpdir(), ".mount_") : "";
}

const APP_FOLDER = appFolder();
const OWN_VALUES = {
  LD_LIBRARY_PATH: "/opt/own/lib",
  PYTHONPATH: "/opt/own/python",
  XDG_DATA_DIRS: "/opt/own/share:/usr/share",
};
const NOT_FOR_ANY_PROGRAM = ["LD_LIBRARY_PATH", "PATH", "PERLLIB", "PYTHONHOME", "PYTHONPATH", "QT_PLUGIN_PATH"];
const OF_AN_APPIMAGE = ["APPDIR", "APPIMAGE", "ARGV0", "OWD"];
const PROBE = `#!/bin/bash
{
  echo "python=$(python3 -c 'print("works")' 2>&1 | tail -n 1)"
  echo "curl=$(curl -sS -o /dev/null -w '%{http_code}' https://github.com 2>&1 | tail -n 1)"
  echo "git=$(GIT_TERMINAL_PROMPT=0 git ls-remote https://github.com/ibrahimbisen/CodeBot.git HEAD 2>&1 | tail -n 1)"
  env
} > "$1.part"
mv "$1.part" "$1"
`;

const checks = new Checks();
const runDir = await mkdtemp(join(process.env.CODEBOT_E2E_RUN_ROOT ?? tmpdir(), "appimage-programs-"));
const root = join(runDir, "owner");
const launches = join(root, "launches");
const probe = join(root, "probe.sh");

const variables = (file: string): Map<string, string> =>
  new Map(
    readFileSync(file, "utf8")
      .split("\n")
      .filter((line) => /^\w+=/u.test(line))
      .map((line): [string, string] => [line.slice(0, line.indexOf("=")), line.slice(line.indexOf("=") + 1)]),
  );
const inAppImage = (value: string) =>
  APP_FOLDER !== "" && value.split(":").some((entry) => entry.startsWith(APP_FOLDER));

function checkProgram(name: string, file: string): void {
  const found = variables(file);
  checks.add(`${name}: python3 works`, found.get("python") === "works", found.get("python"));
  checks.add(`${name}: curl works`, found.get("curl") === "200", found.get("curl"));
  const git = found.get("git") ?? "";
  checks.add(`${name}: git over https works`, /^[0-9a-f]{40}\s+HEAD$/u.test(git), git);
  const left = [...found].filter(([key, value]) => OF_AN_APPIMAGE.includes(key) || inAppImage(value));
  checks.add(`${name}: no variable of the AppImage`, left.length === 0, left);
  for (const [key, value] of Object.entries(OWN_VALUES))
    checks.add(`${name}: ${key} has the value of the person`, found.get(key) === value, found.get(key));
}

await waitForTurn(1);
const app = await startOwner(root, "http://127.0.0.1:9", SHELL, OWN_VALUES);
mkdirSync(launches, { recursive: true });
writeFileSync(probe, PROBE);
chmodSync(probe, 0o755);
const launcher = join(root, "bin", "claude");
const agentFile = join(root, "agent.txt");
const watch = `env > "${launches}/$$.txt"
case " $* " in *" stream-json "*) [ -f "${agentFile}" ] || "${probe}" "${agentFile}" ;; esac
`;
writeFileSync(launcher, readFileSync(launcher, "utf8").replace("#!/bin/sh\n", `#!/bin/sh\n${watch}`));

let passed = false;
try {
  checks.add("the window of the app opens", (await app.steps.waitForHello(180_000)) !== null);
  const call = <R>(source: string, arg: unknown = null) => app.steps.run<R>(source, arg, 90_000);

  await checks.scenario("a terminal", async () => {
    const file = join(root, "terminal.txt");
    await call(
      `async (line) => {
        const { id } = await window.codebot.terminal.open({ cwd: null, cols: 100, rows: 30 });
        await window.codebot.terminal.write({ id, data: line });
        return true;
      }`,
      `"${probe}" "${file}"\n`,
    );
    await until("the terminal has run the programs", async () => existsSync(file), Boolean);
    checkProgram("a terminal", file);
  });

  await checks.scenario("an agent", async () => {
    await call(
      `async () => window.codebot.agent.createAgent({ name: "Programs", description: "E2E", avatarSeed: "e2e-programs", avatarHue: null, initialMessage: "first message", provider: "claude", model: "claude-haiku-5-5" })`,
    );
    await until("the agent has run the programs", async () => existsSync(agentFile), Boolean);
    checkProgram("an agent", agentFile);
  });

  const reached = readdirSync(launches).flatMap((name) =>
    [...variables(join(launches, name))].filter(
      ([key, value]) => NOT_FOR_ANY_PROGRAM.includes(key) && inAppImage(value),
    ),
  );
  checks.add("no started program gets the libraries and the Python of the AppImage", reached.length === 0, reached);
  passed = await checks.writeReport("appimage-programs");
} catch (error) {
  say(`ERROR ${error instanceof Error ? (error.stack ?? error.message) : String(error)}`);
} finally {
  await app.steps.stop().catch(() => undefined);
  const ended = new Promise((done) => app.child.once("exit", done));
  endApp(app.child);
  await Promise.race([ended, sleep(15_000)]);
  endApp(app.child, true);
}
for (const check of checks.list) if (!check.passed) say(`FAILED ${check.name}: ${JSON.stringify(check.detail)}`);
say(`RESULT: ${passed ? "PASS" : "FAIL"}`);
process.exit(passed ? 0 : 1);

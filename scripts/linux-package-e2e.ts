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

const MEDIA = [
  { name: "tone.mp3", kind: "audio", type: "audio/mpeg" },
  { name: "tone.ogg", kind: "audio", type: "audio/ogg" },
  { name: "silence.flac", kind: "audio", type: "audio/flac" },
  { name: "clip.webm", kind: "video", type: "video/webm" },
];
const PLAY = `async ({ kind, type, bytes }) => {
  const data = Uint8Array.from(atob(bytes), (sign) => sign.charCodeAt(0));
  const player = document.createElement(kind);
  let problem = "";
  player.onerror = () => { problem = player.error?.message || "error " + player.error?.code; };
  player.muted = true;
  player.src = URL.createObjectURL(new Blob([data], { type }));
  document.body.append(player);
  const start = performance.now();
  player.play().catch((error) => { problem ||= error.name; });
  while (!problem && !(player.currentTime > 0.2) && performance.now() - start < 20_000) await new Promise((done) => setTimeout(done, 20));
  const found = { problem, time: player.currentTime, length: player.duration, width: player.videoWidth ?? 0, ms: Math.round(performance.now() - start) };
  player.remove();
  return found;
}`;

const checks = new Checks();
const runDir = await mkdtemp(join(process.env.CODEBOT_E2E_RUN_ROOT ?? tmpdir(), "linux-package-"));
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
    checks.add(
      `${name}: ${key} starts with the value of the person`,
      found.get(key)?.startsWith(value) ?? false,
      found.get(key),
    );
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
  const opened = (await app.steps.waitForHello(180_000)) !== null;
  checks.add("the window of the app opens", opened);
  if (!opened) throw new Error(`No window. See ${app.log}.`);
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

  for (const { name, kind, type } of MEDIA) {
    const bytes = readFileSync(join(import.meta.dirname, "fixtures", "media", name)).toString("base64");
    const found = await call<{ time: number; length: number; width: number; ms: number }>(PLAY, { kind, type, bytes });
    say(`${name}: ${JSON.stringify(found)}`);
    const plays = found.time > 0.2 && found.length > 0.9 && (kind === "audio" || found.width === 32);
    checks.add(`the app plays ${name}`, plays, found);
  }

  const reached = readdirSync(launches).flatMap((name) =>
    [...variables(join(launches, name))].filter(
      ([key, value]) => NOT_FOR_ANY_PROGRAM.includes(key) && inAppImage(value),
    ),
  );
  checks.add("no started program gets the libraries and the Python of the AppImage", reached.length === 0, reached);
  passed = await checks.writeReport("linux-package");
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

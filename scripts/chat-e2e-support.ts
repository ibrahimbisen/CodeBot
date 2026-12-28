import { type ChildProcess, spawn, spawnSync } from "node:child_process";
import { mkdirSync, openSync, readFileSync, writeFileSync } from "node:fs";
import { basename, join } from "node:path";
import { makeFolders, type SessionFolders, writeCodexLauncher, writeProviderFakes } from "../e2e/harness/environment";
import { REPO } from "../e2e/harness/paths";
import { SHELL_BINARY } from "../e2e/harness/shell";
import { StepServer } from "../e2e/harness/step-server";

export const SHELL = process.env.CODEBOT_E2E_SHELL_BIN ?? SHELL_BINARY;
export const say = (text: string) => process.stdout.write(`${text}\n`);
export const sleep = (ms: number) => new Promise((resolve) => setTimeout(resolve, ms));

export async function until<T>(
  label: string,
  read: () => Promise<T>,
  ok: (value: T) => boolean,
  ms = 90_000,
): Promise<T> {
  const end = Date.now() + ms;
  let last = "";
  let shown = "";
  while (Date.now() < end) {
    try {
      const value = await read();
      if (ok(value)) return value;
      last = JSON.stringify(value).slice(0, 500);
    } catch (error) {
      last = error instanceof Error ? error.message : String(error);
    }
    if (last.replace(/"commandId":"[^"]*"/u, "") !== shown) say(`  ${label}: ${last.slice(0, 300)}`);
    shown = last.replace(/"commandId":"[^"]*"/u, "");
    await sleep(500);
  }
  throw new Error(`timeout: ${label}; last: ${last}`);
}

const logs = new Set<string>();

/**
 * The lines about the page rule (`crates/tauri-shell/src/page_rule.rs`) in the logs of the apps of this test. The pages
 * of the app need nothing that the rule stops, so a test that opens them ends without such a line.
 */
export const stoppedByPageRule = () =>
  [...logs]
    .flatMap((log) => readFileSync(log, "utf8").split("\n"))
    .filter((line) => line.includes("The page rule stopped"));

const WINDOWS = process.platform === "win32";
/** What a test app gets from the computer: names, the folder for temporary files, the screen and the system folders. */
const KEPT_VARIABLES = [
  ...["TMPDIR", "USER", "LOGNAME", "DISPLAY", "XAUTHORITY", "XDG_RUNTIME_DIR", "DBUS_SESSION_BUS_ADDRESS"],
  ...["SYSTEMROOT", "WINDIR", "COMSPEC", "PATHEXT", "TEMP", "TMP", "USERNAME", "PROGRAMDATA", "PROGRAMFILES"],
  ...["PROGRAMFILES(X86)", "CODEBOT_SHELL_TEST_SHOW"],
];

const SCREEN = `Add-Type -AssemblyName System.Drawing, System.Windows.Forms
$screen = [System.Windows.Forms.SystemInformation]::VirtualScreen
$picture = New-Object System.Drawing.Bitmap $screen.Width, $screen.Height
[System.Drawing.Graphics]::FromImage($picture).CopyFromScreen($screen.Location, [System.Drawing.Point]::Empty, $screen.Size)
$picture.Save($env:PICTURE)`;

/** A picture of the whole screen of a test machine, for the reader of the test. */
export function screenPicture(file: string): void {
  const taken = WINDOWS
    ? spawnSync("powershell", ["-NoProfile", "-Command", SCREEN], { env: { ...process.env, PICTURE: file } })
    : process.platform === "darwin"
      ? spawnSync("screencapture", ["-x", file])
      : spawnSync("import", ["-window", "root", file]);
  if (taken.status !== 0) say(`no picture ${basename(file)}: ${String(taken.error ?? taken.stderr).slice(0, 200)}`);
}

export function systemEnvironment(folders: SessionFolders): NodeJS.ProcessEnv {
  const kept = KEPT_VARIABLES.flatMap((name) => (process.env[name] === undefined ? [] : [[name, process.env[name]]]));
  const environment: NodeJS.ProcessEnv = { ...Object.fromEntries(kept), HOME: folders.home };
  if (!WINDOWS) return { ...environment, PATH: `${folders.bin}:/usr/bin:/bin:/usr/sbin:/sbin` };
  const data = join(folders.home, "AppData");
  for (const name of ["Roaming", "Local"]) mkdirSync(join(data, name), { recursive: true });
  return {
    ...environment,
    PATH: `${folders.bin};${process.env.PATH ?? ""}`,
    USERPROFILE: folders.home,
    APPDATA: join(data, "Roaming"),
    LOCALAPPDATA: join(data, "Local"),
  };
}

/** Ends an app of {@link startOwner} and the processes that it started. */
export function endApp(child: ChildProcess, force = false): void {
  if (!child.pid || child.exitCode !== null || child.signalCode !== null) return;
  if (WINDOWS) spawnSync("taskkill", ["/PID", String(child.pid), "/T", "/F"], { stdio: "ignore" });
  else process.kill(-child.pid, force ? "SIGKILL" : "SIGTERM");
}

/** `firstStart`: the app starts as after its installation, so its window asks for an account and an AI provider. */
export async function startOwner(
  root: string,
  account: string,
  shell = SHELL,
  environment: Record<string, string> = {},
  firstStart = false,
) {
  const folders = await makeFolders(root);
  const userData = join(root, "user-data");
  mkdirSync(join(userData, "provider-runtimes"), { recursive: true });
  mkdirSync(join(root, "reports"), { recursive: true });
  writeFileSync(join(userData, "provider-runtimes", ".downloads"), "e2e: no runtime downloads\n");
  const setup = { version: 2, preferredProvider: "claude", completedAt: new Date().toISOString() };
  if (!firstStart) writeFileSync(join(userData, "codebot-setup-v2.json"), `${JSON.stringify(setup)}\n`);
  const steps = await StepServer.start();
  const script = join(root, "page.js");
  writeFileSync(
    script,
    readFileSync(join(REPO, "e2e", "fixtures", "shell-steps.js"), "utf8")
      .replace("__E2E_STEP_ORIGIN__", steps.origin)
      .replace("__E2E_STEP_TOKEN__", steps.token),
  );
  const codex = await writeCodexLauncher(folders);
  const providers = await writeProviderFakes(folders, {
    claude: join(root, "claude.jsonl"),
    acp: join(root, "acp.jsonl"),
  });
  const log = join(root, "shell.log");
  const fd = openSync(log, "w");
  logs.add(log);
  const options = {
    cwd: folders.workspace,
    detached: true,
    env: {
      ...systemEnvironment(folders),
      LANG: "en_US.UTF-8",
      CODEBOT_SHELL_TEST: "1",
      CODEBOT_RUST_TEAM_WEBRTC: "1",
      CODEBOT_TAURI_PROTOCOLS: "1",
      CODEBOT_TAURI_LIVE_PAGES: "1",
      CODEBOT_SHELL_TEST_DROP_WEB_DATA: "1",
      CODEBOT_SHELL_TEST_RENDER: "1",
      CODEBOT_SHELL_LOG: "info",
      CODEBOT_SAFE_STORAGE_TEST_PASSWORD: "e2e-owner-store",
      CODEBOT_AUTH_API_URL: account,
      ...environment,
      SPIKE_MODE: "app",
      SPIKE_EVAL_FILE: script,
      SPIKE_REPORT_DIR: join(root, "reports"),
      CODEBOT_TAURI_FOLDERS: folders.workspace,
      CODEBOT_USER_DATA: userData,
      CODEBOT_CODEX_PATH: codex,
      CODEX_HOME: folders.codexHome,
      CODEBOT_CLAUDE_PATH: providers.claude,
      CLAUDE_SECURESTORAGE_CONFIG_DIR: join(folders.home, ".claude"),
      CODEBOT_KIMI_PATH: providers.kimi,
      CODEBOT_CHROME_DOWNLOAD: "0",
      CODEBOT_BROWSER_SYSTEM: "0",
      RUST_BACKTRACE: "1",
    },
  };
  const again = (args: string[] = [], argv0?: string) =>
    spawn(shell, args, { ...options, argv0, stdio: ["ignore", fd, fd] });
  const child = again();
  say(`${basename(root)} app: pid ${child.pid}, log ${log}`);
  return { child, steps, log, again };
}

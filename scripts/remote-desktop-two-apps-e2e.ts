import type { ChildProcess } from "node:child_process";
import { randomBytes } from "node:crypto";
import { existsSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { mkdtemp } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { type Browser, type Page, webkit } from "playwright-core";
import { generateAccountKeys } from "../apps/auth-api/src/bun/keys";
import { api, Checks, freePort, startAccountService, textField } from "./account-e2e-support";
import { SHELL, say, sleep, startOwner, until } from "./chat-e2e-support";
import { waitForTurn } from "./server-connection-e2e/world";
import { type SignalProcess, startSignal, stopSignal } from "./signal-e2e-support";

const PASSWORD = "remote-desktop-password-1";
const ADA = "ada@example.com";
const ANN = "ann@example.com";
const GUEST_SHELL = process.env.CODEBOT_E2E_GUEST_SHELL_BIN || SHELL;
const trackExpected = process.env.CODEBOT_E2E_GUEST_SHELL_BIN === undefined;
const screen = process.env.CODEBOT_E2E_SCREEN === "real" ? "real" : "picture";
const TRACK_START_KBPS = 16_150;
const WATCH_MS = 20_000;

const checks = new Checks();
const secret = () => randomBytes(48).toString("hex");
const runDir = await mkdtemp(join(process.env.CODEBOT_E2E_RUN_ROOT ?? tmpdir(), "remote-two-apps-"));
const screenDir = join(runDir, "screen");
mkdirSync(screenDir, { recursive: true });
const closers: Array<() => Promise<unknown> | unknown> = [];
const running: { apps: ChildProcess[]; signal?: SignalProcess; browser?: Browser } = { apps: [] };
interface Watched {
  fps: number;
  longestGapMs: number;
  over100: number;
}

declare global {
  interface Window {
    paints?: number[];
  }
}

const numbers: { screen: string; guest: string; views: Record<string, Watched>; staleAfterStop?: number } = {
  screen,
  guest: trackExpected ? "new" : "older",
  views: {},
};

interface Session {
  id: string;
  viewerUrl: string;
  viewerGrant: string;
}

interface Connected {
  status: "connected" | "refused";
  session?: Session;
  errorCode?: string;
}

interface Noted {
  kind: string;
  value: { type?: string; action?: string; key?: string; real?: boolean } | number | string | null;
}

async function startApp(name: string, account: string, shell: string, environment: Record<string, string>) {
  await waitForTurn(1);
  const app = await startOwner(join(runDir, name), account, shell, environment);
  running.apps.push(app.child);
  closers.push(() => app.steps.stop());
  if (!(await app.steps.waitForHello(120_000))) throw new Error(`The page of ${name} did not start. See ${app.log}.`);
  const call = <R>(source: string, arg?: unknown) => app.steps.run<R>(source, arg ?? null, 90_000);
  const signIn = async (email: string) => {
    await call(
      `async ({ email, password }) => window.codebot.auth.passwordSignIn({ email, password, name: "", createAccount: false })`,
      { email, password: PASSWORD },
    );
    await until(
      `${name} is signed in`,
      () => call<{ status: string }>(`async () => window.codebot.auth.getState()`),
      (state) => state.status === "signed_in",
    );
  };
  const quit = async () => {
    const gone = new Promise((done) => app.child.once("exit", done));
    if (app.child.pid) process.kill(-app.child.pid, "SIGTERM");
    await Promise.race([gone, sleep(15_000)]);
    running.apps = running.apps.filter((child) => child !== app.child);
  };
  return { call, signIn, quit, log: app.log };
}

type App = Awaited<ReturnType<typeof startApp>>;

const noted = (): Noted[] =>
  existsSync(join(screenDir, "screen.jsonl"))
    ? readFileSync(join(screenDir, "screen.jsonl"), "utf8")
        .split("\n")
        .filter(Boolean)
        .map((line) => JSON.parse(line))
    : [];
const count = (kind: string) => noted().filter((entry) => entry.kind === kind).length;
const answer = (value: "allow" | "deny") => writeFileSync(join(screenDir, "confirm-answer"), value);
const connect = (guest: App, serverId: string) =>
  guest.call<Connected>(
    `async (serverId) => window.codebot.remoteDesktop.connect({ serverId }).catch((error) => ({ status: "refused", errorCode: String(error?.message ?? error) }))`,
    serverId,
  );
const active = async (host: App) =>
  (await host.call<{ remoteDesktopActiveSessions: number }>(`async () => window.codebot.host.getStatus()`))
    .remoteDesktopActiveSessions;
const policy = (host: App, access: string, askOnHost: boolean) =>
  host.call(`async (policy) => window.codebot.host.setRemoteControlPolicy(policy)`, { access, askOnHost });

async function openViewer(session: Session) {
  if (!running.browser) running.browser = await webkit.launch({ headless: true });
  const page = await running.browser.newPage({ viewport: { width: 1280, height: 760 } });
  const closed: string[] = [];
  page.on("websocket", (socket) => socket.on("close", () => closed.push("closed")));
  await page.addInitScript(`(() => {
    const paints = [];
    window.paints = paints;
    const draw = CanvasRenderingContext2D.prototype.drawImage;
    CanvasRenderingContext2D.prototype.drawImage = function (...rest) {
      paints.push(performance.now());
      return draw.apply(this, rest);
    };
  })();`);
  await page.goto(`${session.viewerUrl}#${session.viewerGrant}`);
  return { page, closed };
}

const painted = (page: Page) => page.evaluate(() => window.paints ?? []);

async function watch(label: string, page: Page): Promise<void> {
  await until(
    `${label}: the first pictures`,
    () => painted(page),
    (paints) => paints.length > 10,
    30_000,
  );
  await sleep(2_000);
  const from = (await painted(page)).length;
  await sleep(WATCH_MS);
  const paints = (await painted(page)).slice(from);
  const gaps = paints.slice(1).map((at, index) => at - (paints[index] ?? at));
  const longest = Math.round(Math.max(0, ...gaps));
  const watched = {
    fps: Math.round((paints.length / WATCH_MS) * 10_000) / 10,
    longestGapMs: longest,
    over100: gaps.filter((gap) => gap > 100).length,
  };
  numbers.views[label] = watched;
  say(`  ${label}: ${JSON.stringify(watched)}`);
  const enough = screen === "real" ? paints.length > 5 : paints.length > 800 && longest < 300;
  checks.add(`${label}: the picture runs`, enough, watched);
}

async function input(page: Page): Promise<void> {
  const before = noted().length;
  await page.mouse.move(400, 300);
  await page.mouse.down();
  await page.mouse.up();
  await page.mouse.wheel(0, 120);
  await page.keyboard.press("a");
  const got = await until(
    "the input at the host",
    async () =>
      noted()
        .slice(before)
        .filter((entry) => entry.kind === "input"),
    (list) => list.some((entry) => JSON.stringify(entry).includes('"key"')),
    15_000,
  );
  const text = JSON.stringify(got);
  checks.add("input: pointer, press, wheel and key reach the host", /"down"/u.test(text) && /wheel/u.test(text), text);
}

async function main(): Promise<void> {
  for (const shell of [SHELL, GUEST_SHELL]) if (!existsSync(shell)) throw new Error(`No shell at ${shell}.`);
  const [accountPort, signalPort, healthPort, turnPort] = await Promise.all([
    freePort(),
    freePort(),
    freePort(),
    freePort(),
  ]);
  const webhookSecret = secret();
  const keys = await generateAccountKeys();
  const start = (environment: Record<string, string>) =>
    startAccountService({
      port: accountPort,
      provider: null,
      clientId: "",
      clientSecret: "",
      dataDir: join(runDir, "account"),
      keys,
      environment: {
        ACCOUNT_SIGN_UP: "true",
        REMOTE_SIGNAL_URL: `ws://127.0.0.1:${signalPort}/v1/signal`,
        REMOTE_AUTH_WEBHOOK_URL: `http://127.0.0.1:${signalPort}/internal/auth-events`,
        REMOTE_AUTH_WEBHOOK_SECRET: webhookSecret,
        ...environment,
      },
    });
  const signUps = await start({});
  const ids: string[] = [];
  const tokens: string[] = [];
  for (const [email, name] of [
    [ADA, "Ada Owner"],
    [ANN, "Ann Guest"],
  ]) {
    const made = await api(signUps.origin, "/v1/auth/password/sign-up", { body: { email, password: PASSWORD, name } });
    tokens.push(textField(made.body, "sessionToken"));
    ids.push(/"user":\{[^}]*"id":"([^"]+)"/u.exec(JSON.stringify(made.body))?.[1] ?? "");
  }
  await signUps.stop();
  const service = await start({ ACCOUNT_DIRECTORY_OWNER_ID: ids[0] ?? "" });
  closers.push(() => service.stop());
  running.signal = await startSignal({
    port: signalPort,
    healthPort,
    jwksUrl: `${service.origin}/.well-known/jwks.json`,
    controlPlaneUrl: service.origin,
    sessionSecret: secret(),
    webhookSecret,
    turnSecret: secret(),
    turnHost: "127.0.0.1",
    turnPort,
  });
  const origin = service.origin.replace("127.0.0.1", "localhost");
  const hostScreen = {
    CODEBOT_DEV_REMOTE_ROLE: "client",
    CODEBOT_SHELL_TEST_SCREEN: screen,
    CODEBOT_SHELL_TEST_SCREEN_DIR: screenDir,
  };
  let host = await startApp("ada", origin, SHELL, hostScreen);
  await host.signIn(ADA);
  const guest = await startApp("ann", origin, GUEST_SHELL, { CODEBOT_DEV_REMOTE_ROLE: "client" });
  await guest.signIn(ANN);
  const invite = await until(
    "an invitation",
    () => host.call<{ inviteUrl: string }>(`async () => window.codebot.host.createInvite({ role: "member" })`),
    (value) => Boolean(value.inviteUrl),
    60_000,
  );
  const token = new URLSearchParams(new URL(invite.inviteUrl).search).get("invite");
  const accepted = await api(service.origin, "/v2/remote/invites/accept", { token: tokens[1] ?? "", body: { token } });
  checks.add("the guest accepts the invitation", accepted.status === 200, accepted.status);
  const serverIs = (state: "online" | "away") =>
    until(
      `the other computer is ${state}`,
      () =>
        guest.call<{ id: string; kind: string; state: string; remoteDesktopAvailable: boolean }[]>(
          `async () => (await window.codebot.servers.list()).filter((server) => server.kind !== "local")`,
        ),
      ([server]) => (server?.state === "online") === (state === "online"),
      120_000,
    );
  const serverId = (await serverIs("online"))[0]?.id ?? "";

  const refused = await connect(guest, serverId);
  checks.add("permission: a member is refused while only the owner may control", refused.status === "refused", refused);
  checks.add("permission: no picture was taken for the refused member", count("video") === 0);
  await policy(host, "members", true);
  answer("deny");
  const declined = await connect(guest, serverId);
  checks.add("permission: the person at the host says no", declined.status === "refused", declined);
  checks.add("permission: the host asked once and took no picture", count("confirm") === 1 && count("video") === 0);
  answer("allow");
  const first = await connect(guest, serverId);
  checks.add(
    "permission: the person at the host says yes",
    first.status === "connected" && count("confirm") === 2,
    first.status,
  );
  if (!first.session) throw new Error("No session.");

  const viewer = await openViewer(first.session);
  await watch("direct viewer", viewer.page);
  const real = noted().some((entry) => entry.kind === "video" && JSON.stringify(entry.value).includes('"real":true'));
  checks.add(
    `the picture comes from ${screen === "real" ? "the real screen" : "the test picture"}`,
    real === (screen === "real"),
  );
  const onTrack = noted().some((entry) => entry.kind === "bitrate" && entry.value === TRACK_START_KBPS);
  checks.add(
    trackExpected ? "the video uses the media track" : "the video uses the data channel",
    onTrack === trackExpected,
    noted().filter((entry) => entry.kind === "bitrate"),
  );
  await input(viewer.page);
  checks.add("sign: the host counts one viewer", (await active(host)) === 1);

  const videos = count("video");
  await host.call(`async () => window.codebot.host.stopRemoteControl()`);
  await until(
    "the viewer is closed",
    async () => viewer.closed.length,
    (closed) => closed > 0,
    15_000,
  );
  const last = (await painted(viewer.page)).length;
  await sleep(3_000);
  checks.add(
    "stop: the host ends the picture at once and shows no viewer",
    (await painted(viewer.page)).length === last && (await active(host)) === 0 && count("video") === videos,
  );
  await viewer.page.close();

  const press = (label: string) =>
    until(
      `press ${label}`,
      () =>
        guest.call<boolean>(
          `async (label) => { const found = [...document.querySelectorAll("button, [role=button]")].find((e) => !e.disabled && (e.getAttribute("aria-label") === label || e.innerText.trim() === label)); found?.click(); return Boolean(found); }`,
          label,
        ),
      Boolean,
      30_000,
    );
  const openPanel = async () => {
    await press("My computers");
    await press("Remote desktop");
  };
  const panel = () =>
    guest.call<{ frame: boolean; text: string }>(
      `async () => ({ frame: document.querySelector("iframe.remote-desktop-viewer") !== null, text: [...document.querySelectorAll(".remote-desktop-overlay")].map((e) => e.innerText).join(" | ") })`,
    );
  const shown = async (label: string, more: number, ms: number) => {
    const state = await until(
      label,
      async () => ({ ...(await panel()), videos: count("video"), active: await active(host).catch(() => 0) }),
      (value) => value.frame && value.text === "" && value.active === 1 && value.videos > more,
      ms,
    );
    checks.add(label, true, state);
  };
  const stale = await guest.call<Session[]>(`async () => window.codebot.remoteDesktop.list()`);
  numbers.staleAfterStop = stale.length;
  for (const session of stale)
    await guest.call(`async (id) => window.codebot.remoteDesktop.disconnect(id)`, session.id);
  await sleep(30_000);
  const before = count("video");
  await openPanel();
  await shown("app window: the panel shows the other screen", before, 60_000);
  await host.call(`async () => window.codebot.host.stopRemoteControl()`);
  const stoppedPanel = await until(
    "the panel says that the control was stopped",
    panel,
    ({ text }) => text.includes("declined"),
    30_000,
  );
  await sleep(5_000);
  checks.add("stop: the viewer of the app does not connect again by itself", (await active(host)) === 0, stoppedPanel);
  await sleep(30_000);
  const beforeRetry = count("video");
  await press("Try again");
  await shown("app window: a new try later shows the other screen", beforeRetry, 60_000);
  const beforeRestart = count("video");
  await host.quit();
  await serverIs("away");
  host = await startApp("ada", origin, SHELL, hostScreen);
  await shown("reconnect: the panel comes back by itself after the host restarts", beforeRestart, 180_000);
}

let code = 1;
try {
  await main();
  checks.add("numbers", true, numbers);
  code = (await checks.writeReport(`remote-desktop-two-apps-${screen}-${trackExpected ? "new" : "older"}`)) ? 0 : 1;
} catch (error) {
  say(`ERROR ${error instanceof Error ? (error.stack ?? error.message) : String(error)}`);
} finally {
  for (const check of checks.list.filter((entry) => !entry.passed))
    say(`  ${check.name}: ${JSON.stringify(check.detail)}`);
  await running.browser?.close();
  for (const child of running.apps) {
    try {
      if (child.pid) process.kill(-child.pid, "SIGTERM");
    } catch {}
  }
  if (running.signal) await stopSignal(running.signal);
  for (const close of closers.reverse()) await Promise.resolve(close()).catch(() => undefined);
}
say(`RESULT: ${code === 0 ? "PASS" : "FAIL"} (${runDir})`);
process.exit(code);

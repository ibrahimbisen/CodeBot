import { createHash, generateKeyPairSync, randomBytes, randomUUID, sign } from "node:crypto";
import { existsSync, readFileSync } from "node:fs";
import { mkdtemp } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { generateAccountKeys } from "../apps/auth-api/src/bun/keys";
import { REPO } from "../e2e/harness/paths";
import { StepServer } from "../e2e/harness/step-server";
import { api, Checks, freePort, startAccountService } from "./account-e2e-support";
import { SHELL, say, sleep, startOwner, stoppedByPageRule, until } from "./chat-e2e-support";

const PASSWORD = "remote-window-password-1";
const EMAIL = "ada@example.com";
const checks = new Checks();

interface Session {
  id: string;
  grant: string;
  used: boolean;
  connectedAt?: number;
}

interface HostLog {
  at: number;
  kind: "create" | "delete" | "replaced" | "connected" | "reused" | "input";
  session: string;
  detail?: string;
}

const viewerPage = (id: string, name: string) => `<!doctype html><meta charset="utf-8">
<style>html,body{margin:0;height:100%;background:#123}canvas{width:100%;height:100%;object-fit:contain;outline:none}</style>
<canvas width="1280" height="800" tabindex="0"></canvas>
<div style="height:600px;width:4000px"></div>
<script>
const canvas = document.querySelector("canvas");
const paint = canvas.getContext("2d");
const post = (path, body) => fetch("/v1/remote-screen/sessions/${id}/" + path, { method: "POST", body: JSON.stringify(body) });
const tell = (state, message) => parent.postMessage({ source: "codebot-moonlight", type: "viewer-state", sessionId: "${id}", state, message }, "*");
let frame = 0;
function draw() {
  frame += 1;
  ["#e5484d", "#f5d90a", "#30a46c", "#0090ff", "#8e4ec6"].forEach((color, index) => {
    paint.fillStyle = color;
    paint.fillRect(index * 256, 0, 256, 800);
  });
  paint.fillStyle = "#fff";
  paint.fillRect(240, 300, 800, 200);
  paint.fillStyle = "#111";
  paint.font = "bold 64px sans-serif";
  paint.textAlign = "center";
  paint.fillText("Test picture: ${name}", 640, 390);
  paint.fillText(String(frame), 640, 470);
}
draw();
setInterval(draw, 200);
const measure = () =>
  post("input", { bar: innerWidth - document.documentElement.clientWidth + innerHeight - document.documentElement.clientHeight });
addEventListener("keydown", (event) => {
  event.preventDefault();
  post("input", { key: event.key, meta: event.metaKey, shift: event.shiftKey });
});
(async () => {
  const answer = await post("authorize", { grant: location.hash.slice(1) });
  if (!answer.ok) return tell("error", "The grant was used before.");
  tell("connected");
  setTimeout(measure, 300);
  canvas.focus();
  const end = setInterval(async () => {
    const live = await fetch("/v1/remote-screen/sessions/${id}/live");
    if (live.ok) return;
    clearInterval(end);
    tell("error", "The other computer ended the session.");
  }, 500);
})();
</script>`;

function startHost(name: string) {
  const serverId = randomUUID();
  const keys = generateKeyPairSync("ed25519");
  const publicKey = keys.publicKey.export({ type: "spki", format: "pem" }).toString();
  const fingerprint = createHash("sha256").update(publicKey).digest("base64url");
  const sessions = new Map<string, Session>();
  const log: HostLog[] = [];
  const unknown = new Set<string>();
  let made = 0;
  const note = (kind: HostLog["kind"], session: string, detail?: string) =>
    log.push({ at: Date.now(), kind, session, ...(detail === undefined ? {} : { detail }) });
  const displays = [{ id: "d1", label: "Main", width: 1280, height: 800, primary: true }];
  const server: ReturnType<typeof Bun.serve> = Bun.serve({
    port: 0,
    hostname: "localhost",
    fetch: async (request: Request, bun: ReturnType<typeof Bun.serve>): Promise<Response | undefined> => {
      const url = new URL(request.url);
      const path = url.pathname;
      const origin = new URL(request.url).origin;
      if (path === "/v1/events") {
        const upgraded = bun.upgrade(request, { headers: { "Sec-WebSocket-Protocol": "codebot-team-v1" }, data: null });
        return upgraded ? undefined : new Response("", { status: 404 });
      }
      if (path === "/v1/agents") return Response.json([]);
      if (path === "/v1/compatibility") {
        return Response.json({
          appVersion: "1.0.0",
          protocol: { minimum: 1, maximum: 7 },
          capabilities: ["remote-desktop", "agent-runtime-snapshots"],
        });
      }
      if (path === "/v1/identity") {
        const challenge = url.searchParams.get("challenge") ?? "";
        return Response.json({
          serverId,
          publicKey,
          serverName: name,
          fingerprint,
          enabledOnLaunch: true,
          challenge,
          signature: sign(null, Buffer.from(challenge), keys.privateKey).toString("base64url"),
          logoVersion: null,
        });
      }
      if (path === "/v1/join/account") {
        return Response.json({
          member: {
            id: "m-1",
            username: EMAIL,
            email: EMAIL,
            name: "Ada Owner",
            avatarUrl: null,
            role: "owner",
            createdAt: new Date().toISOString(),
            disabled: false,
          },
          sessionToken: randomBytes(32).toString("base64url"),
          sessionExpiresAt: new Date(Date.now() + 3_600_000).toISOString(),
        });
      }
      if (path === "/v1/remote-screen/capabilities") {
        return Response.json({
          ready: true,
          platform: "darwin",
          unattended: true,
          runtime: "sunshine-moonlight",
          protocolVersion: 2,
          displays,
          selectedDisplayId: "d1",
          activeSessions: sessions.size,
          maxSessions: 4,
        });
      }
      if (path === "/v1/remote-screen/sessions" && request.method === "POST") {
        for (const old of sessions.keys()) note("replaced", old);
        sessions.clear();
        made += 1;
        const session = { id: `${name}-${made}`, grant: randomBytes(24).toString("base64url"), used: false };
        sessions.set(session.id, session);
        note("create", session.id);
        return Response.json({
          id: session.id,
          serverId,
          viewerUrl: `${origin}/viewer/${session.id}`,
          viewerGrant: session.grant,
          displays,
          selectedDisplayId: "d1",
          phase: "connecting",
          transport: "unknown",
          errorCode: null,
          message: null,
          createdAt: new Date().toISOString(),
          grantExpiresAt: new Date(Date.now() + 60_000).toISOString(),
        });
      }
      const viewer = /^\/viewer\/([^/]+)$/u.exec(path)?.[1];
      if (viewer)
        return new Response(viewerPage(viewer, name), { headers: { "content-type": "text/html; charset=utf-8" } });
      const [, id, action] = /^\/v1\/remote-screen\/sessions\/([^/]+)(?:\/(\w+))?$/u.exec(path) ?? [];
      if (id) {
        const session = sessions.get(id);
        if (request.method === "DELETE") {
          if (session) note("delete", id);
          sessions.delete(id);
          return new Response(null, { status: 204 });
        }
        if (!session) return new Response("", { status: 404 });
        if (action === "authorize") {
          if (session.used) {
            note("reused", id);
            return new Response("", { status: 401 });
          }
          session.used = true;
          session.connectedAt = Date.now();
          note("connected", id);
          return Response.json({});
        }
        if (action === "input") note("input", id, await request.text());
        return Response.json({});
      }
      unknown.add(`${request.method} ${path}`);
      return Response.json({ error: "Not found." }, { status: 404 });
    },
    websocket: { message: () => undefined },
  });
  const apiUrl = `http://localhost:${server.port}/`;
  const invite = new URL("https://codebot.example/join");
  invite.searchParams.set("api", apiUrl);
  invite.searchParams.set("server", serverId);
  invite.searchParams.set("fingerprint", fingerprint);
  invite.searchParams.set("invite", randomBytes(32).toString("base64url"));
  return {
    name,
    serverId,
    inviteUrl: invite.toString(),
    log,
    unknown,
    live: () => [...sessions.keys()],
    end: () => sessions.clear(),
    keys: () => log.filter((entry) => entry.kind === "input").map((entry) => entry.detail ?? ""),
    stop: () => server.stop(true),
  };
}

type Host = ReturnType<typeof startHost>;
type Page = <R>(source: string, arg?: unknown) => Promise<R>;

const pressIn = (page: Page, label: string, near?: { name: string; other: string }) =>
  until(
    `press ${label}${near ? ` of ${near.name}` : ""}`,
    () =>
      page<boolean>(
        `async ({ label, near }) => {
          const all = [...document.querySelectorAll("button, [role=button], [role=menuitem]")];
          const found = all.find((element) => {
            if (element.disabled) return false;
            if (element.getAttribute("aria-label") !== label && element.innerText.trim() !== label) return false;
            if (!near) return true;
            for (let box = element.parentElement; box; box = box.parentElement) {
              const text = box.innerText;
              if (text.includes(near.other)) return false;
              if (text.includes(near.name)) return true;
            }
            return false;
          });
          found?.click();
          return Boolean(found);
        }`,
        { label, near: near ?? null },
      ),
    Boolean,
    30_000,
  );

const panel = (page: Page) =>
  page<{ frame: boolean; notice: string; title: string }>(
    `async () => ({
      frame: document.querySelector("iframe.remote-desktop-viewer") !== null,
      notice: [...document.querySelectorAll(".remote-desktop-overlay")].map((element) => element.innerText).join(" | "),
      title: document.title,
    })`,
  );

const focusViewer = (page: Page) =>
  page(`async () => { document.querySelector("iframe.remote-desktop-viewer")?.focus(); return true; }`);

const overflow = (page: Page) =>
  page<number>(
    `async () => {
      const root = document.documentElement;
      window.scrollTo(100, 100);
      return Math.max(root.scrollWidth - root.clientWidth, root.scrollHeight - root.clientHeight, window.scrollX, window.scrollY);
    }`,
  );

const keySource = `async (event) => window.__TAURI__.core.invoke("shell_test_input", { events: [event] })`;
const key = (page: Page, chars: string, code: number, modifiers: string[] = []) =>
  page(keySource, { kind: "key", chars, code, modifiers, queued: modifiers.length > 0 });

const quitFrom = (page: Page) => key(page, "q", 12, ["meta"]);

async function main(): Promise<void> {
  if (!existsSync(SHELL)) throw new Error(`No shell at ${SHELL}.`);
  const runDir = await mkdtemp(join(tmpdir(), "remote-window-"));
  const studio = startHost("Studio");
  const office = startHost("Office");
  closers.push(studio.stop, office.stop);
  const service = await startAccountService({
    port: await freePort(),
    provider: null,
    clientId: "",
    clientSecret: "",
    dataDir: join(runDir, "account"),
    keys: await generateAccountKeys(),
    environment: { ACCOUNT_SIGN_UP: "true" },
  });
  closers.push(() => service.stop());
  await api(service.origin, "/v1/auth/password/sign-up", {
    body: { email: EMAIL, password: PASSWORD, name: "Ada Owner" },
  });
  const app = await startOwner(join(runDir, "app"), service.origin.replace("127.0.0.1", "localhost"), SHELL, {
    CODEBOT_DEV_REMOTE_ROLE: "client",
  });
  closers.push(() => app.steps.stop());
  running.child = app.child;
  if (!(await app.steps.waitForHello(120_000))) throw new Error(`The page did not start. See ${app.log}.`);
  const main: Page = (source, arg) => app.steps.run(source, arg ?? null, 90_000);
  await main(
    `async ({ email, password }) => window.codebot.auth.passwordSignIn({ email, password, name: "", createAccount: false })`,
    { email: EMAIL, password: PASSWORD },
  );
  await until(
    "signed in",
    () => main<{ status: string }>(`async () => window.codebot.auth.getState()`),
    (state) => state.status === "signed_in",
  );
  for (const host of [studio, office]) {
    await main(`async (inviteUrl) => window.codebot.servers.join({ inviteUrl })`, host.inviteUrl);
  }
  const local = await main<string>(
    `async () => (await window.codebot.servers.list()).find((server) => server.kind === "local").id`,
  );
  await main(`async (serverId) => window.codebot.servers.select(serverId)`, local);

  const remoteWindow = async (computer: Host): Promise<Page> => {
    const clean = computer.serverId.replace(/[^A-Za-z0-9-]/gu, "_");
    const label = await until(
      `the window of ${computer.name}`,
      async () =>
        [
          ...readFileSync(app.log, "utf8")
            .replaceAll(String.fromCharCode(27), "")
            .matchAll(/label(?:\[\d+m)*=(?:\[\d+m)*(remote-window-[\w-]+)/gu),
        ]
          .map((match) => match[1] ?? "")
          .filter((found) => found.includes(clean))
          .at(-1) ?? "",
      Boolean,
      30_000,
    );
    const steps = await StepServer.start();
    closers.push(() => steps.stop());
    const script = readFileSync(join(REPO, "e2e", "fixtures", "shell-steps.js"), "utf8")
      .replace("__E2E_STEP_ORIGIN__", steps.origin)
      .replace("__E2E_STEP_TOKEN__", steps.token);
    await sleep(500);
    await main(
      `async ({ label, script }) => window.__TAURI__.core.invoke("ipc_invoke", { channel: "shell:overlays-test-eval", args: [{ label, script }] })`,
      { label, script },
    );
    if (!(await steps.waitForHello(30_000))) throw new Error(`The window ${label} did not answer.`);
    return (source, arg) => steps.run(source, arg ?? null, 30_000);
  };
  const shown = (label: string, page: Page, computer: Host) =>
    until(
      label,
      async () => ({ ...(await panel(page)), live: computer.live() }),
      (value) => value.frame && value.notice === "" && value.live.length === 1,
      60_000,
    );
  const gone = (label: string, computer: Host) =>
    until(
      label,
      async () => ({ live: computer.live() }),
      (value) => value.live.length === 0,
      20_000,
    );
  const creates = (computer: Host) => computer.log.filter((entry) => entry.kind === "create").length;
  const pair = (name: string) => ({ name, other: name === "Studio" ? "Office" : "Studio" });

  await pressIn(main, "My computers");
  if ((await main<boolean>(`async () => document.body.innerText.includes("Turn on")`)) === true) {
    await pressIn(main, "Turn on");
  }
  await pressIn(main, "Remote desktop", pair("Studio"));
  await shown("main window: the picture of the first computer", main, studio);
  checks.add("no scroll: the page of the main window does not scroll", (await overflow(main)) === 0);
  await sleep(1_000);

  const before = studio.log.length;
  const asked = Date.now();
  await pressIn(main, "Open in new window");
  await until(
    "the new window shows a picture",
    async () => studio.log.slice(before).filter((entry) => entry.kind === "connected").length,
    (count) => count === 1,
    60_000,
  );
  const moved = studio.log.slice(before);
  const closedAt = moved.find((entry) => entry.kind === "delete")?.at ?? 0;
  const openedAt = moved.find((entry) => entry.kind === "connected")?.at ?? 0;
  const stop = openedAt - closedAt;
  checks.add("move out: the old session closes, then one new session opens", closedAt > 0 && stop >= 0, moved);
  checks.add("move out: the stop of the picture is under 5 s", stop < 5_000, {
    stopMs: stop,
    fromPressMs: openedAt - asked,
  });
  let studioWindow = await remoteWindow(studio);
  await shown("the window of the first computer shows the picture", studioWindow, studio);
  const inMain = await panel(main);
  checks.add("move out: the main window has no picture any more", !inMain.frame, inMain);
  checks.add("no scroll: the page of the window does not scroll", (await overflow(studioWindow)) === 0);
  const title = (await panel(studioWindow)).title;
  checks.add("the window has the name of the computer as title", title === "Studio", title);
  await studioWindow(
    `async () => window.__TAURI__.core.invoke("shell_test_snapshot", { name: "window-studio" })`,
  ).catch((error) => say(`  snapshot: ${String(error)}`));

  const studioCreates = creates(studio);
  await pressIn(main, "My computers").catch(() => undefined);
  await pressIn(main, "Open in new window", pair("Studio"));
  await sleep(2_000);
  await pressIn(main, "Remote desktop", pair("Studio"));
  await sleep(2_000);
  checks.add(
    "second open: no new session and one session only",
    creates(studio) === studioCreates && studio.live().length === 1 && !(await panel(main)).frame,
    { creates: creates(studio), live: studio.live() },
  );

  await pressIn(main, "My computers").catch(() => undefined);
  await pressIn(main, "Open in new window", pair("Office"));
  let officeWindow = await remoteWindow(office);
  await shown("the window of the second computer shows the picture", officeWindow, office);
  checks.add("two computers: one session each", studio.live().length === 1 && office.live().length === 1, {
    studio: studio.live(),
    office: office.live(),
  });

  for (const [page, computer, other, chars, code] of [
    [studioWindow, studio, office, "a", 0],
    [officeWindow, office, studio, "b", 11],
  ] as const) {
    const otherKeys = other.keys().length;
    await focusViewer(page);
    await key(page, chars, code);
    await until(
      `the key reaches ${computer.name}`,
      async () => computer.keys(),
      (keys) => keys.some((entry) => entry.includes(`"key":"${chars}"`)),
      10_000,
    ).then(
      () =>
        checks.add(
          `input: a key in the window of ${computer.name} reaches only that computer`,
          other.keys().length === otherKeys,
        ),
      () => checks.add(`input: a key in the window of ${computer.name} reaches only that computer`, false),
    );
  }
  const otherKeys = office.keys().length + studio.keys().length;
  await main(keySource, { kind: "key", chars: "c", code: 8, modifiers: [], queued: false });
  await sleep(1_500);
  checks.add(
    "input: a key in the main window reaches no computer",
    office.keys().length + studio.keys().length === otherKeys,
  );

  await focusViewer(studioWindow);
  await key(studioWindow, "w", 13, ["meta"]);
  await sleep(2_000);
  checks.add(
    "Cmd+W goes to the remote computer and the window stays",
    studio.live().length === 1 && studio.keys().some((entry) => entry.includes('"key":"w","meta":true')),
    studio.keys(),
  );

  await pressIn(studioWindow, "Move back to CodeBot");
  await shown("move back: the main window shows the picture again", main, studio);
  await sleep(1_000);
  checks.add(
    "move back: one session, and the other window stays",
    studio.live().length === 1 && office.live().length === 1,
  );
  await pressIn(main, "Open in new window");
  await until(
    "the first computer is in a window again",
    async () => (await panel(main)).frame,
    (frame) => !frame,
    30_000,
  );
  studioWindow = await remoteWindow(studio);
  await shown("the window of the first computer again", studioWindow, studio);

  await focusViewer(officeWindow);
  await key(officeWindow, "w", 13, ["meta", "shift"]).catch(() => undefined);
  await gone("Shift+Cmd+W ends the session of that window", office).then(
    () => checks.add("close: the session of that window only ends", studio.live().length === 1),
    () => checks.add("close: the session of that window only ends", false, office.live()),
  );

  await sleep(1_500);
  await pressIn(main, "My computers").catch(() => undefined);
  await pressIn(main, "Open in new window", pair("Office"));
  officeWindow = await remoteWindow(office);
  await shown("a closed window opens again", officeWindow, office);
  office.end();
  await until(
    "the window connects again after the host ended the session",
    async () => ({ ...(await panel(officeWindow)), live: office.live() }),
    (value) => value.frame && value.notice === "" && value.live.length === 1 && value.live[0] !== "Office-2",
    60_000,
  );
  checks.add("session ended by the host: the window connects again by itself", true);
  await sleep(10_000);
  const later = await panel(officeWindow);
  checks.add("a window that opens soon after a close stays open", later.frame && office.live().length === 1, {
    later,
    live: office.live(),
  });

  const replaced = [...studio.log, ...office.log].filter(
    (entry) => entry.kind === "replaced" || entry.kind === "reused",
  );
  checks.add("no session threw out another and no grant was used twice", replaced.length === 0, replaced);

  const bars = [...studio.keys(), ...office.keys()].filter((entry) => entry.includes('"bar"'));
  checks.add(
    "no scroll: a viewer page that is too large gets no scrollbar",
    bars.length > 0 && bars.every((entry) => entry.includes('"bar":0')),
    bars,
  );

  const exited = new Promise((done) => app.child.once("exit", done));
  const ended = () => Promise.race([exited.then(() => "exit"), sleep(10_000).then(() => "running")]);
  const press = () => quitFrom(studioWindow).catch((error) => say(`  quit key: ${String(error)}`));
  await press();
  await sleep(500);
  checks.add("one Cmd+Q only warns", app.child.exitCode === null);
  await sleep(3_000);
  await press();
  await sleep(300);
  await press();
  const quit = await ended();
  checks.add("Cmd+Q two times quits the app with a remote window open", quit === "exit", quit);
  if (quit === "running" && app.child.pid) {
    process.kill(-app.child.pid, "SIGTERM");
    await Promise.race([exited, sleep(15_000)]);
  }
  await sleep(1_000);
  checks.add("quit: the hosts have no session left", studio.live().length === 0 && office.live().length === 0, {
    quit,
    studio: studio.live(),
    office: office.live(),
  });
  say(`  unknown requests: ${[...studio.unknown].join(", ")}`);
  say(`  run folder: ${runDir}`);
}

const closers: Array<() => unknown> = [];
const running: { child?: Awaited<ReturnType<typeof startOwner>>["child"] } = {};
let code = 1;
try {
  await main();
  checks.add("the page rule stops nothing on these pages", stoppedByPageRule().length === 0, stoppedByPageRule());
  code = (await checks.writeReport("remote-desktop-window")) ? 0 : 1;
} catch (error) {
  say(`ERROR ${error instanceof Error ? (error.stack ?? error.message) : String(error)}`);
  await checks.writeReport("remote-desktop-window");
} finally {
  for (const check of checks.list.filter((entry) => !entry.passed))
    say(`  ${check.name}: ${JSON.stringify(check.detail)}`);
  if (running.child?.pid && running.child.exitCode === null) {
    try {
      process.kill(-running.child.pid, "SIGTERM");
    } catch {}
  }
  for (const close of closers.reverse()) await Promise.resolve(close()).catch(() => undefined);
}
say(`RESULT: ${code === 0 ? "PASS" : "FAIL"}`);
process.exit(code);

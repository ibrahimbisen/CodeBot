import { spawn, spawnSync } from "node:child_process";
import { createServer } from "node:http";
import { join } from "node:path";
import { isDynamicRecord } from "@codebot/contracts/runtime-values";
import { verifyEd25519Base64Url } from "@codebot/team-client/ed25519";
import { RemoteTeamDirectoryClient } from "@codebot/team-client/remote-directory";
import type { RemoteTeamCommandResult } from "@codebot/team-client/remote-peer";
import { Effect } from "effect";
import { chromium, type Page } from "playwright-core";
import {
  api,
  Checks,
  freePort,
  ROOT,
  startAccountService,
  temporaryFolder,
  textField,
  waitFor,
} from "./account-e2e-support";
import type { ClientCommand } from "./linux-host-link/client";
import { startSignal, stopSignal } from "./signal-e2e-support";
import { writeStandInLauncher } from "./stand-in-program";

const application = process.env.CODEBOT_E2E_APP ?? "";
if (!application) throw new Error("Set CODEBOT_E2E_APP to the program of the packaged Linux app.");

const EMAIL = "linux-host@codebot-test.example";
const PASSWORD = "e2e-own-password-7c1d";
const SECRET = "e2e-signal-secret-with-48-bytes-minimum-0123456789ab";
const AGENT = "E2E Fake Agent";
const LONG = 180_000;
const checks = new Checks();

type Json = string | number | boolean | null | Json[] | { [key: string]: Json };

function field(value: Json, key: string): Json {
  return isDynamicRecord(value) ? (value[key] ?? null) : null;
}

function driverAt(port: number) {
  return async (method: string, path: string, body?: Json): Promise<Json> => {
    const response = await fetch(`http://127.0.0.1:${port}${path}`, {
      method,
      headers: { "content-type": "application/json" },
      ...(body === undefined ? {} : { body: JSON.stringify(body) }),
    });
    const answer: { value: Json } = await response.json();
    if (!response.ok) throw new Error(`WebDriver ${path}: ${JSON.stringify(answer.value)}`);
    return answer.value;
  };
}

function cutNetwork(signalPort: number, on: boolean): void {
  const rules = [
    ["INPUT", "-p", "udp", "!", "--sport", "53", "-j", "DROP"],
    ["INPUT", "-p", "tcp", "--dport", String(signalPort), "-j", "DROP"],
    ["INPUT", "-p", "tcp", "--sport", String(signalPort), "-j", "DROP"],
  ];
  for (const [chain, ...rule] of rules) {
    const result = spawnSync("sudo", ["iptables", on ? "-I" : "-D", chain ?? "", ...rule], { encoding: "utf8" });
    if (result.status !== 0) throw new Error(`iptables: ${result.stderr}`);
  }
}

async function main(): Promise<void> {
  const accountPort = await freePort();
  const signalPort = await freePort();
  const healthPort = await freePort();
  const driverPort = await freePort();
  const nativePort = await freePort();
  const folder = await temporaryFolder("codebot-linux-host");
  const codex = join(folder, "bin", "codex");
  await writeStandInLauncher(codex, join(ROOT, "e2e", "fixtures", "fake-codex.cjs"));

  const service = await startAccountService({
    port: accountPort,
    provider: null,
    clientId: "codebot-e2e",
    clientSecret: "e2e-client-secret-2b6f8d0a4c71",
    environment: {
      REMOTE_SIGNAL_URL: `ws://127.0.0.1:${signalPort}/v1/signal`,
      REMOTE_AUTH_WEBHOOK_URL: `http://127.0.0.1:${signalPort}/internal/auth-events`,
      REMOTE_AUTH_WEBHOOK_SECRET: SECRET,
    },
  });
  const signal = await startSignal({
    port: signalPort,
    healthPort,
    jwksUrl: `${service.origin}/.well-known/jwks.json`,
    controlPlaneUrl: service.origin,
    sessionSecret: SECRET,
    webhookSecret: SECRET,
    turnSecret: SECRET,
    turnHost: "turn.codebot-test.example",
  });

  const driverLog: string[] = [];
  const driver = spawn("tauri-driver", ["--port", String(driverPort), "--native-port", String(nativePort)], {
    stdio: ["ignore", "pipe", "pipe"],
    env: {
      ...process.env,
      CODEBOT_AUTH_API_URL: service.origin,
      CODEBOT_USER_DATA: join(folder, "data"),
      CODEBOT_CODEX_PATH: codex,
    },
  });
  driver.stdout?.on("data", (chunk: Buffer) => driverLog.push(chunk.toString()));
  driver.stderr?.on("data", (chunk: Buffer) => driverLog.push(chunk.toString()));

  const web = createServer();
  let browser: Awaited<ReturnType<typeof chromium.launch>> | null = null;
  let session = "";
  try {
    const signUp = await api(service.origin, "/v1/auth/password/sign-up", {
      body: { email: EMAIL, password: PASSWORD, name: "E2E Person" },
    });
    const token = textField(signUp.body, "sessionToken");
    checks.add("account: the test account exists", Boolean(token), signUp.status);
    if (!token) throw new Error("No test account.");

    await waitFor("the WebDriver service", async () => {
      const answer = await fetch(`http://127.0.0.1:${driverPort}/status`).catch(() => null);
      return answer?.ok ? true : null;
    });
    const webDriver = driverAt(driverPort);
    const created = await webDriver("POST", "/session", {
      capabilities: { alwaysMatch: { "tauri:options": { application } } },
    });
    const sessionPath = `/session/${String(field(created, "sessionId"))}`;
    session = sessionPath;
    await webDriver("POST", `${sessionPath}/timeouts`, { script: 120_000 });

    await waitFor(
      "the main window of the app",
      async () => {
        const handles = await webDriver("GET", `${sessionPath}/window/handles`);
        for (const handle of Array.isArray(handles) ? handles : []) {
          await webDriver("POST", `${sessionPath}/window`, { handle });
          const main = await webDriver("POST", `${sessionPath}/execute/sync`, {
            script:
              'return window.__TAURI_INTERNALS__?.metadata?.currentWindow?.label === "main" && Boolean(window.codebot?.auth)',
            args: [],
          });
          if (main === true) return true;
        }
        return null;
      },
      LONG,
    );

    const inApp = async (expression: string, ...args: Json[]): Promise<Json> => {
      const result = await webDriver("POST", `${sessionPath}/execute/async`, {
        script: `const done = arguments[arguments.length - 1];
          const input = Array.from(arguments).slice(0, -1);
          Promise.resolve().then(async () => ${expression}).then(
            (value) => done({ value: value ?? null }),
            (error) => done({ error: String(error?.message ?? error) }),
          );`,
        args,
      });
      const failed = field(result, "error");
      if (failed !== null) throw new Error(`${expression}: ${String(failed)}`);
      return field(result, "value");
    };

    process.stdout.write(`web view RTCPeerConnection: ${String(await inApp("typeof globalThis.RTCPeerConnection"))}\n`);

    const signedIn = await inApp("window.codebot.auth.passwordSignIn(input[0])", { email: EMAIL, password: PASSWORD });
    checks.add("app: signed in", field(signedIn, "ok") === true, signedIn);

    const published = await waitFor(
      "the published server",
      async () => {
        const status = await inApp("window.codebot.host.getStatus()");
        return field(status, "phase") === "online" ? status : null;
      },
      LONG,
    );
    checks.add("app: the server is online", true, published);

    const agentId = await waitFor(
      "the fake agent",
      async () => {
        const agent = await inApp("window.codebot.agent.createAgent(input[0])", {
          name: AGENT,
          description: "Test agent",
          avatarSeed: "e2e",
          avatarHue: null,
          initialMessage: "hello",
        }).catch((error: Error) => {
          process.stdout.write(`createAgent: ${error.message}\n`);
          return null;
        });
        process.stdout.write(`created: ${JSON.stringify(agent).slice(0, 600)}\n`);
        const id = field(agent, "id");
        if (typeof id === "string") return id;
        await new Promise((done) => setTimeout(done, 3000));
        return null;
      },
      LONG,
    );
    checks.add("app: the fake agent exists", true);

    const directory = new RemoteTeamDirectoryClient({
      apiUrl: service.origin,
      fetch: globalThis.fetch,
      token,
      verifyHostKeySignature: verifyEd25519Base64Url,
    });
    const host = await waitFor(
      "the server in the list of the account",
      async () => {
        const hosts = await Effect.runPromise(directory.listHosts());
        return hosts[0] ?? null;
      },
      LONG,
    );

    const bundle = await Bun.build({
      entrypoints: [join(ROOT, "scripts", "linux-host-link", "client.ts")],
      target: "browser",
    });
    if (!bundle.success) throw new Error(String(bundle.logs));
    const script = await bundle.outputs[0]?.text();
    web.on("request", (request, response) => {
      const isScript = request.url === "/client.js";
      response.setHeader("content-type", isScript ? "text/javascript" : "text/html");
      response.end(isScript ? script : '<!doctype html><script type="module" src="/client.js"></script>');
    });
    const webPort = await freePort();
    await new Promise<void>((done) => web.listen(webPort, "127.0.0.1", done));

    browser = await chromium.launch();
    const page: Page = await browser.newPage();
    page.on("console", (message) => process.stdout.write(`client: ${message.text()}\n`));
    await page.exposeFunction("getBootstrap", (hostId: string, key: string, sessionId: string | null) =>
      Effect.runPromise(directory.createBootstrap(hostId, key, sessionId)),
    );
    await page.exposeFunction("endSession", (sessionId: string) => Effect.runPromise(directory.endSession(sessionId)));
    await page.goto(`http://127.0.0.1:${webPort}/`);
    await page.waitForFunction("window.client");

    const run = async (command: ClientCommand): Promise<RemoteTeamCommandResult> => {
      const answer: RemoteTeamCommandResult = JSON.parse(
        await page.evaluate((input) => window.client.execute(input), JSON.stringify(command)),
      );
      return answer;
    };
    const clientStates = () => page.evaluate(() => window.client.states());
    const lastState = async () => (await clientStates()).at(-1);
    const online = (what: string) => waitFor(what, async () => ((await lastState()) === "online" ? true : null), LONG);

    const connected = await run({ type: "connect", hostId: host.hostId, hostPublicKey: host.devicePublicKey });
    checks.add("client: the connect command passed", connected.ok, connected);
    await online("the online state of the server");
    checks.add("client: the server is online", true);

    const agents = await run({ type: "request", method: "GET", path: "/v1/agents", body: null });
    checks.add("client: the agent list has the agent", JSON.stringify(agents.body).includes(AGENT), agents.body);

    const replies = async (): Promise<number> => {
      const conversation = await run({
        type: "request",
        method: "GET",
        path: `/v1/agents/${agentId}/conversation`,
        body: null,
      });
      return JSON.stringify(conversation.body ?? null).split("[done ").length - 1;
    };
    const reply = async (text: string): Promise<boolean> => {
      const before = await replies();
      const sent = await run({
        type: "request",
        method: "POST",
        path: `/v1/agents/${agentId}/messages`,
        body: { text, attachmentDraftIds: [], replyToMessageId: null, timezone: "UTC" },
      });
      if (!sent.ok) {
        process.stdout.write(`send: ${JSON.stringify(sent)}\n`);
        return false;
      }
      return waitFor(`the answer to ${text}`, async () => ((await replies()) > before ? true : null), LONG);
    };
    checks.add("client: the fake agent answers", await reply("ping-before-cut"));

    const large = await run({
      type: "request",
      method: "GET",
      path: `/v1/agents/${agentId}/conversation`,
      body: null,
    });
    checks.add("client: the conversation comes over the link", large.ok, large.status);

    cutNetwork(signalPort, true);
    try {
      await waitFor("the loss of the connection", async () => ((await lastState()) !== "online" ? true : null)).catch(
        () => null,
      );
      await new Promise((done) => setTimeout(done, 25_000));
    } finally {
      cutNetwork(signalPort, false);
    }
    const stateAfterCut = await lastState();
    await waitFor(
      "the connection after the cut",
      async () => {
        const answer = await run({ type: "request", method: "GET", path: "/v1/agents", body: null }).catch(() => null);
        if (answer?.ok) return true;
        await run({ type: "connect", hostId: host.hostId, hostPublicKey: host.devicePublicKey }).catch(() => null);
        return null;
      },
      LONG,
    );
    await online("the online state after the cut");
    checks.add("client: online again after a network cut", true, {
      stateAfterCut,
      states: await clientStates(),
    });
    checks.add("client: the fake agent answers after the cut", await reply("ping-after-cut"));
  } catch (error) {
    checks.add("the run finished", false, error instanceof Error ? error.message : String(error));
  } finally {
    if (session) await driverAt(driverPort)("DELETE", session).catch(() => undefined);
    await browser?.close();
    web.close();
    driver.kill();
    await stopSignal(signal);
    await service.stop();
    process.stdout.write(`--- app and driver ---\n${driverLog.join("").slice(-30_000)}\n`);
    process.stdout.write(`--- signal ---\n${signal.logs.slice(-60).join("\n")}\n`);
  }
  for (const check of checks.list.filter((entry) => !entry.passed)) {
    process.stdout.write(`failed: ${check.name} ${JSON.stringify(check.detail)}\n`);
  }
  if (!(await checks.writeReport("linux-host-link-e2e"))) process.exitCode = 1;
}

await main();
process.exit(process.exitCode ?? 0);

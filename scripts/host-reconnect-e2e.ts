import { mkdirSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { Checks, freePort } from "./account-e2e-support";
import { say, sleep } from "./chat-e2e-support";
import { REPO } from "./server-connection-e2e/routes";
import { SignalGate } from "./server-connection-e2e/signal-gate";
import { type AppHandle, until, World, waitForTurn } from "./server-connection-e2e/world";

interface Seen {
  state: string;
  code: string;
  reference: string;
}

const AWAY_MS = Number(process.env.HR_AWAY_SECONDS ?? "180") * 1_000;
const LIMIT_MS = Number(process.env.HR_LIMIT_SECONDS ?? "420") * 1_000;
const TARGET_MS = 15_000;
const HOST_LATE_MS = 6_000;
const SILENT_HOST_SHOWN_MS = 45_000;
const DEAD_SOCKET_LIMIT_MS = 75_000;
const only = (process.env.HR_ONLY ?? "").split(",").filter(Boolean);
const label = process.env.HR_LABEL ?? "run";
const hostShell = process.env.HR_HOST_SHELL;
const world = new World(hostShell ? { hostShell } : {});
const checks = new Checks();
let gate: SignalGate;

async function look(client: AppHandle | null = world.client): Promise<Seen> {
  if (!client) return { state: "none", code: "", reference: "" };
  return client.call<Seen>(`async () => {
    const server = (await window.codebot.servers.list()).find((item) => item.kind !== "local");
    return { state: server?.state ?? "none", code: server?.issue?.code ?? "", reference: server?.issue?.reference ?? "" };
  }`);
}

const online = (seen: Seen) => seen.state === "online";
const shown = (seen: Seen) => [seen.state, seen.code, seen.reference].filter(Boolean).join(" ");

function watch(): { stop: () => string[] } {
  const started = Date.now();
  const steps: string[] = [];
  let last = "";
  let running = true;
  void (async () => {
    while (running) {
      const next = shown(await look().catch(() => ({ state: "no answer", code: "", reference: "" })));
      if (next !== last) steps.push(`${((Date.now() - started) / 1000).toFixed(1)}s ${next}`);
      last = next;
      await sleep(250);
    }
  })();
  return {
    stop: () => {
      running = false;
      return steps;
    },
  };
}

async function timeToOnline(limit = LIMIT_MS): Promise<number | null> {
  const started = Date.now();
  while (Date.now() - started < limit) {
    if (online(await look().catch(() => ({ state: "", code: "", reference: "" })))) return Date.now() - started;
    await sleep(200);
  }
  return null;
}

const text = (ms: number | null) => (ms === null ? `not online after ${LIMIT_MS / 1000} s` : `${ms} ms`);

async function servicesAway(ms: number): Promise<void> {
  await gate.close();
  await world.stopSignalServer();
  await world.stopAccount();
  await sleep(ms);
}

async function servicesBack(): Promise<void> {
  await world.startAccount();
  await world.startSignalServer();
  gate.open();
}

async function liveLink(): Promise<void> {
  await until("online before the test", look, online, 120_000);
  const seen = watch();
  const awaySince = Date.now();
  await servicesAway(AWAY_MS);
  const during = await look();
  const tries = (Date.now() - awaySince) / 1000;
  gate.holdHosts(true);
  await servicesBack();
  const back = Date.now();
  await until(
    "the client asked Signal",
    async () => gate.connects(back, "client"),
    (count) => count > 0,
    60_000,
  ).catch(() => 0);
  await sleep(HOST_LATE_MS);
  gate.holdHosts(false);
  await until(
    "the host is at Signal",
    async () => gate.connects(back, "host"),
    (count) => count > 0,
    60_000,
  );
  const ms = await timeToOnline();
  await sleep(5_000);
  const after = await look();
  const steps = seen.stop();
  checks.add(
    `services away ${Math.round(tries)} s, the direct link works: the computer stays online`,
    online(during) && ms !== null && ms < TARGET_MS && online(after) && steps.length === 1,
    `${text(ms)}; ${steps.join(" | ")}`,
  );
}

async function lostLink(): Promise<void> {
  await until("online before the test", look, online, 120_000);
  const seen = watch();
  await gate.close();
  await world.stopSignalServer();
  await world.stopAccount();
  await world.host.quit();
  await sleep(AWAY_MS);
  const during = await look();
  await servicesBack();
  const back = Date.now();
  await world.startHostApp();
  await until(
    "the host is at Signal",
    async () => gate.connects(back, "host"),
    (count) => count > 0,
    180_000,
  );
  const ms = await timeToOnline();
  const steps = seen.stop();
  checks.add(
    "services away and the other computer restarts: online again",
    ms !== null && ms < TARGET_MS,
    `${text(ms)} after the host was at Signal; ${steps.join(" | ")}`,
  );
  checks.add(
    "while the service is away the text does not blame the other computer",
    during.reference.startsWith("service/"),
    shown(during),
  );
}

async function clientStartsFirst(): Promise<void> {
  await world.host.quit();
  await world.client?.quit();
  await world.startClientApp();
  const asked = Date.now();
  await until(
    "the client asked Signal",
    async () => gate.connects(asked, "client"),
    (count) => count > 0,
    60_000,
  );
  await sleep(20_000);
  const during = await look();
  const waited = gate.connects(asked, "client");
  const started = Date.now();
  await world.startHostApp();
  await until(
    "the host is at Signal",
    async () => gate.connects(started, "host"),
    (count) => count > 0,
    180_000,
  );
  const ms = await timeToOnline();
  checks.add(
    "the other computer was off and starts: online",
    ms !== null && ms < TARGET_MS,
    `${text(ms)} after the host was at Signal; before: ${shown(during)}; ${waited} asks in 20 s`,
  );
}

async function silentSocket(): Promise<void> {
  await until("online before the test", look, online, 120_000);
  await world.client?.quit();
  const silenced = Date.now();
  const count = gate.silence("host");
  await world.startClientApp();
  const ms = await timeToOnline();
  const total = Date.now() - silenced;
  checks.add(
    "the Signal socket of the other computer goes silent without a close: online again",
    count > 0 && ms !== null && total < DEAD_SOCKET_LIMIT_MS,
    `${count} silent sockets; ${ms === null ? text(ms) : `online ${total} ms after the silence`}`,
  );
}

async function clientSleeps(): Promise<void> {
  await until("online before the test", look, online, 120_000);
  world.client?.freeze(true);
  gate.silence("client");
  await sleep(40_000);
  world.client?.freeze(false);
  const ms = await timeToOnline();
  await sleep(20_000);
  const after = await look();
  checks.add(
    "this computer sleeps 40 s and wakes: online",
    ms !== null && ms < TARGET_MS && online(after),
    `${text(ms)}; 20 s later: ${shown(after)}`,
  );
}

async function hoverRetry(): Promise<void> {
  await until("online before the test", look, online, 120_000);
  await gate.close();
  await world.host.quit();
  await until("the client noticed", look, (seen) => !online(seen), 60_000);
  await sleep(20_000);
  gate.open();
  const asked = Date.now();
  const id = await world.client?.call<string>(
    `async () => (await window.codebot.servers.list()).find((item) => item.kind !== "local")?.id ?? ""`,
  );
  await world.client?.call(
    `async (id) => window.codebot.servers.retryConnection(id).then(() => "", (error) => String(error?.message ?? error))`,
    id,
  );
  const ms = Date.now() - asked;
  const count = gate.connects(asked, "client");
  checks.add("a retry by hand asks at once and answers", count > 0 && ms < TARGET_MS, `${count} asks; ${ms} ms`);
}

async function hostStartsWhileAway(): Promise<void> {
  await until("online before the test", look, online, 120_000);
  await world.host.quit();
  await gate.close();
  await world.stopSignalServer();
  await world.stopAccount();
  await world.startHostApp();
  await sleep(45_000);
  await servicesBack();
  const ms = await timeToOnline(150_000);
  checks.add(
    "the other computer starts while the service is away: online again",
    ms !== null,
    ms === null ? "not online after 150 s" : `${ms} ms after the service is back`,
  );
}

async function hostStopsAnswering(): Promise<void> {
  await until("online before the test", look, online, 120_000);
  await sleep(10_000);
  world.host.freeze(true);
  const frozen = Date.now();
  await until("the client noticed", look, (seen) => !online(seen), 90_000).catch(() => undefined);
  const noticed = Date.now() - frozen;
  await sleep(Math.max(0, 60_000 - noticed));
  world.host.freeze(false);
  const ms = await timeToOnline(150_000);
  checks.add(
    "the other computer stops answering: shown as not connected, then online again",
    noticed < SILENT_HOST_SHOWN_MS && ms !== null,
    `not connected after ${noticed} ms; ${ms === null ? "not online after 150 s" : `online ${ms} ms after it answers again`}`,
  );
}

const scenarios: Array<[string, () => Promise<void>]> = [
  ["early", hostStartsWhileAway],
  ["frozen", hostStopsAnswering],
  ["live", liveLink],
  ["lost", lostLink],
  ["first", clientStartsFirst],
  ["silent", silentSocket],
  ["sleep", clientSleeps],
  ["hover", hoverRetry],
];

try {
  await waitForTurn(2);
  await world.start();
  const inner = world.signalInput.port;
  const outer = await freePort();
  gate = new SignalGate(outer, `http://127.0.0.1:${inner}`);
  world.signalPort = outer;
  await world.stopAccount();
  await world.startAccount();
  gate.open();
  world.closers.push(() => gate.close());
  await world.startHost();
  const client = await world.startClientApp();
  await world.signInApp(client, world.owner, false);
  await until("the client shows the host online", look, online, 120_000);
  for (const [name, run] of scenarios) {
    if (only.length > 0 && !only.includes(name)) continue;
    say(`== ${name}`);
    await run().catch((error) => checks.add(name, false, String(error)));
  }
} catch (error) {
  checks.add("the test runs", false, String(error));
} finally {
  await world.stop();
}
const folder = join(REPO, ".codebot-build", "host-reconnect");
mkdirSync(folder, { recursive: true });
writeFileSync(join(folder, `${label}.json`), JSON.stringify({ label, awayMs: AWAY_MS, checks: checks.list }, null, 2));
for (const check of checks.list) say(`${check.passed ? "PASS" : "FAIL"} ${check.name}: ${String(check.detail ?? "")}`);
process.exit(checks.list.every((check) => check.passed) ? 0 : 1);

import { spawnSync } from "node:child_process";
import { randomBytes } from "node:crypto";
import { chmod, mkdir, mkdtemp, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { connect as connectTls } from "node:tls";
import { generateAccountKeys } from "../apps/auth-api/src/bun/keys";
import { api, Checks, ROOT, registerHost, signIn, startRemoteSession, textField, waitFor } from "./account-e2e-support";
import { type OidcMock, startOidcMock } from "./oidc-mock-server";
import { connect, iceUrls, type Peer } from "./signal-e2e-support";

const NAME = "remote-home-stack";
const COMPOSE_FILE = join(ROOT, "remote/compose.home.yaml");
const PROJECT = `codebot-home-e2e-${randomBytes(3).toString("hex")}`;
const ACCOUNT_PORT = 3100;
const SIGNAL_PORT = 8081;
const HEALTH_PORT = 9642;
const OIDC_PORT = 3199;
const TURN_DOMAIN = "localhost";
const IDLE_SECONDS = 12;
const CLIENT_ID = "codebot-home-e2e";
const CLIENT_SECRET = `home-e2e-client-${randomBytes(12).toString("hex")}`;
const ALICE = { user: "alice", password: "alice-password-1" };
const START_LIMIT_MS = 240_000;
const WAIT_LIMIT_MS = 30_000;

const checks = new Checks();
const accountOrigin = `http://127.0.0.1:${ACCOUNT_PORT}`;
const signalUrl = `ws://127.0.0.1:${SIGNAL_PORT}/v1/signal`;

function secret(): string {
  return randomBytes(48).toString("base64url");
}

function compose(folder: string, args: string[]): { status: number | null; output: string } {
  const result = spawnSync(
    "docker",
    ["compose", "-p", PROJECT, "--env-file", join(folder, ".env.home"), "-f", COMPOSE_FILE, ...args],
    { cwd: ROOT, encoding: "utf8", maxBuffer: 64 * 1024 * 1024 },
  );
  return { status: result.status, output: `${result.stdout ?? ""}${result.stderr ?? ""}` };
}

async function writeTurnCertificate(folder: string): Promise<string> {
  const tlsFolder = join(folder, "turn-tls");
  await mkdir(tlsFolder, { recursive: true });
  const made = spawnSync(
    "openssl",
    [
      "req",
      "-x509",
      "-newkey",
      "ec",
      "-pkeyopt",
      "ec_paramgen_curve:prime256v1",
      "-nodes",
      "-days",
      "2",
      "-subj",
      `/CN=${TURN_DOMAIN}`,
      "-keyout",
      join(tlsFolder, "privkey.pem"),
      "-out",
      join(tlsFolder, "fullchain.pem"),
    ],
    { encoding: "utf8" },
  );
  if (made.status !== 0) throw new Error(`openssl failed: ${made.stderr}`);
  await chmod(join(tlsFolder, "privkey.pem"), 0o644);
  await chmod(join(tlsFolder, "fullchain.pem"), 0o644);
  await chmod(tlsFolder, 0o755);
  return tlsFolder;
}

function turnTlsHandshake(): Promise<boolean> {
  return new Promise((done) => {
    const socket = connectTls({ host: "127.0.0.1", port: 5349, servername: TURN_DOMAIN, rejectUnauthorized: false });
    const timer = setTimeout(() => {
      socket.destroy();
      done(false);
    }, 5_000);
    socket.once("secureConnect", () => {
      clearTimeout(timer);
      socket.end();
      done(true);
    });
    socket.once("error", () => {
      clearTimeout(timer);
      done(false);
    });
  });
}

async function writeConfiguration(folder: string): Promise<void> {
  const tlsFolder = await writeTurnCertificate(folder);
  const keys = await generateAccountKeys();
  const webhookSecret = secret();
  const account = [
    `ACCOUNT_PUBLIC_URL=${accountOrigin}`,
    `ACCOUNT_SECRET_KEY=${keys.secretKey}`,
    "ACCOUNT_REVALIDATE_SECONDS=1",
    "ACCOUNT_TICKET_FRESHNESS_SECONDS=1",
    "OIDC_PROVIDER_NAME=Mock Cloud",
    `OIDC_ISSUER_URL=http://127.0.0.1:${OIDC_PORT}`,
    `OIDC_CLIENT_ID=${CLIENT_ID}`,
    `OIDC_CLIENT_SECRET=${CLIENT_SECRET}`,
    `REMOTE_TICKET_KEY_ID=${keys.keyId}`,
    `REMOTE_TICKET_PRIVATE_JWK='${keys.privateJwk}'`,
    `REMOTE_TICKET_PUBLIC_JWKS='${keys.publicJwks}'`,
    `REMOTE_SIGNAL_URL=${signalUrl}`,
    "CODEBOT_LOG_LEVEL=info",
    "",
  ];
  const home = [
    `TURN_DOMAIN=${TURN_DOMAIN}`,
    "TURN_PUBLIC_IP=127.0.0.1",
    "TURN_MIN_PORT=49160",
    "TURN_MAX_PORT=49200",
    `TURN_TLS_DIR=${tlsFolder}`,
    `ACCOUNT_LOCAL_PORT=${ACCOUNT_PORT}`,
    `SIGNAL_LOCAL_PORT=${SIGNAL_PORT}`,
    `SIGNAL_HEALTH_PORT=${HEALTH_PORT}`,
    `ACCOUNT_ENV_FILE_PATH=${join(folder, "account.env")}`,
    `REMOTE_SESSION_SECRET=${secret()}`,
    `REMOTE_AUTH_WEBHOOK_SECRET=${webhookSecret}`,
    `REMOTE_METRICS_TOKEN=${secret()}`,
    `TURN_SHARED_SECRET=${secret()}`,
    `REMOTE_SIGNAL_IDLE_SECONDS=${IDLE_SECONDS}`,
    "",
  ];
  await writeFile(join(folder, "account.env"), account.join("\n"), { mode: 0o644 });
  await writeFile(join(folder, ".env.home"), home.join("\n"), { mode: 0o600 });
}

async function status(url: string): Promise<number> {
  try {
    const response = await fetch(url);
    await response.body?.cancel();
    return response.status;
  } catch {
    return 0;
  }
}

async function closedWithin(peer: Peer, limitMs: number): Promise<{ code: number; reason: string } | null> {
  return Promise.race([peer.closed, new Promise<null>((done) => setTimeout(() => done(null), limitMs))]);
}

async function main(folder: string, mock: OidcMock): Promise<void> {
  await writeConfiguration(folder);
  const config = compose(folder, ["config", "--quiet"]);
  checks.add("the home compose file is valid with the example settings", config.status === 0, config.output.trim());
  const up = compose(folder, ["up", "-d", "--build", "--wait", "--wait-timeout", String(START_LIMIT_MS / 1_000)]);
  checks.add("the account service, Signal and TURN start and report healthy", up.status === 0, up.output.slice(-4_000));
  if (up.status !== 0) return;

  checks.add(
    "the account service answers on the loopback port that the tunnel uses",
    (await status(`${accountOrigin}/health/ready`)) === 200 &&
      (await status(`${accountOrigin}/.well-known/jwks.json`)) === 200,
  );
  checks.add(
    "Signal answers on the loopback port that the tunnel uses",
    (await status(`http://127.0.0.1:${SIGNAL_PORT}/health/ready`)) === 200,
  );
  const turnHealth = await waitFor(
    "the TURN relay allocates",
    async () => ((await status(`http://127.0.0.1:${SIGNAL_PORT}/health/turn`)) === 200 ? true : null),
    WAIT_LIMIT_MS,
  ).catch(() => false);
  checks.add("Signal allocates a relay on the coturn container with the shared TURN secret", turnHealth === true);

  const tlsReady = await waitFor(
    "TURN answers TLS on port 5349",
    async () => ((await turnTlsHandshake()) ? true : null),
    WAIT_LIMIT_MS,
  ).catch(() => false);
  checks.add("coturn answers TLS on port 5349 with the certificate of the TURN folder", tlsReady === true);

  const alice = await signIn({ origin: accountOrigin }, ALICE);
  checks.add("a user signs in through the account service in Docker", alice.sessionToken.length > 0);
  const host = await registerHost(accountOrigin, alice.sessionToken, "Alice Mac mini");
  const hostTicket = await api(accountOrigin, `/v2/remote/hosts/${host.hostId}/ticket`, {
    body: { machineToken: host.machineToken },
  });
  checks.add(
    "the host ticket names the Signal address of the home server",
    textField(hostTicket.body, "signalUrl") === signalUrl,
    textField(hostTicket.body, "signalUrl"),
  );

  const hostPeer = await connect(signalUrl);
  hostPeer.send({ type: "hello", version: 1, peer: "host", token: textField(hostTicket.body, "ticket") });
  const hostReady = await hostPeer.next("ready").catch(() => null);
  checks.add("Signal accepts the host ticket with the key set of the account service", hostReady !== null);
  const urls = hostReady ? iceUrls(hostReady) : [];
  checks.add(
    "Signal gives TURN addresses on the TURN name of the home server",
    urls.some((url) => url.startsWith(`turn:${TURN_DOMAIN}:3478`)),
    urls,
  );
  checks.add(
    "Signal gives the TURN over TLS address on port 5349",
    urls.some((url) => url === `turns:${TURN_DOMAIN}:5349?transport=tcp`),
    urls,
  );

  const sessionId = await startRemoteSession(accountOrigin, alice.sessionToken, host.hostId);
  const clientTicket = await api(accountOrigin, `/v2/remote/sessions/${sessionId}/ticket`, {
    token: alice.sessionToken,
    body: { clientPublicKey: randomBytes(32).toString("base64url") },
  });
  const clientPeer = await connect(signalUrl);
  clientPeer.send({ type: "hello", version: 1, peer: "client", token: textField(clientTicket.body, "ticket") });
  const clientReady = await clientPeer.next("ready").catch(() => null);
  const hostSawClient = await hostPeer.next("peer-ready").catch(() => null);
  checks.add(
    "a client of the same account reaches the host through Signal",
    clientReady !== null && hostSawClient !== null,
    { client: clientPeer.messages.slice(0, 2).map((message) => message.type) },
  );

  const idleClose = await closedWithin(hostPeer, IDLE_SECONDS * 2_500);
  checks.add(
    "an idle Signal socket stays open: Signal pings it before a tunnel would close it",
    idleClose === null,
    idleClose,
  );

  mock.disableUser(ALICE.user);
  const clientClosed = await closedWithin(clientPeer, WAIT_LIMIT_MS);
  const hostClosed = await closedWithin(hostPeer, WAIT_LIMIT_MS);
  checks.add(
    "when the identity provider disables the user, the account service tells Signal over loopback and Signal drops both sockets",
    clientClosed !== null && hostClosed !== null,
    { clientClosed, hostClosed },
  );
}

const folder = await mkdtemp(join(tmpdir(), "codebot-home-stack-"));
let mock: OidcMock | null = null;
let exitCode = 1;
try {
  mock = await startOidcMock({
    mode: "oidc",
    clientId: CLIENT_ID,
    clientSecret: CLIENT_SECRET,
    redirectUri: `${accountOrigin}/v1/auth/oidc/callback`,
    users: [{ id: ALICE.user, password: ALICE.password, displayName: "Alice Example", email: null }],
    port: OIDC_PORT,
  });
  await main(folder, mock);
} catch (error) {
  checks.add("the scenario finished", false, error instanceof Error ? error.message : String(error));
} finally {
  const logs = compose(folder, ["logs", "--no-color", "--tail", "200"]);
  process.stdout.write(logs.output);
  compose(folder, ["down", "-v", "--remove-orphans"]);
  await mock?.close().catch(() => undefined);
  await rm(folder, { recursive: true, force: true });
  exitCode = (await checks.writeReport(NAME)) ? 0 : 1;
}
process.exit(exitCode);

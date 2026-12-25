// The test of the connection between one CodeBot app and a CodeBot server (a hidden host, a hidden client app, a local
// account service and a local Signal). It runs over the real WebRTC path and uses only empty test profiles.
//
//   bun scripts/server-connection-e2e.ts            the fast part (a few minutes)
//   bun scripts/server-connection-e2e.ts --long     the long part (sleeps of 20 s and 2 min, soak of SOAK_MINUTES, default 30)
//
// Environment: CODEBOT_E2E_SHELL_BIN (the app), CODEBOT_REMOTE_API_DIR (the Signal code), SC_NO_CLIENT=1 (no second app),
// CODEBOT_TEAM_CLIENT_SOURCE (the `packages/team-client/src` of another release, for the page of the peers).
import { execFileSync } from "node:child_process";
import { existsSync, mkdirSync, readFileSync, renameSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { isDynamicRecord } from "@codebot/contracts/runtime-values";
import type { TeamProtocolV2Json } from "@codebot/contracts/team-protocol/v2";
import { api, Checks } from "./account-e2e-support";
import { say, sleep } from "./chat-e2e-support";
import { REPO, readRoutes, scanRoutes } from "./server-connection-e2e/routes";
import { getRoutesFor, type RoleName, sweep } from "./server-connection-e2e/sweep";
import { type AppHandle, NO_ANSWER, type Person, until, World, waitForTurn } from "./server-connection-e2e/world";

const UNSERVED_FILE = join(import.meta.dirname, "server-connection-e2e", "routes.unserved.json");
const long = process.argv.includes("--long");
const noClient = process.env.SC_NO_CLIENT === "1";
const soakMinutes = Number(process.env.SOAK_MINUTES ?? "30");
const checks = new Checks();
/** `--old-client=<tag>`: the page of the peers uses the team client of an older release, against this host. */
const oldTag = process.argv.find((arg) => arg.startsWith("--old-client="))?.slice("--old-client=".length);
const OUT = `${long ? "server-connection-long" : "server-connection"}${oldTag ? `-old-${oldTag}` : ""}`;
const world = new World({ teamClientSource: oldTag ? oldClientSource(oldTag) : undefined });
/** Bugs that the test found and that wait for a fix: shown, not counted as a failure. */
const knownBugs: string[] = [];
/** `SC_ONLY=resilience,removal`: run only these scenarios (to find a cause). The report then has fewer checks. */
const only = (process.env.SC_ONLY ?? "").split(",").filter(Boolean);
const secondsOf = (name: string, usual: number[]) =>
  process.env[name] ? process.env[name].split(",").map(Number) : usual;
/** The last steps of a peer, for the detail of a failed check. */
const lastSteps = async (who: string) => (await world.page.evaluate((name) => window.sc.steps(name), who)).slice(-25);

function oldClientSource(tag: string): string {
  const folder = join(REPO, ".codebot-build", "old-client", tag);
  mkdirSync(folder, { recursive: true });
  execFileSync("sh", ["-c", `git archive ${tag} packages/team-client/src | tar -x -C "${folder}"`], { cwd: REPO });
  return join(folder, "packages", "team-client", "src");
}

const lost = (states: string[]) => states.filter((state) => !state.startsWith("online"));

async function stays(name: string, who: string, act: () => Promise<string>): Promise<void> {
  await world.online(who);
  const before = (await world.states(who)).length;
  const detail = await act();
  const after = await world.ask(who, "GET", "/v1/channels");
  const drops = lost((await world.states(who)).slice(before));
  const detailText = `${detail}; ${drops.join(", ") || "no drop"}; ${after.status}`;
  // An older client (`--old-client`) ended its connection on such a case before 0.81.5: shown, not counted.
  if (oldTag && drops.length > 0) knownBugs.push(`old client ${oldTag}: ${name}: ${detailText}`);
  else checks.add(name, drops.length === 0 && after.status === 200, detailText);
}

/** A test window is in the window list with alpha 0. It must stay out of Mission Control and the window cycle. */
async function outOfSight(name: string, app: AppHandle): Promise<void> {
  const behavior = await app
    .call<{ bits: number; managed: boolean; stationary: boolean; ignoresCycle: boolean }>(
      `async () => window.__TAURI__.core.invoke("shell_test_window_behavior")`,
    )
    .catch((error) => ({ bits: -1, managed: true, stationary: false, ignoresCycle: false, error: String(error) }));
  checks.add(
    `the window of the ${name} app stays out of Mission Control and the window cycle`,
    behavior.stationary && behavior.ignoresCycle && !behavior.managed,
    behavior,
  );
}

async function setup(): Promise<{ guest: Person }> {
  await world.start();
  await world.startHost();
  await outOfSight("host", world.host);
  await world.startPage();
  await world.host.call(
    `async () => window.codebot.hostAdmin.setAdvancedFeature({ feature: "channels", enabled: true }, "local")`,
  );
  await world.host.call(`async () => { setTimeout(() => location.reload(), 200); return true; }`);
  await sleep(5_000);
  await world.host
    .call(
      `async () => window.codebot.agent.channelCommand({ type: "save", operationId: "save-notes", channelId: "notes", draft: { name: "Notes", title: "", instructions: "", members: [], leadAgentId: null, people: [], talk: "people" } }, "local")`,
    )
    .catch((error) => say(`notes chat: ${String(error)}`));
  await world.addMember("Ann Admin", "ann@example.com", "admin");
  await world.addMember("Max Member", "max@example.com", "member");
  const guest = await world.signUp("Gus Guest", "gus@example.com");
  const invite = await world.host.call<{ invites: Array<{ inviteUrl?: string }> }>(
    `async (input) => window.codebot.agent.channelInvitations(input, "local")`,
    { channelId: "notes", action: "invite", email: guest.email, showEarlier: false },
  );
  const link = new URL(invite.invites[0]?.inviteUrl ?? "https://none.invalid/");
  const fields = new URLSearchParams(link.hash.slice(1) || link.search);
  const accepted = await world.api("/v2/remote/invites/accept", guest.token, { token: fields.get("invite") });
  checks.add(
    "a chat guest joins by an invite link",
    accepted.status === 200 || accepted.status === 204,
    accepted.status,
  );
  checks.add("the chat of the guest has its own host in the account", await world.useGuestChatHost("Gus Guest"));
  say(`guest host ${JSON.stringify(world.targets.get("Gus Guest")?.hostId)}, main host ${world.hostId}`);
  for (const target of [world.targets.get("Gus Guest")?.hostId ?? "", world.hostId]) {
    const probe = await world.api("/v2/remote/sessions", guest.token, { hostId: target });
    say(`guest session probe ${target.slice(0, 8)}: ${probe.status}`);
  }
  for (const name of ["Ada Owner", "Ann Admin", "Max Member", "Gus Guest"]) await world.addPeer(name);
  return { guest };
}

/** The reads of the screens whose host routes are in `routes.unserved.json`: group and function. */
const UNSERVED_SCREENS: Array<[string, string]> = [
  ["hostAdmin", "getAuditLog"],
  ["hostAdmin", "getMachineAlerts"],
  ["hostAdmin", "getUpdateStatus"],
  ["storage", "getMachineMetrics"],
];

const ROLES: Array<[string, RoleName]> = [
  ["Gus Guest", "guest"],
  ["Ada Owner", "owner"],
  ["Ann Admin", "admin"],
  ["Max Member", "member"],
];

async function connectAndSweep(): Promise<void> {
  const reads = readRoutes();
  for (const [who, role] of ROLES) {
    const started = Date.now();
    const first = await world.online(who);
    checks.add(`${role}: connects and reads /v1/compatibility`, first.status === 200, first.status);
    const result = await sweep(world, who, role, getRoutesFor(reads));
    checks.add(
      `${role}: all ${result.total} read requests get an answer that the client can read`,
      result.unreadable.length === 0 && result.errors5xx.length === 0 && result.lostConnection.length === 0,
      JSON.stringify({
        ok: result.ok,
        refused: result.refused,
        needInput: result.needInput,
        bad: [...result.unreadable, ...result.errors5xx, ...result.lostConnection].slice(0, 12),
        ms: Date.now() - started,
      }),
    );
    checks.add(
      `${role}: a refusal never ends the connection`,
      result.lostConnection.length === 0 && result.stillOnline,
      result.lostConnection.slice(0, 5),
    );
    if (role === "owner") {
      const served = scanRoutes();
      const hostNamed = result.unserved.filter((path) => served.get(path)?.has("host"));
      if (process.env.SC_WRITE_UNSERVED === "1")
        writeFileSync(UNSERVED_FILE, `${JSON.stringify(hostNamed.sort(), null, 2)}\n`);
      const known = new Set<string>(JSON.parse(readFileSync(UNSERVED_FILE, "utf8")));
      const added = hostNamed.filter((path) => !known.has(path));
      checks.add("owner: no new read route that the Mac host names and answers as unknown", added.length === 0, {
        added,
        known: known.size,
      });
      say(
        `routes of the client code that the Mac host does not serve: ${result.unserved.filter((path) => !served.get(path)?.has("host")).join(" ")}`,
      );
    }
    if (role === "guest")
      checks.add(
        `${role}: reads only the routes of a chat guest`,
        result.leaks.length === 0,
        result.leaks.slice(0, 10),
      );
    if (role === "member")
      checks.add(`${role}: reads no secret admin route`, result.leaks.length === 0, result.leaks.slice(0, 10));
    if (role === "owner")
      say(`owner answers: ${result.ok} ok, ${result.refused} refused, ${result.needInput} need an input`);
  }
}

async function settingsOfTheClientApp(): Promise<void> {
  if (noClient) {
    say("no client app: the Mac client part is skipped");
    return;
  }
  const client = await world.startClientApp();
  await outOfSight("client", client);
  await world.signInApp(client, world.owner, false);
  const list = await until(
    "the client app lists the host",
    () => client.call<Array<{ id: string; kind: string; state: string }>>(`async () => window.codebot.servers.list()`),
    (items) => items.some((item) => item.kind !== "local" && item.state === "online"),
    90_000,
  );
  const id = list.find((item) => item.kind !== "local")?.id ?? "";
  checks.add("the Mac client shows the host online", id !== "", id);
  const call = (name: string) =>
    client.call<string>(
      `async ({ name, id }) => window.codebot.servers[name](id).then(() => "", (error) => String(error?.message ?? error))`,
      { name, id },
    );
  for (const name of ["refreshIdentity", "getPresenceFor", "listMembers", "listInvites"]) {
    const failure = await call(name);
    checks.add(`Server settings read: servers.${name} works on the joined host`, failure === "", failure);
  }
  const shared = join(world.runDir, "host", "home", "CodeBot", "Shared");
  mkdirSync(shared, { recursive: true });
  writeFileSync(join(shared, "team plan.md"), "The plan of the team");
  const preview = await client.call<string>(
    `async (id) => window.codebot.agent.previewSharedFile({ path: "Shared/team plan.md" }, id).then(
      (file) => new TextDecoder().decode(new Uint8Array(file.bytes ?? [])) || JSON.stringify(file),
      (error) => String(error?.message ?? error),
    )`,
    id,
  );
  checks.add("a file of the shared folder opens on the joined host", preview.includes("The plan of the team"), preview);
  const size = 24 * 1024 * 1024;
  const own = await client.call<string[]>(
    `async (sizes) => {
      const agent = window.codebot.agent;
      await window.codebot.servers.select("local");
      const paste = (size) => new Promise((done) => {
        const off = agent.onAttachmentImport((event) => {
          if (event.type !== "completed" && event.type !== "error") return;
          off();
          if (event.type === "error") return done(event.message);
          const file = event.attachments[0];
          void agent.discardDraftAttachment(file.id, "local").then(() => done(String(file.size)));
        });
        const clipboardData = new DataTransfer();
        clipboardData.items.add(new File([new Uint8Array(size)], "large file.bin"));
        window.dispatchEvent(new ClipboardEvent("paste", { clipboardData }));
      });
      const answers = [];
      for (const size of sizes) answers.push(await paste(size));
      return answers;
    }`,
    [size, 101 * 1024 * 1024],
  );
  checks.add("a large file attaches on the own computer", own[0] === String(size), own[0]);
  checks.add("a file over the limit says so", /100 MB/u.test(own[1] ?? ""), own[1]?.slice(0, 200));
  const transfer = await client.call<{ uploaded: number[]; downloaded: number[]; failure: string }>(
    `async ({ id, size }) => {
      const uploaded = [];
      const downloaded = [];
      const agent = window.codebot.agent;
      await window.codebot.servers.select(id);
      const file = await new Promise((done, failed) => {
        const off = agent.onAttachmentImport((event) => {
          if (event.type === "progress") uploaded.push(event.sent);
          if (event.type === "completed") done(event.attachments[0]);
          if (event.type === "error") failed(new Error(event.message));
          if (event.type === "completed" || event.type === "error") off();
        });
        const clipboardData = new DataTransfer();
        clipboardData.items.add(new File([new Uint8Array(size)], "large file.bin"));
        window.dispatchEvent(new ClipboardEvent("paste", { clipboardData }));
      });
      const off = agent.onAttachmentDownload((event) => {
        downloaded.push(event.received);
        if (event.received > 0) void agent.stopAttachmentDownload(file.id, id);
      });
      const failure = await agent.openAttachment({ attachmentId: file.id, action: "open", size }, id).then(
        () => "",
        (error) => String(error?.message ?? error),
      );
      off();
      await window.codebot.servers.select("local");
      return { uploaded, downloaded, failure };
    }`,
    { id, size },
  );
  const parts = (steps: number[]) => steps.filter((step) => step > 0 && step < size).length;
  checks.add("an upload to the joined host shows its progress", parts(transfer.uploaded) > 0, transfer.uploaded);
  checks.add(
    "a download from the joined host shows its progress and stops",
    transfer.failure === "" && parts(transfer.downloaded) > 0 && !transfer.downloaded.includes(size),
    transfer,
  );
  const sweepResult = await client.call<Array<[string, string, string]>>(
    `async (serverId) => {
      const out = [];
      for (const group of ["hostAdmin", "host", "storage", "providerAdmin", "hostBorrow", "agent", "remoteDesktop", "instanceTransfer", "vault", "servers"]) {
        const api = window.codebot[group];
        if (!api) continue;
        for (const [name, fn] of Object.entries(api)) {
          if (typeof fn !== "function" || !/^(get|list|read|load|find|search)[A-Z]/.test(name)) continue;
          if (group === "servers" && /Invite|Presence$/.test(name) === false && name !== "list") continue;
          const answer = await Promise.race([
            Promise.resolve().then(() => fn(serverId)).then(() => "", (error) => String(error?.message ?? error)),
            new Promise((done) => setTimeout(() => done("timeout"), 20000)),
          ]);
          if (answer) out.push([group, name, String(answer).slice(0, 160)]);
        }
      }
      return out;
    }`,
    id,
  );
  const network = sweepResult.filter(([, , text]) =>
    /fetch failed|Could not connect|timeout|network|webrtc|ECONN|not connected/iu.test(text),
  );
  checks.add(
    "Server settings: no read of the Mac client fails because of the connection",
    network.length === 0,
    network.slice(0, 10),
  );
  // The screens of features that the Mac host does not serve yet (`routes.unserved.json`): each read must give the
  // text of the feature ("the server does not have it"), or data, and never a connection error.
  const screens = await client.call<Array<[string, string]>>(
    `async ({ serverId, probes }) => {
      const out = [];
      for (const [group, name] of probes) {
        const fn = window.codebot[group]?.[name];
        if (typeof fn !== "function") { out.push([group + "." + name, "no such function"]); continue; }
        const answer = await Promise.race([
          Promise.resolve().then(() => fn(serverId)).then(() => "ok", (error) => String(error?.message ?? error)),
          new Promise((done) => setTimeout(() => done("timeout"), 20000)),
        ]);
        out.push([group + "." + name, String(answer).replace(/^Error invoking remote method '[^']+': (Error: )?/, "").slice(0, 200)]);
      }
      return out;
    }`,
    { serverId: id, probes: UNSERVED_SCREENS },
  );
  for (const [name, text] of screens) say(`  screen read ${name}: ${text}`);
  const unclear = screens.filter(([, text]) =>
    /fetch failed|Could not connect|timeout|webrtc|ECONN|not connected|Route not found|does not know the request|Update CodeBot on both/iu.test(
      text,
    ),
  );
  checks.add(
    "a feature that the host does not serve says so, and not that the connection failed",
    unclear.length === 0,
    {
      unclear,
      screens,
    },
  );
  const state = await client.call<Array<{ id: string; state: string }>>(`async () => window.codebot.servers.list()`);
  checks.add(
    "the host stays online after all reads and refusals",
    state.find((item) => item.id === id)?.state === "online",
    state,
  );
  // A refused request is a clean error and never looks like a lost connection.
  const refusal = await client.call<string>(
    `async (id) => window.codebot.servers.removeMember("no-such-member", id).then(() => "", (error) => String(error?.message ?? error))`,
    id,
  );
  const after = await serverState();
  checks.add(
    "a failed request does not look like a lost connection",
    after === "online",
    `${refusal.slice(0, 100)}; ${after}`,
  );
  // `servers.login` on a WebRTC host uses the account and the open connection, not the stored `webrtc://` address.
  const login = await client.call<string>(
    `async (id) => window.codebot.servers.login({ serverId: id }).then(() => "", (error) => String(error?.message ?? error))`,
    id,
  );
  const afterLogin = await serverState();
  checks.add(
    "servers.login works on a joined WebRTC host and the host stays online",
    login === "" && afterLogin === "online",
    `${login.slice(0, 120)}; ${afterLogin}`,
  );
}

const serverState = async (): Promise<string> => {
  const client = world.client;
  if (!client) return "none";
  const list = await client.call<Array<{ kind: string; state: string }>>(`async () => window.codebot.servers.list()`);
  return list.find((item) => item.kind !== "local")?.state ?? "none";
};

const remoteId = async (): Promise<string> => {
  const list = await world.client?.call<Array<{ id: string; kind: string }>>(
    `async () => window.codebot.servers.list()`,
  );
  return list?.find((item) => item.kind !== "local")?.id ?? "";
};

async function readsWork(): Promise<boolean> {
  const client = world.client;
  if (!client) return true;
  const id = await remoteId();
  const failure = await client.call<string>(
    `async (id) => window.codebot.servers.listMembers(id).then(() => "", (error) => String(error?.message ?? error))`,
    id,
  );
  return failure === "";
}

/** After the host restart: the Mac client is online again and its reads work; the client restarts too. */
async function macClientAfterwards(): Promise<void> {
  const client = world.client;
  if (!client) return;
  await until("the Mac client is online again", serverState, (state) => state === "online", 150_000);
  checks.add(
    "the host restarted: the Mac client shows online and its reads work",
    await until("reads", readsWork, Boolean, 60_000).catch(() => false),
  );
  await client.quit();
  const again = await world.startClientApp();
  await world.signInApp(again, world.owner, false).catch(() => undefined);
  await until("the Mac client is online after its own restart", serverState, (state) => state === "online", 120_000);
  checks.add(
    "the Mac client restarts: the host is online and the reads work",
    await until("reads", readsWork, Boolean, 60_000).catch(() => false),
  );
  if (!long) return;
  // SIGSTOP stops the main process of the host, not the WebKit processes of its WebRTC page: the direct connection
  // stays up and only the answers stop. It is a host that hangs, not a computer that sleeps (ICE ends that one).
  // The client learns it from a check: "Try again" reads /v1/compatibility with a limit of 30 s.
  world.host.freeze(true);
  await sleep(3_000);
  const id = await remoteId();
  const started = Date.now();
  const retry = await again.call<string>(
    `async (id) => Promise.race([
      window.codebot.servers.retryConnection(id).then(() => "answered", (error) => String(error?.message ?? error)),
      new Promise((done) => setTimeout(() => done("no answer in 50 s"), 50000)),
    ])`,
    id,
  );
  const frozen = await serverState();
  checks.add(
    "the host does not answer: Try again on the Mac client shows that it is not online",
    frozen !== "online",
    `${frozen} after ${Date.now() - started} ms; ${retry.slice(0, 120)}`,
  );
  world.host.freeze(false);
  await until("online again after the freeze", serverState, (state) => state === "online", 150_000);
  checks.add("the host answers again: online and the reads work", await readsWork());
}

async function behaviour(): Promise<void> {
  const who = "Ada Owner";
  const page = world.page;
  await stays("one answer that cannot be read fails alone", who, async () => {
    await page.evaluate(() => {
      window.sc.spoil.answerOf = "/v1/channels";
    });
    const bad = await world.ask(who, "GET", "/v1/channels");
    checks.add("the request with the unreadable answer fails", !bad.ok, bad.error);
    return bad.reference ?? "";
  });
  await stays("an unknown event is left out", who, async () => {
    await page.evaluate(() => {
      window.sc.spoil.unknownEvents = 2;
    });
    await sendChat("an unknown event goes first");
    await sleep(1_000);
    return "";
  });
  await stays("an event that cannot be read is left out, the next one arrives", who, async () => {
    await page.evaluate((name) => {
      window.sc.spoil.brokenEvents = 1;
      window.sc.clear(name);
    }, who);
    await sendChat("a broken event");
    await sleep(1_000);
    await sendChat("the next event");
    await until(
      "an event",
      () => page.evaluate((name) => window.sc.events(name).length, who),
      (count) => count > 0,
      10_000,
    ).catch(() => 0);
    return "";
  });
  await stays("an empty answer fails alone", who, async () => {
    await page.evaluate(() => {
      window.sc.spoil.emptyOf = "/v1/agents";
    });
    const answer = await world.ask(who, "GET", "/v1/agents");
    checks.add(
      "an empty answer does not hang or crash the client",
      answer.status !== undefined || !answer.ok,
      JSON.stringify(answer).slice(0, 160),
    );
    return "";
  });
  await stays("an answer without a body fails alone", who, async () => {
    await page.evaluate(() => {
      window.sc.spoil.silentOf = "/v1/agents";
    });
    await world.ask(who, "GET", "/v1/agents");
    return "";
  });
  await stays("a very large answer arrives whole", who, async () => {
    const text = "x".repeat(30_000);
    for (let count = 0; count < 12; count += 1) await sendChat(`${count} ${text}`);
    const read = await world.ask(who, "POST", "/v1/channels/read", { channelId: "notes" });
    checks.add(
      "the large answer is read",
      read.status === 200,
      `${JSON.stringify(read.body ?? null).length} characters`,
    );
    return "";
  });
  await stays("60 requests at once all get an answer", who, async () => {
    const answers = await Promise.all(
      Array.from({ length: 60 }, (_, index) =>
        world.ask(who, "GET", index % 3 === 0 ? "/v1/agents" : index % 3 === 1 ? "/v1/channels" : "/v1/me"),
      ),
    );
    const bad = answers.filter((answer) => answer.status !== 200).length;
    checks.add("no request of the 60 is lost", bad === 0, `${bad} failed`);
    return "";
  });
  await stays("a slow answer (4 s) goes on", who, async () => {
    await page.evaluate(() => {
      window.sc.spoil.slowMs = 4_000;
    });
    const answer = await world.ask(who, "GET", "/v1/me");
    await page.evaluate(() => {
      window.sc.spoil.slowMs = 0;
    });
    checks.add("the slow answer arrives", answer.status === 200, answer.status);
    return "";
  });
  await world.online(who);
  await page.evaluate(() => {
    window.sc.spoil.slowMs = 6_000;
  });
  const cut = world.ask(who, "GET", "/v1/me");
  await sleep(500);
  await page.evaluate((name) => window.sc.disconnect(name), who);
  const cancelled = await cut;
  await page.evaluate(() => {
    window.sc.spoil.slowMs = 0;
  });
  checks.add(
    "a request that is cancelled by a disconnect ends with an error, not a hang",
    !cancelled.ok,
    cancelled.error,
  );
  const next = await world.online(who);
  checks.add("the connection after a cancelled request works", next.status === 200, next.status);
}

async function sendChat(text: string): Promise<void> {
  await world.ask("Ada Owner", "POST", "/v1/channels/commands", {
    type: "send",
    operationId: crypto.randomUUID(),
    channelId: "notes",
    text,
    recipientAgentId: null,
    replyToMessageId: null,
    attachmentDraftIds: [],
  });
}

async function resilience(): Promise<void> {
  const who = "Ada Owner";
  await stays("the network changes 3 times", who, async () => {
    for (let change = 0; change < 3; change += 1) {
      await world.page.evaluate((name) => window.sc.networkMoved(name), who);
      await sleep(2_500);
    }
    await sleep(6_000);
    return "";
  });
  await stays("Signal is away for 3 s", who, async () => {
    await world.stopSignalServer();
    await sleep(3_000);
    await world.startSignalServer();
    await sleep(8_000);
    return "";
  });
  await stays("the account service is away for 5 s while the connection works", who, async () => {
    await world.stopAccount();
    await sleep(5_000);
    await world.startAccount();
    await sleep(3_000);
    return "";
  });
  for (const seconds of secondsOf("SC_CLIENT_SLEEPS", long ? [2, 20, 120] : [2])) {
    await world.online(who);
    const before = (await world.states(who)).length;
    await world.page.evaluate((name) => window.sc.setActive(name, false), who);
    await world.sleepBrowser(seconds);
    const returned = Date.now();
    await world.page.evaluate((name) => window.sc.setActive(name, true), who);
    await world.online(who);
    const ms = Date.now() - returned;
    const drops = lost((await world.states(who)).slice(before));
    checks.add(
      `the client is away for ${seconds} s and comes back online`,
      ms < 15_000,
      `${ms} ms; ${drops.join(", ") || "no drop"}`,
    );
  }
  for (const seconds of secondsOf("SC_HOST_SLEEPS", long ? [2, 20, 120] : [2])) {
    await world.online(who);
    world.host.freeze(true);
    await sleep(seconds * 1_000);
    world.host.freeze(false);
    const started = Date.now();
    const answer = await until(
      `the host answers after ${seconds} s asleep`,
      async () => {
        const link = await world.connect(who);
        return link.ok ? world.ask(who, "GET", "/v1/me") : link;
      },
      (value) => value.status === 200,
      150_000,
    ).catch(() => null);
    const ms = Date.now() - started;
    checks.add(
      `the host sleeps ${seconds} s and wakes: the client works again`,
      answer !== null && ms < 60_000,
      `${ms} ms`,
    );
  }
  // The host restarts.
  await world.online(who);
  await world.host.quit();
  await sleep(2_000);
  const gone = await world.ask(who, "GET", "/v1/me");
  checks.add(
    "a stopped host gives a failed request, not a hang",
    !gone.ok || gone.status !== 200,
    JSON.stringify(gone).slice(0, 120),
  );
  await world.startHostApp();
  await world.host.call(
    `async ({ email, password }) => window.codebot.auth.passwordSignIn({ email, password, name: "Ada Owner", createAccount: false })`,
    { email: world.owner.email, password: "server-connection-password-1" },
  );
  await world.host.call(`async () => { await window.codebot.host.start(); return true; }`).catch(() => undefined);
  const back = await until(
    "the client works after the host restart",
    () => world.online(who),
    (value) => value.status === 200,
    150_000,
  ).catch(() => null);
  checks.add(
    "the host restarts: the client comes back by itself",
    back !== null,
    back === null ? await lastSteps(who) : undefined,
  );
}

async function manyClients(): Promise<void> {
  const [owner, admin] = ["Ada Owner", "Ann Admin"];
  await world.online(owner);
  await world.online(admin);
  const [one, two] = await Promise.all([world.ask(owner, "GET", "/v1/me"), world.ask(admin, "GET", "/v1/me")]);
  checks.add("two clients on one host both work", one.status === 200 && two.status === 200);
  await world.addPeer("Ada second computer");
  await world.newDevice("Ada second computer", world.owner);
  const second = await world.online("Ada second computer");
  const again = await world.ask(owner, "GET", "/v1/me");
  checks.add(
    "the same account on two computers: both work",
    second.status === 200 && again.status === 200,
    JSON.stringify({ second, again, states: await world.states(owner) }),
  );
  await world.connect(owner);
  const twice = await world.ask(owner, "GET", "/v1/me");
  checks.add("the same client connects twice and still works", twice.status === 200, twice.status);
}

/** The agent of a turn that another person started asks the host for the rights of this person: the host goes on. */
async function agentOfAnotherPerson(): Promise<void> {
  const who = "Ann Admin";
  const folder = join(world.runDir, "agent-calls");
  mkdirSync(folder, { recursive: true });
  const newAgent = (name: string) =>
    world.host.call<string>(
      `async (name) => {
        await window.codebot.agent.createAgent({ name, description: "Test", avatarSeed: crypto.randomUUID(), avatarHue: null, avatarColor: null, initialMessage: "hello", provider: "codex" }, "local");
        return (await window.codebot.agent.listAgents("local")).find((agent) => agent.name === name)?.id ?? "";
      }`,
      name,
    );
  const helper = await newAgent("Helper");
  const writer = await newAgent("Writer");
  await world.online(who);
  const sent = await world.ask(who, "POST", `/v1/agents/${helper}/messages`, {
    text: `[serve dir=${folder}]`,
    attachmentDraftIds: [],
    replyToMessageId: null,
  });
  checks.add("another person asks an agent of the host", sent.status === 202, sent);
  let calls = 0;
  const step = (value: TeamProtocolV2Json) => {
    calls += 1;
    const file = join(folder, `${calls}.json`);
    writeFileSync(`${file}.tmp`, JSON.stringify(value));
    renameSync(`${file}.tmp`, file);
    return join(folder, `${calls}.out.json`);
  };
  const tool = async (name: string, args: TeamProtocolV2Json): Promise<string> => {
    const answer = step({ namespace: "codebot", tool: name, args });
    return until(`the answer of ${name}`, async () => existsSync(answer), Boolean, 45_000)
      .then(() => readFileSync(answer, "utf8"))
      .catch((error) => String(error));
  };
  const listed = await tool("list_agents", {});
  checks.add("the agent sees the other agents that this person may use", listed.includes(writer), listed.slice(0, 300));
  const told = await tool("send_message", { recipientAgentIds: [writer], text: "Plan the day.", expectsReply: false });
  checks.add("the agent writes to another agent", told.includes('"success":true'), told.slice(0, 300));
  step({ end: "Done." });
  const answers = await Promise.all(
    ["Ada Owner", who, "Max Member"].map((name) => world.ask(name, "GET", "/v1/agents")),
  );
  checks.add(
    "the host goes on for everybody",
    answers.every((answer) => answer.status === 200),
    answers.map((answer) => answer.status ?? answer.error),
  );
}

/** The window of the owner is open while a person takes an invitation: the dialog of a new chat offers this person. */
async function newPersonInTheDialog(): Promise<void> {
  await world.addMember("Zoe New", "zoe@example.com", "member");
  const offered = await world.host.call<{ text: string; members: boolean }>(
    `async () => {
      const later = (ms) => new Promise((resolve) => setTimeout(resolve, ms));
      const press = async (label) => {
        for (let tries = 0; tries < 40; tries += 1, await later(250)) {
          const all = [...document.querySelectorAll("button, [role=menuitem]")];
          const found = all.find((item) => (item.getAttribute("aria-label") ?? item.textContent).trim().startsWith(label));
          if (!found) continue;
          for (const type of ["pointerdown", "pointerup"])
            found.dispatchEvent(new PointerEvent(type, { bubbles: true, button: 0, pointerType: "mouse" }));
          found.click();
          return;
        }
        throw new Error("no button " + label);
      };
      const dialog = () => document.querySelector("[role=dialog]")?.innerText ?? "";
      const names = ["Ann Admin", "Max Member", "Zoe New"];
      const members = (text) => names.every((name) => text.split(name).length === 2) && !text.includes("zoe@example.com ·");
      await press("New agent, group chat or folder");
      await press("New group chat");
      for (let tries = 0; tries < 20 && !members(dialog()); tries += 1) await later(250);
      const text = dialog();
      await press("Close");
      return { text, members: members(text) };
    }`,
  );
  checks.add("a person who joined now is a member in the dialog of a new group chat", offered.members, offered.text);
}

/** The window of the owner hears the work and the question of an agent in a group chat with another person. */
async function agentInAChatOfPeople(): Promise<void> {
  await newPersonInTheDialog();
  const seen = await world.host.call<{
    listed: string[] | string;
    people: number;
    events: string[];
    command: string;
    answered: boolean;
  }>(
    `async () => {
      const { agent: api, host, servers } = window.codebot;
      const later = (ms) => new Promise((resolve) => setTimeout(resolve, ms));
      const wait = async (ready, ms) => {
        for (const end = Date.now() + ms; Date.now() < end; await later(300)) if (await ready()) return true;
        return false;
      };
      await api.createAgent({ name: "Guide", description: "Test", avatarSeed: crypto.randomUUID(), avatarHue: null, avatarColor: null, initialMessage: "hello", provider: "codex" }, "local");
      const agentId = (await api.listAgents("local")).find((agent) => agent.name === "Guide")?.id ?? "";
      await wait(async () => (await api.readConversation(agentId, "local")).messages.some((item) => item.text.includes("E2E reply")), 40000);
      await api.updateAgent({ agentId, access: "workspace" }, "local");
      const listed = await servers.listPeople("local").then((people) => people.map((person) => person.name), String);
      const people = (await host.listMembers()).filter((member) => ["ada@example.com", "max@example.com"].includes(member.email)).map(({ id }) => ({ memberId: id }));
      await api.channelCommand({ type: "save", operationId: crypto.randomUUID(), channelId: "tour", draft: { name: "Tour", title: "", instructions: "", members: [{ agentId }], leadAgentId: agentId, people, talk: "agents" } }, "local");
      const events = new Set();
      const asked = [];
      const stop = api.onScopedEvent(({ serverId, event }) => {
        if (serverId !== "local") return;
        events.add(event.type);
        if (event.type === "approval" && event.approval.agentId === agentId) asked.push(event.approval.requestId);
      });
      await api.channelCommand({ type: "send", operationId: crypto.randomUUID(), channelId: "tour", text: "@Guide [ask kind=command] clean the build", recipientAgentId: agentId, replyToMessageId: null, attachmentDraftIds: [] }, "local");
      await wait(async () => asked.length > 0, 30000);
      const requestId = asked[0] ?? "";
      const approval = requestId === "" ? null : await api.readPendingApproval({ agentId, requestId }, "local");
      if (requestId !== "") await api.respondToApproval({ requestId, decision: "accept" }, "local");
      const answered = requestId !== "" && (await wait(async () => JSON.stringify((await api.readChannel({ channelId: "tour" }, "local")).messages).includes("E2E asked"), 30000));
      stop();
      return { listed, people: people.length, events: [...events], command: approval?.command ?? "", answered };
    }`,
  );
  checks.add("a group chat can take the members of this server", seen.listed.includes("Max Member"), seen.listed);
  checks.add("the chat has the owner and another person", seen.people === 2, seen);
  checks.add("the owner gets the question of the agent in the chat", seen.command === "rm -rf build", seen);
  checks.add("the owner sees the agent write in the chat", seen.events.includes("conversation-delta"), seen);
  checks.add("the agent goes on after the answer of the owner", seen.answered, seen);
}

async function removal(): Promise<void> {
  const member = "Max Member";
  const other = "Ann Admin";
  await world.online(member);
  await world.online(other);
  const people = await world.api(`/v2/remote/hosts/${world.hostId}/members`, world.owner.token);
  const list = isDynamicRecord(people.body) && Array.isArray(people.body.members) ? people.body.members : [];
  const entry = list.find((item) => isDynamicRecord(item) && item.email === "max@example.com");
  const id = isDynamicRecord(entry) && typeof entry.membershipId === "string" ? entry.membershipId : "";
  const gone = await api(world.service.origin, `/v2/remote/hosts/${world.hostId}/members/${id}`, {
    method: "DELETE",
    token: world.owner.token,
  });
  checks.add("the owner removes a member during a connection", gone.status === 204 || gone.status === 200, gone.status);
  const refused = await until(
    "the removed member is refused",
    () => world.ask(member, "GET", "/v1/agents"),
    (answer) => !answer.ok || (answer.status ?? 0) >= 400,
    60_000,
  ).catch(() => null);
  checks.add("the removed member can no longer read", refused !== null, JSON.stringify(refused).slice(0, 160));
  const before = await world.states(other);
  const revoked = before.some((state) => state.includes("session_revoked"));
  const started = Date.now();
  const still = await until(
    "another client works again",
    () => world.online(other),
    (answer) => answer.status === 200,
    60_000,
  ).catch(() => null);
  checks.add(
    "another client keeps working or comes back at once after a removal",
    still !== null,
    `${revoked ? "its session was revoked, " : ""}${Date.now() - started} ms; ${before.slice(-3).join(", ")}`,
  );
  // The removal raises the auth epoch of the host, so Signal ends the session of each person of the host. A person who
  // stays a member must come back without an action: the web client does, and the Mac client must do it too.
  if (!world.client) return;
  const seen: string[] = [];
  const macBack = await until(
    "the Mac client is online after the removal of another member",
    async () => {
      const state = await serverState();
      if (seen.at(-1) !== state) seen.push(state);
      return state;
    },
    (state) => state === "online",
    90_000,
  ).catch(() => null);
  checks.add(
    "the Mac client of a person who stays a member is online again by itself after a removal",
    macBack !== null && (await readsWork()),
    seen,
  );
}

/** The connections of an account end with its sign-out, and the next sign-in brings them back. */
async function signOutAndIn(): Promise<void> {
  const client = world.client;
  if (!client) return;
  await until("the Mac client is online before the sign-out", serverState, (state) => state === "online", 90_000);
  await client.call(`async () => { await window.codebot.auth.logout(); return true; }`);
  const left = await until("the host is offline after the sign-out", serverState, (state) => state !== "online", 20_000)
    .then((state) => state)
    .catch(() => "online");
  checks.add(
    "after a sign-out the Mac client has no connection to the host",
    left !== "online" && !(await readsWork()),
    left,
  );
  await world.signInApp(client, world.owner, false);
  const back = await until("the host is online", serverState, (state) => state === "online", 60_000).catch(() => null);
  checks.add(
    "after the next sign-in the Mac client is online again and its reads work",
    back !== null && (await until("reads", readsWork, Boolean, 30_000).catch(() => false)),
    back,
  );
}

/** The agent service of the host stands still (it reads a pipe that nobody writes): the other computers hear it. */
async function agentsThatStandStill(): Promise<void> {
  const who = "Ann Admin";
  await world.online(who);
  const select = `async (id) => { await window.codebot.servers.select(id); return true; }`;
  await world.client?.call(select, await remoteId());
  const release = world.standStill(join(world.host.dir, "user-data"));
  void world.host
    .call(
      `async () => window.codebot.agent.createAgent({ name: "Still", description: "Test", avatarSeed: "still", avatarHue: null, avatarColor: null, initialMessage: "hello", provider: "claude", model: "claude-haiku-5-5" }, "local")`,
    )
    .catch(() => undefined);
  const silent = await world.readsAgents(who, NO_ANSWER, 60_000);
  checks.add("the agents of the host stand still", silent.ok, silent.last);
  const refused = await world.readsAgents(who, "Restart CodeBot", 180_000);
  checks.add("the other computers get a refusal at once that names the restart", refused.ok, refused.last);
  const people = await world.ask(who, "GET", "/v1/team/members");
  checks.add("the people of the host still load", people.status === 200, people.status);
  if (world.client) {
    const seen = await until(
      "the Mac client says it",
      () => world.client?.call<string>(`async () => document.body.innerText`) ?? Promise.resolve(""),
      (text) => text.includes("do not answer now"),
      60_000,
    ).catch(() => "");
    await world.client
      .call(`async () => window.__TAURI__.core.invoke("shell_test_snapshot", { name: "still-agents" })`)
      .catch(() => undefined);
    checks.add("the Mac client says that the agents do not answer", seen !== "");
    const notes = await world.client.call<string[]>(
      `async () => [...document.querySelectorAll("[data-sonner-toast]")].map((item) => item.innerText.trim())`,
    );
    checks.add("the Mac client shows each message one time", new Set(notes).size === notes.length, notes);
  }
  release();
  const back = await world.readsAgents(who, "", 120_000);
  checks.add("the agents answer again, and so does the host", back.ok, back.last);
}

/** The owner removes this computer from the account: it says so and stays off until somebody publishes it again. */
async function removedFromTheAccount(): Promise<void> {
  const status = () =>
    world.host.call<{ phase: string; message: string | null }>(`async () => window.codebot.host.getStatus()`);
  const listed = async () =>
    JSON.stringify((await world.api("/v2/remote/hosts", world.owner.token)).body).includes(world.hostId);
  await world.online("Ada Owner");
  const gone = await api(world.service.origin, `/v2/remote/hosts/${world.hostId}/`, {
    method: "DELETE",
    token: world.owner.token,
  });
  checks.add("the owner removes the computer from the account", gone.status === 204, gone.status);
  const started = Date.now();
  const off = await until("the computer is off", status, (state) => state.phase === "idle", 120_000).catch(status);
  checks.add(
    "the removed computer is not published any more and says why",
    off.phase === "idle" && (off.message ?? "").includes("was removed from your account"),
    `${Date.now() - started} ms; ${JSON.stringify(off).slice(0, 300)}`,
  );
  await sleep(30_000);
  checks.add("it does not publish itself again", !(await listed()) && (await status()).phase === "idle");
  await world.host.call(`async () => { await window.codebot.host.start(); return true; }`);
  const back = await until("the computer is online", status, (state) => state.phase === "online", 60_000).catch(status);
  const answer = await world.connect("Ada Owner").then(
    () => world.ask("Ada Owner", "GET", "/v1/agents"),
    (error) => ({ status: 0, error: String(error) }),
  );
  checks.add("a new publication brings it back", (await listed()) && answer.status === 200, { back, answer });
}

async function soak(): Promise<void> {
  const who = "Ada Owner";
  await world.online(who);
  const before = (await world.states(who)).length;
  const end = Date.now() + soakMinutes * 60_000;
  const half = Date.now() + (soakMinutes * 60_000) / 2;
  let asked = 0;
  let failed = 0;
  while (Date.now() < end) {
    const busy = Date.now() > half;
    await sleep(busy ? 2_000 : 60_000);
    if (!busy) continue;
    const answer = await (asked % 5 === 0
      ? sendChat(`traffic ${asked}`).then(() => ({ status: 200 }))
      : world.ask(who, "GET", "/v1/agents"));
    asked += 1;
    if (answer.status !== 200) failed += 1;
  }
  const last = await world.ask(who, "GET", "/v1/channels");
  const drops = lost((await world.states(who)).slice(before));
  checks.add(
    `${soakMinutes} minutes, half idle and half with traffic, without a drop`,
    drops.length === 0 && failed === 0 && last.status === 200,
    `${asked} requests, ${failed} failed; ${drops.join(", ") || "no drop"}`,
  );
}

let passed = false;
try {
  await waitForTurn(1);
  await setup();
  const scenarios: Array<[string, string, () => Promise<void>]> = [
    ["sweep", "connect and read routes", connectAndSweep],
    ["settings", "the Mac client and Server settings", settingsOfTheClientApp],
    ["behaviour", "behaviour of answers and events", behaviour],
    ["many", "many clients", manyClients],
    ["agents", "an agent that another person asked", agentOfAnotherPerson],
    ["chat", "an agent in a group chat of people", agentInAChatOfPeople],
    ["resilience", "the network, Signal, account service and host", resilience],
    ["afterwards", "the Mac client after the host restart", macClientAfterwards],
    ["standstill", "agents that stand still", agentsThatStandStill],
    ["removal", "removal of a member", removal],
    ["account", "sign-out and sign-in of the Mac client", signOutAndIn],
    ["gone", "the computer is removed from the account", removedFromTheAccount],
  ];
  if (long) scenarios.push(["soak", "soak", soak]);
  for (const [key, name, run] of scenarios)
    if (only.length === 0 || only.includes(key)) await checks.scenario(name, run);
  for (const bug of knownBugs) say(`KNOWN BUG (not counted): ${bug}`);
  passed = await checks.writeReport(OUT);
} catch (error) {
  say(`ERROR ${error instanceof Error ? (error.stack ?? error.message) : String(error)}`);
} finally {
  await world.stop();
}
say(`RESULT: ${passed ? "PASS" : "FAIL"}`);
process.exit(passed ? 0 : 1);

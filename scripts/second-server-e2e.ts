// A second server on one computer, reached from the other computers: the owner's laptop, an invited member, after a
// standstill of its agents and after a restart of the app. The server is one more process of the app, so the test takes
// both places for hidden copies.
//
//   bun scripts/second-server-e2e.ts
//
// Environment: as `server-connection-e2e.ts`.
import { readdirSync } from "node:fs";
import { join } from "node:path";
import { isDynamicRecord } from "@codebot/contracts/runtime-values";
import { Checks, textField } from "./account-e2e-support";
import { say } from "./chat-e2e-support";
import { until, World, waitForTurn } from "./server-connection-e2e/world";

const NAME = "Second studio";
const LAPTOP = "Ada on her laptop";
const PHONE = "Ada on her phone";
const MEMBER = "Max Member";

const checks = new Checks();
const world = new World({ noClientApp: true });

interface AccountHost {
  hostId: string;
  devicePublicKey: string;
  name: string;
}

async function hosts(): Promise<AccountHost[]> {
  const answer = await world.api("/v2/remote/hosts", world.owner.token);
  const items = isDynamicRecord(answer.body) && Array.isArray(answer.body.hosts) ? answer.body.hosts : [];
  return items.filter(isDynamicRecord).map((item) => ({
    hostId: textField(item, "hostId"),
    devicePublicKey: textField(item, "devicePublicKey"),
    name: textField(item, "name"),
  }));
}

const secondHost = () =>
  until(
    `the account lists ${NAME}`,
    async () => (await hosts()).find((host) => host.name === NAME) ?? null,
    (host) => host !== null,
    60_000,
  );

const newAgent = (name: string, server: string) =>
  world.host.call<{ id: string }>(
    `async ({ name, server }) => window.codebot.agent.createAgent({ name, description: "Test", avatarSeed: "studio", avatarHue: null, avatarColor: null, initialMessage: "hello", provider: "claude", model: "claude-haiku-5-5" }, server)`,
    { name, server },
  );

let passed = false;
try {
  await waitForTurn(1);
  await world.start();
  await world.startHost();
  await world.startPage();
  for (const name of [LAPTOP, PHONE, MEMBER]) await world.addPeer(name);
  const app = world.host;
  const server = await world.secondServer(app, NAME);
  const agent = await newAgent("Studio helper", server);
  checks.add("the second server has its own agent", Boolean(agent.id), agent);

  const listed = await secondHost();
  if (!listed) throw new Error("The account does not list the second server.");
  const target = { hostId: listed.hostId, hostKey: listed.devicePublicKey.replaceAll("\\n", "\n") };
  await world.newDevice(LAPTOP, world.owner);
  world.targets.set(LAPTOP, target);
  const reached = await world.readsAgents(LAPTOP, "", 60_000);
  checks.add("another computer of the owner reaches the second server", reached.ok, reached.last);
  const list = await world.ask(LAPTOP, "GET", "/v1/agents");
  checks.add(
    "it sees the agent of that server",
    JSON.stringify(list.body ?? "").includes("Studio helper"),
    list.status,
  );

  const person = await world.signUp(MEMBER, "max@example.com");
  const invite = await world.api(`/v2/remote/hosts/${target.hostId}/invites`, world.owner.token, {
    role: "member",
    permanent: false,
  });
  const accepted = await world.api("/v2/remote/invites/accept", person.token, {
    token: textField(invite.body, "token"),
  });
  world.targets.set(MEMBER, target);
  const member = await world.readsAgents(MEMBER, "", 60_000);
  checks.add("an invited member reaches the second server", accepted.status < 300 && member.ok, member.last);

  await world.newDevice(PHONE, world.owner);
  const main = await world.readsAgents(PHONE, "", 60_000);
  checks.add("the first server of the computer is still reachable", main.ok, main.last);

  if (reached.ok) {
    const folder = join(app.dir, "user-data", "local-servers");
    const release = world.standStill(join(folder, readdirSync(folder)[0] ?? ""));
    void newAgent("Still", server).catch(() => undefined);
    const refused = await world.readsAgents(LAPTOP, "Restart CodeBot", 180_000);
    checks.add("while its agents stand still, others get a refusal at once", refused.ok, refused.last);
    const other = await world.readsAgents(PHONE, "", 60_000);
    checks.add("the first server still answers then", other.ok, other.last);
    release();
    const back = await world.readsAgents(LAPTOP, "", 120_000);
    checks.add("it answers again after the standstill", back.ok, back.last);
  }

  await app.quit();
  await world.startHostApp();
  await until(
    `${NAME} is online after the restart`,
    () => world.host.call<Array<{ id: string; state: string }>>(`async () => window.codebot.servers.list()`),
    (servers) => servers.some((item) => item.id === server && item.state === "online"),
    90_000,
  );
  const again = await world.readsAgents(LAPTOP, "", 90_000);
  checks.add("after a restart of the app the second server is reachable again", again.ok, again.last);
  passed = await checks.writeReport("second-server");
} catch (error) {
  say(`ERROR ${error instanceof Error ? (error.stack ?? error.message) : String(error)}`);
} finally {
  await world.stop();
}
say(`RESULT: ${passed ? "PASS" : "FAIL"}`);
process.exit(passed ? 0 : 1);

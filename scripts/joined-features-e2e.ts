import { execFileSync } from "node:child_process";
import { randomBytes } from "node:crypto";
import { existsSync, mkdirSync, readdirSync, readFileSync, writeFileSync } from "node:fs";
import { delimiter, join } from "node:path";
import { type DynamicRecord, isDynamicRecord } from "@codebot/contracts/runtime-values";
import { strToU8, zipSync } from "fflate";
import { Checks } from "./account-e2e-support";
import { say, until } from "./chat-e2e-support";
import { NETWORK_STEPS } from "./joined-features-e2e/more-steps";
import { type Answer, features, pageErrors, runStep, watchPage } from "./joined-features-e2e/run";
import { STEPS } from "./joined-features-e2e/steps";
import { type AppHandle, World, waitForTurn } from "./server-connection-e2e/world";

const NOT_ON_A_JOINED_COMPUTER: Record<string, RegExp> = {
  "chat: goal": /Goals are available only/u,
  "work: helpers in the background": /Remote server not found/u,
  "work: an idea for a new agent": /Route not found/u,
  "group chat: typing": /You are not in this chat/u,
  "files: saved points": /cannot show the files of a server/u,
  "settings: voice model": /not supported by this connection/u,
  "computer: warnings about its load": /not supported by this connection/u,
  "computer: app version": /not supported by this connection/u,
  "computer: the vault starts again": /can be read, so it was not reset/u,
};
const { "settings: voice model": _voiceModel, ...NOT_ON_A_SECOND_SERVER } = NOT_ON_A_JOINED_COMPUTER;
const SAVED_FILES = ["attachments.zip", "team plan.md", "plan 2.txt", "Long letters.codebot-workflow.json"];
const ONLY_ON_A_JOINED_COMPUTER: Record<string, RegExp> = {
  "transfer: an agent goes to the other computer and comes back": /the servers are the same/u,
  "group chat: typing": /You are not in this chat/u,
  "group chat: folders": /not available on the host computer/u,
  "folders: browse and make a folder": /not available on the host computer/u,
  "settings: state of the app version": /not supported by this connection/u,
  "provider: accounts": /not supported by this connection/u,
  "provider: usage of the accounts": /not supported by this connection/u,
  "provider: default": /not supported by this connection/u,
  "provider: on and off": /not supported by this connection/u,
  "computer: the order of the accounts": /not supported by this connection/u,
  "computer: app version": /not supported by this connection/u,
};

const checks = new Checks();
const { JF_CLIENT_SHELL: clientShell, JF_HOST_SHELL: hostShell } = process.env;
const world: World = new World({
  ...(clientShell ? { clientShell } : {}),
  ...(hostShell ? { hostShell } : {}),
  appEnvironment: (name) => ({
    CODEBOT_SHELL_TEST_OPEN_PATHS: [
      join(world.runDir, name, "workspace", "Tools"),
      join(world.runDir, name, "agents.zip"),
    ].join(delimiter),
    CODEBOT_SHELL_TEST_SAVE_DIR: join(world.runDir, name, "saved"),
  }),
});
const ownOnly = process.env.JF_OWN_ONLY === "1";
const joinedOnly = process.env.JF_JOINED_ONLY === "1";
const second = process.env.JF_SECOND === "1";
const showValues = process.env.JF_SHOW === "1";
const only = (process.env.JF_ONLY ?? "").split(",").filter(Boolean);
const LAST_STEPS = 2;
const allSteps = process.env.JF_NETWORK === "1" ? STEPS.toSpliced(-LAST_STEPS, 0, ...NETWORK_STEPS) : STEPS;
const wanted = allSteps.filter(([name]) => only.length === 0 || only.some((part) => name.startsWith(part)));

function differences(own: unknown, joined: unknown, path = ""): string[] {
  if (own === null || joined === null)
    return own === joined ? [] : [`${path}: ${own === null ? "only joined" : "only own"}`];
  if (Array.isArray(own) && Array.isArray(joined))
    return own.length > 0 && joined.length > 0 ? differences(own[0], joined[0], `${path}[]`) : [];
  if (isDynamicRecord(own) && isDynamicRecord(joined)) return fieldDifferences(own, joined, path);
  return own === joined ? [] : [`${path}: another type`];
}

function fieldDifferences(own: DynamicRecord, joined: DynamicRecord, path: string): string[] {
  const names = [...new Set([...Object.keys(own), ...Object.keys(joined)])];
  return names.flatMap((name) => {
    const at = path ? `${path}.${name}` : name;
    if (!(name in joined)) return [`${at}: only own`];
    if (!(name in own)) return [`${at}: only joined`];
    return differences(own[name], joined[name], at);
  });
}

async function checkPage(app: AppHandle, where: string): Promise<void> {
  const errors = await pageErrors(app);
  const counts = new Map<string, number>();
  for (const error of errors) counts.set(error, (counts.get(error) ?? 0) + 1);
  checks.add(
    `${where}: the page takes each event and answer`,
    errors.length === 0,
    [...counts].map(([error, count]) => `${count} x ${error}`).slice(0, 20),
  );
}

async function runAll(app: AppHandle, server: string, label: string, home = ""): Promise<Map<string, Answer>> {
  await watchPage(app);
  const answers = new Map<string, Answer>();
  for (const [name, step] of wanted) {
    const answer = await runStep(app, step, server, home);
    answers.set(name, answer);
    say(
      `  ${label} ${answer.ok ? "ok  " : "FAIL"} ${name} (${answer.ms} ms)${answer.ok ? "" : `: ${answer.text.slice(0, 400)}`}`,
    );
    if (showValues) say(`    ${answer.value}`);
  }
  return answers;
}

function addResults(where: string, answers: Map<string, Answer>, gaps: Record<string, RegExp>): void {
  for (const [name, answer] of answers) {
    const gap = gaps[name];
    const good = gap ? !answer.ok && gap.test(answer.text) : answer.ok;
    checks.add(`${where}: ${name}`, good, answer.text || undefined);
  }
}

/** An export with a file that is larger than one part of an upload. */
function exportOfAnotherApp(): Uint8Array {
  const schedule = { kind: "custom", expression: "0 9 * * *" };
  const robin = {
    key: "robin",
    name: "Robin",
    title: "Gardener",
    description: "Knows plants.",
    skills: ["agents/robin/skills/plants"],
    files: "agents/robin/files",
    routines: [{ name: "Water", instruction: "Water the plants.", active: false, timezone: "UTC", schedule }],
    memories: ["Likes roses."],
  };
  const garden = { key: "garden", name: "Garden", title: "", instructions: "", members: ["robin"], lead: "robin" };
  const source = { app: "grok-bot", exportedAt: "2026-12-01T10:00:00.000Z" };
  const manifest = { format: "codebot-agent-import", version: 1, source, agents: [robin], channels: [garden] };
  const skill = "---\nname: Plants\ndescription: Names of plants.\n---\nName the plant.\n";
  return zipSync({
    "codebot-import.json": strToU8(JSON.stringify(manifest)),
    "agents/robin/skills/plants/SKILL.md": strToU8(skill),
    "agents/robin/files/notes.txt": strToU8("roses"),
    "agents/robin/files/plants.bin": randomBytes(9 * 1024 * 1024),
  });
}

function makeFiles(app: AppHandle, home: string, workspaces = "CodeBot"): void {
  const tools = join(home, "Tools");
  const shared = join(app.dir, "home", workspaces, "Shared");
  for (const folder of [tools, shared, join(app.dir, "saved")]) mkdirSync(folder, { recursive: true });
  writeFileSync(join(shared, "team plan.md"), "The plan of the team");
  writeFileSync(join(app.dir, "agents.zip"), exportOfAnotherApp());
  const hermes = join(app.dir, "home", ".hermes");
  mkdirSync(hermes, { recursive: true });
  writeFileSync(join(hermes, "SOUL.md"), "You answer in short sentences.");
  const env = { ...process.env, GIT_CONFIG_GLOBAL: "/dev/null", GIT_CONFIG_NOSYSTEM: "1" };
  const person = ["-c", "user.name=Test", "-c", "user.email=test@example.invalid"];
  const git = (...parts: string[]) => execFileSync("git", [...person, ...parts], { cwd: tools, env });
  writeFileSync(join(tools, "notes.txt"), "first\n");
  git("init", "--quiet", "--initial-branch=main");
  git("add", "notes.txt");
  git("commit", "--quiet", "--no-gpg-sign", "--message", "First notes");
  writeFileSync(join(tools, "notes.txt"), "second\n");
}

function checkSavedFiles(app: AppHandle, place: string): void {
  if (!wanted.some(([name]) => name === "shared: open and save the files of a message")) return;
  const folder = join(app.dir, "saved");
  const saved = readdirSync(folder);
  for (const name of SAVED_FILES)
    checks.add(`${place}: the file ${name} is saved on the computer of the person`, saved.includes(name), saved);
  const inside = execFileSync("unzip", ["-Z1", join(folder, "attachments.zip")], { encoding: "utf8" });
  const pictures = ["one", "two", "three"].map((name) => `${name} on ${place}.png`);
  checks.add(
    `${place}: the archive has the three pictures of the message`,
    pictures.every((name) => inside.includes(name)),
    inside,
  );
}

async function joinHost(app: AppHandle): Promise<string> {
  await world.startHost();
  makeFiles(world.host, join(world.host.dir, "home"));
  const servers = await until(
    "the client app lists the host",
    () => app.call<Array<{ id: string; kind: string; state: string }>>(`async () => window.codebot.servers.list()`),
    (items) => items.some((item) => item.kind !== "local" && item.state === "online"),
  );
  return servers.find((item) => item.kind !== "local")?.id ?? "";
}

/** It has a name of its own, not the one of the server in the account. */
async function folderOfSecondServer(app: AppHandle): Promise<string> {
  const servers = join(app.dir, "home", "CodeBot", "Servers");
  const [name = ""] = await until(
    "the folder of the second server",
    async () => (existsSync(servers) ? readdirSync(servers) : []),
    (names) => names.length > 0,
  );
  return join("CodeBot", "Servers", name);
}

let passed = false;
try {
  await waitForTurn(1);
  await world.start();
  const client = await world.startClientApp();
  await world.signInApp(client, world.owner, false);
  await features(client, "local");
  const home = join(client.dir, "workspace");
  mkdirSync(join(home, "Plans"), { recursive: true });
  makeFiles(client, home);
  const own = joinedOnly ? new Map<string, Answer>() : await runAll(client, "local", "own   ", home);
  addResults("own computer", own, ONLY_ON_A_JOINED_COMPUTER);
  if (!joinedOnly) {
    await checkPage(client, "own computer");
    checkSavedFiles(client, "own");
  }
  if (!ownOnly) {
    const server = second ? await world.secondServer(client, "Second studio") : await joinHost(client);
    if (second) makeFiles(client, join(client.dir, "home"), await folderOfSecondServer(client));
    await client.call(`async (id) => { await window.codebot.servers.select(id); return true; }`, server);
    await features(client, server);
    const joined = await runAll(client, server, "joined");
    addResults("joined computer", joined, second ? NOT_ON_A_SECOND_SERVER : NOT_ON_A_JOINED_COMPUTER);
    await checkPage(client, "joined computer");
    checkSavedFiles(client, "joined");
    for (const [name, answer] of joined) {
      const before = own.get(name);
      const other = answer.ok && before?.ok ? differences(before.shape, answer.shape) : [];
      if (other.length > 0) say(`  differs: ${name}: ${other.slice(0, 12).join("; ")}`);
    }
  }
  for (const app of ownOnly || second ? [client] : [client, world.host]) {
    const lines = readFileSync(app.log, "utf8").split("\n");
    const faults = lines.filter((line) => /panicked at|is not valid\. It is left out|has a wrong shape/u.test(line));
    checks.add(
      `no crash, refused event or refused answer in the log of ${app.dir.split("/").at(-1)}`,
      faults.length === 0,
      faults.slice(0, 5),
    );
    writeFileSync(join(app.dir, "warnings.txt"), lines.filter((line) => /WARN|ERROR/u.test(line)).join("\n"));
  }
  passed = await checks.writeReport("joined-features");
} catch (error) {
  say(`ERROR ${error instanceof Error ? (error.stack ?? error.message) : String(error)}`);
} finally {
  await world.stop();
}
say(`RESULT: ${passed ? "PASS" : "FAIL"}`);
process.exit(passed ? 0 : 1);

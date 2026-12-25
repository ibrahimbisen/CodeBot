import { existsSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { mkdtemp } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { Checks } from "./account-e2e-support";
import { endApp, say, sleep, startOwner, until } from "./chat-e2e-support";
import { waitForTurn } from "./server-connection-e2e/world";

const REPLY = "E2E claude reply:";
const STOPPED = "this background work stopped";
const NOTE = "<codebot_lost_background_work>";
const IDLE_ONLY = process.env.CODEBOT_E2E_IDLE === "1";
const IDLE_MINUTES = 15;
const MINUTE = 60_000;

interface Message {
  id: string;
  author: string;
  text: string;
  status: string;
}
interface Chat {
  activeTurnId: string | null;
  messages: Message[];
}
interface Prompt {
  pid: number;
  session: string;
  configDir: string;
  cwd: string;
  prompt: string;
}
interface Line {
  pid: number;
  helper?: string;
  title?: string;
  continued?: string;
  found?: boolean;
  left?: string;
  limited?: number;
  launch?: boolean;
  resumed?: boolean;
}
interface Account {
  id: string;
  state: string;
}
interface Provider {
  id: string;
  accounts?: Account[];
  accountPool?: { inUse: string | null; order?: string[] };
}

const checks = new Checks();
const runDir = await mkdtemp(join(process.env.CODEBOT_E2E_RUN_ROOT ?? tmpdir(), "claude-background-work-"));
const root = join(runDir, "owner");
const file = (name: string) => join(root, `claude.jsonl${name}`);
const entries = <Entry>(name: string): Entry[] =>
  existsSync(file(name))
    ? readFileSync(file(name), "utf8")
        .split("\n")
        .filter(Boolean)
        .map((line): Entry => JSON.parse(line))
    : [];
const prompts = () => entries<Prompt>(".prompts");
const log = () => entries<Line>("");
const instructionsOf = (pid: number) =>
  entries<{ pid: number; text: string }>(".instructions").findLast((entry) => entry.pid === pid)?.text ?? "";
const setLimits = (limits: Record<string, number>) => writeFileSync(file(".limits"), JSON.stringify(limits));
const seconds = () => Math.floor(Date.now() / 1_000);

function runs(pid: number): boolean {
  try {
    process.kill(pid, 0);
    return true;
  } catch {
    return false;
  }
}

mkdirSync(root, { recursive: true });
setLimits({});
await waitForTurn(1);
const app = await startOwner(root, "http://127.0.0.1:9");
const appLog = () => readFileSync(app.log, "utf8");
const call = <R>(source: string, arg: unknown = null) => app.steps.run<R>(source, arg, 90_000);
const read = (agent: string) => call<Chat>(`async (id) => window.codebot.agent.readConversation(id)`, agent);
const update = (agent: string, change: { description?: string; providerAccountId?: string | undefined }) =>
  call(`async (input) => { await window.codebot.agent.updateAgent(input); }`, { agentId: agent, ...change });
const remember = (agent: string, text: string) =>
  call(`async (input) => { await window.codebot.agent.createMemory(input); }`, { agentId: agent, text });

const finished = (message: Message) => message.text.includes(REPLY) && message.status !== "streaming";

async function answer(agent: string, text: string, ms = 90_000): Promise<Prompt> {
  await until(
    `the answer to "${text}"`,
    () => read(agent),
    (chat) => {
      const asked = chat.messages.findLastIndex((message) => message.author === "user" && message.text.includes(text));
      return asked >= 0 && chat.activeTurnId === null && chat.messages.slice(asked).some(finished);
    },
    ms,
  );
  const prompt = prompts().findLast((entry) => entry.prompt.includes(text));
  if (!prompt) throw new Error(`Claude did not get "${text}".`);
  return prompt;
}

async function ask(agent: string, text: string): Promise<Prompt> {
  await call(
    `async (input) => { await window.codebot.agent.sendMessage({ ...input, clientMessageId: crypto.randomUUID() }); }`,
    { agentId: agent, text },
  );
  return answer(agent, text);
}

async function agentWith(name: string): Promise<{ id: string; first: Prompt }> {
  const text = `hello ${name}`;
  const { id } = await call<{ id: string }>(
    `async ({ name, text }) => {
      const { id } = await window.codebot.agent.createAgent({ name, description: "Watches the old harbour.", avatarSeed: "e2e-" + name.toLowerCase(), avatarHue: null, initialMessage: text, provider: "claude", model: "claude-haiku-5-5" });
      return { id };
    }`,
    { name, text },
  );
  return { id, first: await answer(id, text) };
}

async function helper(agent: string, title: string): Promise<{ id: string; pid: number }> {
  await ask(agent, `[claude helper ${title}] start this work`);
  const line = log().findLast((entry) => entry.helper && entry.title === title);
  if (!line?.helper) throw new Error(`No subagent "${title}" started.`);
  return { id: line.helper, pid: line.pid };
}

const finish = (id: string, how = "") => writeFileSync(file(`.finish-${id}`), how);

async function finishAndHear(agent: string, id: string, title: string): Promise<void> {
  finish(id);
  await until(
    `the result of "${title}"`,
    () => read(agent),
    (chat) => chat.activeTurnId === null && chat.messages.some(({ text }) => text.includes(`${title} is finished`)),
  );
}

const press = (name: string) =>
  call<boolean>(
    `async (name) => {
      const button = [...document.querySelectorAll("button, [role=button], a")].find((item) => (item.getAttribute("aria-label") ?? item.innerText ?? "").trim() === name || item.innerText?.trim().split("\\n")[0] === name);
      button?.click();
      return Boolean(button);
    }`,
    name,
  );
const windowText = () => call<string>(`async () => document.body.innerText`);
const shown = async (text: string) => (await windowText()).split(text).length - 1;
const saysStopped = async (name: string) => {
  await until(`the chat of ${name} is open`, () => press(name), Boolean);
  await sleep(1_000);
  return (await shown(STOPPED)) > 0;
};
const claude = async () => {
  const status = await call<{ providers: Provider[] }>(`async () => window.codebot.agent.getStatus()`);
  return status.providers.find((provider) => provider.id === "claude");
};
const picture = (name: string) =>
  call(`async (name) => window.__TAURI_INTERNALS__.invoke("shell_test_snapshot", { name })`, name).catch((error) =>
    say(`no picture ${name}: ${error}`),
  );

async function changesWait(): Promise<void> {
  const { id, first } = await agentWith("Keeper");
  const work = await helper(id, "Read the logs");
  checks.add("the subagent works in the first process", work.pid === first.pid, { work, first: first.pid });

  await update(id, { description: "Watches the night train." });
  await remember(id, "The code word is heron.");
  const during = await ask(id, "are you still there");
  checks.add("a change of the instructions keeps the process with the subagent", during.pid === first.pid, during.pid);
  checks.add("a new memory comes with the next message", during.prompt.includes("You have 1 saved memories"), during);
  await update(id, { description: "Watches the night train and the ferry." });
  const again = await ask(id, "and are you there now");
  checks.add("a second change keeps it too, and the user gets each answer", again.pid === first.pid, again.pid);
  const old = instructionsOf(first.pid);
  checks.add("the process has the old instructions", old.includes("old harbour") && !old.includes("night train"));
  checks.add(
    "the process and the subagent run on",
    runs(first.pid) && !appLog().includes("Restarting a Claude query."),
  );

  await finishAndHear(id, work.id, "Read the logs");
  checks.add("the result comes from the same process", runs(first.pid));
  const after = await ask(id, "what is new for you");
  const now = instructionsOf(after.pid);
  checks.add("the next message starts a new process", after.pid !== first.pid, { before: first.pid, after: after.pid });
  checks.add("it goes on in the same session", after.session === first.session, { first, after: after.session });
  checks.add("it has the last instructions", now.includes("night train and the ferry") && !now.includes("old harbour"));
  checks.add("the old process ended", !runs(first.pid));
  checks.add("no note about stopped work", !after.prompt.includes(NOTE) && !(await saysStopped("Keeper")));
}

async function stoppedByTheUser(): Promise<void> {
  const { id, first } = await agentWith("Stopper");
  const work = await helper(id, "Paint the fence");
  await update(id, { description: "Watches the north gate." });
  await ask(id, "is the fence green");
  await call(`async (input) => { await window.codebot.agent.stopSubagents(input); }`, {
    agentId: id,
    taskIds: [work.id],
  });
  await sleep(1_500);
  const next = await ask(id, "and who paints now");
  checks.add("after a stop by the user the chat answers at once", next.pid === first.pid || !runs(first.pid), next.pid);
  const last = await ask(id, "one more question");
  checks.add("the change comes after the stop", instructionsOf(last.pid).includes("north gate"), {
    first: first.pid,
    next: next.pid,
    last: last.pid,
  });
  checks.add(
    "no note about work that the user stopped",
    !last.prompt.includes(NOTE) && !next.prompt.includes(NOTE) && !(await saysStopped("Stopper")),
  );
}

async function changesAtOnce(): Promise<void> {
  const { id, first } = await agentWith("Plain");
  await update(id, { description: "Watches the long bridge." });
  await remember(id, "The code word is otter.");
  const next = await ask(id, "is all quiet");
  const text = instructionsOf(next.pid);
  checks.add("without background work a change comes with the next message", next.pid !== first.pid, next.pid);
  checks.add("the new process has it", text.includes("long bridge") && !text.includes("old harbour"));
  checks.add("the new memory too", next.prompt.includes("You have 1 saved memories"), next.prompt);
  checks.add("the session stays", next.session === first.session);
  checks.add("nothing is said about stopped work", !next.prompt.includes(NOTE) && !(await saysStopped("Plain")));
}

async function anotherFolder(): Promise<void> {
  const { id, first } = await agentWith("Walker");
  const work = await helper(id, "Fold the sails");
  await until("the chat of Walker is open", () => press("Walker"), Boolean);
  const mainFolder = join(root, "harbour");
  const path = join(mainFolder, "Bootshäuser am Übergang".normalize("NFD"));
  for (const folder of [mainFolder, path]) mkdirSync(folder);
  await call(
    `async ({ agentId, mainFolder, path }) => {
      const { projects } = window.codebot;
      const { project } = await projects.create({ name: "Harbour", mainFolder, agents: [] });
      await projects.addAgent({ projectId: project.id, agentId });
      await projects.setAgentWorkspace({ projectId: project.id, agentId, path });
    }`,
    { agentId: id, mainFolder, path },
  );
  const next = await ask(id, "please fold on");
  checks.add("the agent goes on in the other folder", next.cwd.normalize("NFC") === path.normalize("NFC"), next.cwd);
  checks.add("it has a new session there", next.session !== first.session);
  checks.add("the subagent works on in the folder before", runs(work.pid) && work.pid === first.pid);
  await finishAndHear(id, work.id, "Fold the sails");
  const after = await ask(id, "all sails folded");
  checks.add("the agent stays in the other folder", after.session === next.session, after);
  checks.add(
    "nothing is said about stopped work after a change of the folder",
    !next.prompt.includes(NOTE) && !after.prompt.includes(NOTE) && (await shown(STOPPED)) === 0,
  );
}

async function secondAccount(): Promise<void> {
  await call(`async (input) => { await window.codebot.connectProviderAccount(input); }`, {
    provider: "claude",
    accountId: null,
  });
  const provider = await until("the second account is connected", claude, (row) =>
    Boolean(row?.accounts?.length === 2 && row.accounts.every((account) => account.state === "connected")),
  );
  const pool = provider?.accountPool;
  checks.add("two accounts make a pool, the first account first", pool?.order?.[0] === "default", pool);
  await until("the order of the accounts is saved", () => press("Save order"), Boolean);
}

async function toldAndResumed(
  name: string,
  agent: string,
  work: { id: string },
  title: string,
  next: Prompt,
): Promise<void> {
  checks.add(
    `${name}: the chat names the stopped work, one time`,
    (await shown(STOPPED)) === 1 && (await shown(`${STOPPED}: ${title}`)) === 1,
    await windowText(),
  );
  const resumeText = `Subagent "${title}": resume it with SendMessage to '${work.id}'`;
  checks.add(
    `${name}: the agent gets the name and the ID`,
    next.prompt.includes(NOTE) && next.prompt.includes(resumeText),
    next.prompt,
  );
  const resumed = await ask(agent, `[claude continue ${work.id}] take the work up again`);
  const line = log().findLast((entry) => entry.continued === work.id);
  checks.add(`${name}: the subagent goes on by its ID`, line?.found === true && line.pid === resumed.pid, line);
  checks.add(`${name}: the agent hears of the stopped work only once`, !resumed.prompt.includes(NOTE));
}

async function accountChosenByTheUser(): Promise<void> {
  const { id, first } = await agentWith("Mover");
  const work = await helper(id, "Count the boats");
  await until("the chat of Mover is open", () => press("Mover"), Boolean);
  const added = (await claude())?.accounts?.find((account) => account.id !== "default")?.id;
  await call(`async (input) => { await window.codebot.setProviderAccountPool(input); }`, {
    provider: "claude",
    enabled: false,
    leftOut: [],
  });
  await update(id, { providerAccountId: added });
  const next = await ask(id, "please count on");
  await sleep(1_000);
  checks.add("the user can give the agent another account", next.configDir !== first.configDir, next.configDir);
  checks.add("the process of the account before ended", !runs(first.pid));
  await toldAndResumed("another account", id, work, "Count the boats", next);
  await finishAndHear(id, work.id, "Count the boats");
}

async function claudeRestartedByTheUser(): Promise<void> {
  const { id, first } = await agentWith("Again");
  const work = await helper(id, "Sort the maps");
  await until("the chat of Again is open", () => press("Again"), Boolean);
  await call(`async () => { await window.codebot.restartProvider("claude"); }`);
  const next = await ask(id, "please sort on");
  await sleep(1_000);
  checks.add("the user can restart Claude", next.pid !== first.pid && !runs(first.pid), {
    first: first.pid,
    next: next.pid,
  });
  checks.add("the session stays after the restart", next.session === first.session);
  checks.add(
    "the empty turn that Claude takes for the unfinished subagent does not end the user's turn",
    log().some((line) => line.left === work.id) &&
      appLog().includes("Claude ended a turn of its own before the message's turn."),
  );
  await toldAndResumed("a restart", id, work, "Sort the maps", next);
  await finishAndHear(id, work.id, "Sort the maps");
}

async function limitMovesTheAgent(): Promise<void> {
  const { id, first } = await agentWith("Swift");
  const work = await helper(id, "Check the tests");
  await until("the chat of Swift is open", () => press("Swift"), Boolean);
  const freeAt = seconds() + 75;
  setLimits({ [first.configDir]: freeAt });
  const moved = await ask(id, "please go on with the work");
  await sleep(3_000);
  await picture("after-the-limit");
  checks.add(
    "the first account said that it is at its limit",
    log().some((line) => line.limited === freeAt),
  );
  checks.add("the agent goes on with the second account", moved.configDir !== first.configDir, moved.configDir);
  checks.add("the process of the first account ended", !runs(first.pid));
  await toldAndResumed("a limit", id, work, "Check the tests", moved);

  await until(
    "the first account is free again",
    async () => seconds() - freeAt,
    (over) => over > 45,
    200_000,
  );
  const stays = await ask(id, "which account do you use");
  checks.add(
    "the return to the first account waits for the subagent",
    stays.pid === moved.pid && runs(moved.pid),
    stays,
  );
  checks.add(
    "the log says why",
    appLog().includes("A pool move waits: the agent's Claude session still runs background work."),
  );
  await finishAndHear(id, work.id, "Check the tests");
  const back = await ask(id, "and which one now");
  checks.add(
    "after the work the agent returns to the first account",
    back.configDir === first.configDir,
    back.configDir,
  );
  await sleep(1_000);
  await picture("after-the-return");
  checks.add("no work stopped with the return", !back.prompt.includes(NOTE), back.prompt.slice(-600));
  checks.add("the chat says no more that work stopped", (await shown(STOPPED)) === 0, await windowText());
}

async function idleProcesses(): Promise<void> {
  const rest = await agentWith("Rest");
  const night = await agentWith("Night");
  const stars = await helper(night.id, "Count the stars");
  const dawn = await agentWith("Dawn");
  const birds = await helper(dawn.id, "Count the birds");
  const dusk = await agentWith("Dusk");
  const bats = await helper(dusk.id, "Count the bats");
  const started = Date.now();
  const minute = (time: number) => sleep(started + time * MINUTE - Date.now());

  await minute(3);
  await finishAndHear(dawn.id, birds.id, "Count the birds");
  finish(bats.id, "silent");
  await minute(IDLE_MINUTES + 0.75);
  checks.add("an idle process without work ends after 15 minutes", !runs(rest.first.pid));
  checks.add("the time starts again when a subagent is finished", runs(birds.pid) && runs(bats.pid));
  await minute(IDLE_MINUTES + 3.75);
  checks.add("then the idle process ends", !runs(birds.pid));
  checks.add("it ends too when the agent said nothing about the result", !runs(bats.pid));
  checks.add("a process with a subagent stays", runs(stars.pid));
  await finishAndHear(night.id, stars.id, "Count the stars");
  for (const [name, agent, pid] of [
    ["Rest", rest, 0],
    ["Dawn", dawn, 0],
    ["Dusk", dusk, 0],
    ["Night", night, stars.pid],
  ] as const) {
    const morning = await ask(agent.id, `good morning ${name}`);
    checks.add(`${name}: the next message goes on in the same session`, morning.session === agent.first.session);
    checks.add(`${name}: the process is as expected`, pid ? morning.pid === pid : morning.pid !== agent.first.pid);
    checks.add(
      `${name}: nothing is said about stopped work`,
      !morning.prompt.includes(NOTE) && !(await saysStopped(name)),
    );
  }
}

let passed = false;
try {
  const opened = await app.steps.waitForHello(180_000);
  checks.add("the window of the app opens", opened !== null);
  if (!opened) throw new Error(`No window. See ${app.log}.`);

  if (IDLE_ONLY) await checks.scenario("idle processes", idleProcesses);
  else {
    await checks.scenario("a change of the settings waits", changesWait);
    await checks.scenario("a subagent that the user stops", stoppedByTheUser);
    await checks.scenario("a change without background work", changesAtOnce);
    await checks.scenario("another folder", anotherFolder);
    await checks.scenario("a second account", secondAccount);
    await checks.scenario("a limit", limitMovesTheAgent);
    await checks.scenario("another account", accountChosenByTheUser);
    await checks.scenario("a restart", claudeRestartedByTheUser);
  }
  passed = await checks.writeReport("claude-background-work");
} catch (error) {
  say(`ERROR ${error instanceof Error ? (error.stack ?? error.message) : String(error)}`);
} finally {
  await app.steps.stop().catch(() => undefined);
  endApp(app.child);
  await sleep(3_000);
  endApp(app.child, true);
}
for (const check of checks.list) if (!check.passed) say(`FAILED ${check.name}: ${JSON.stringify(check.detail)}`);
say(`RESULT: ${passed ? "PASS" : "FAIL"}`);
process.exit(passed ? 0 : 1);

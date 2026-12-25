import { existsSync, readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { Checks } from "./account-e2e-support";
import { endApp, say, sleep, until } from "./chat-e2e-support";
import { type AppHandle, World, waitForTurn } from "./server-connection-e2e/world";

const REPLY = "E2E claude reply:";

interface Message {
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
  configDir: string;
  prompt: string;
}
interface Line {
  helper?: string;
  title?: string;
}
interface Use {
  inUse: string | null;
  waiting: string[];
  moved: number;
}
interface Step {
  selector: string;
  label: string;
}
interface Provider {
  id: string;
  accounts?: Array<{ id: string; state: string }>;
  accountUse?: Use;
}

const checks = new Checks();
const world = new World();
await waitForTurn(2);

let passed = false;
try {
  await world.start();
  await world.startHost();
  let host = world.host;
  const file = (name: string) => join(host.dir, `claude.jsonl${name}`);
  const entries = <Entry>(name: string): Entry[] =>
    existsSync(file(name))
      ? readFileSync(file(name), "utf8")
          .split("\n")
          .filter(Boolean)
          .map((line): Entry => JSON.parse(line))
      : [];
  const prompts = () => entries<Prompt>(".prompts");
  writeFileSync(file(".limits"), "{}");

  const read = (agent: string) => host.call<Chat>(`async (id) => window.codebot.agent.readConversation(id)`, agent);
  const send = (agent: string, text: string, busyMessageMode: "queue" | "steer" = "steer") =>
    host.call(
      `async (input) => { await window.codebot.agent.sendMessage({ ...input, clientMessageId: crypto.randomUUID() }); }`,
      { agentId: agent, text, busyMessageMode },
    );
  async function answer(agent: string, text: string): Promise<Prompt> {
    await until(
      `the answer to "${text}"`,
      () => read(agent),
      (chat) => {
        const asked = chat.messages.findLastIndex(
          (message) => message.author === "user" && message.text.includes(text),
        );
        return (
          asked >= 0 &&
          chat.activeTurnId === null &&
          chat.messages.slice(asked).some((message) => message.text.includes(REPLY) && message.status !== "streaming")
        );
      },
    );
    const prompt = prompts().findLast((entry) => entry.prompt.includes(text));
    if (!prompt) throw new Error(`Claude did not get "${text}".`);
    return prompt;
  }
  async function ask(agent: string, text: string): Promise<Prompt> {
    await send(agent, text);
    return answer(agent, text);
  }
  async function agentWith(name: string): Promise<string> {
    const text = `hello ${name}`;
    const { id } = await host.call<{ id: string }>(
      `async ({ name, text }) => {
        const { id } = await window.codebot.agent.createAgent({ name, description: "Watches the old harbour.", avatarSeed: "e2e-" + name.toLowerCase(), avatarHue: null, initialMessage: text, provider: "claude", model: "claude-haiku-5-5" });
        return { id };
      }`,
      { name, text },
    );
    await answer(id, text);
    return id;
  }
  const claude = async (app: AppHandle = host) => {
    const status = await app.call<{ providers: Provider[] }>(`async () => window.codebot.agent.getStatus()`);
    return status.providers.find((provider) => provider.id === "claude");
  };
  const accountOf = async (agent: string) =>
    host.call<string>(
      `async (id) => (await window.codebot.agent.listAgents()).find((agent) => agent.id === id)?.providerAccountId ?? "default"`,
      agent,
    );
  const picture = (app: AppHandle, name: string) =>
    app
      .call(`async (name) => window.__TAURI_INTERNALS__.invoke("shell_test_snapshot", { name })`, name)
      .catch((error) => say(`no picture ${name}: ${error}`));
  async function pressInPopup(app: AppHandle, computer: string | null, shot: string): Promise<string> {
    const open = `async () => {
      for (const ring of document.querySelectorAll(".window-rail-usage")) {
        for (const type of ["pointerenter", "pointerover", "pointermove", "mouseenter", "mouseover"]) {
          ring.dispatchEvent(new PointerEvent(type, { bubbles: true, pointerType: "mouse" }));
        }
        ring.focus();
      }
      return document.querySelectorAll(".window-rail-usage").length;
    }`;
    await until(
      "the usage pop-up offers an account",
      async () => {
        const rings = await app.call<number>(open);
        await sleep(1_000);
        const found = await app.call<string[]>(
          `async (computer) => [...document.querySelectorAll(computer ? '.account-usage-accounts[aria-label="' + computer + '"] .account-use-button' : ".account-use-button")].map((button) => button.getAttribute("aria-label"))`,
          computer,
        );
        return { rings, found };
      },
      ({ found }) => found.length > 0,
      120_000,
    );
    await picture(app, `${shot}-before`);
    const pressed = await app.call<string>(
      `async (computer) => {
        const button = document.querySelector(computer ? '.account-usage-accounts[aria-label="' + computer + '"] .account-use-button' : ".account-use-button");
        const name = button?.getAttribute("aria-label") ?? "";
        button?.click();
        return name;
      }`,
      computer,
    );
    await sleep(1_500);
    await picture(app, `${shot}-after`);
    return pressed;
  }

  await host.call(`async (input) => { await window.codebot.connectProviderAccount(input); }`, {
    provider: "claude",
    accountId: null,
  });
  const connected = await until(
    "the second account is connected",
    () => claude(),
    (row) => Boolean(row?.accounts?.length === 2 && row.accounts.every((account) => account.state === "connected")),
  );
  const added = connected?.accounts?.find((account) => account.id !== "default")?.id ?? "";
  await host.call(`async (input) => { await window.codebot.setProviderAccountPool(input); }`, {
    provider: "claude",
    enabled: true,
    leftOut: [],
    order: ["default", added],
  });
  const onAdded = (prompt: Prompt) => prompt.configDir.includes(added);

  const idle = await agentWith("Idle");
  const worker = await agentWith("Worker");
  const keeper = await agentWith("Keeper");
  checks.add(
    "all agents start on the first account",
    prompts().every((prompt) => !onAdded(prompt)),
  );
  await ask(keeper, "[claude helper Count the boats] start this work");
  const helper = entries<Line>("").findLast((line) => line.helper && line.title === "Count the boats")?.helper;
  if (!helper) throw new Error("No subagent started.");

  async function startTurn(agent: string, turn: string, text: string): Promise<void> {
    await send(agent, `[claude hold ${turn}] ${text}`);
    await until(
      `the turn "${text}" runs`,
      () => read(agent),
      (chat) => chat.activeTurnId !== null && chat.messages.some((message) => message.text.includes(text)),
    );
  }
  const endTurn = (turn: string) => writeFileSync(file(`.finish-${turn}`), "");

  await startTurn(worker, "fence", "paint the fence");
  const pressed = await pressInPopup(host, null, "host");
  checks.add("the button of the pop-up names the account", pressed.startsWith("Use the account "), pressed);
  const during = await until(
    "the choice is taken",
    () => claude(),
    (row) => row?.accountUse?.inUse === added,
  );
  checks.add("the idle agent changes at once", (await accountOf(idle)) === added);
  checks.add("the agent with background work waits", (await accountOf(keeper)) === "default");
  checks.add("the working agent waits", (await accountOf(worker)) === "default");
  checks.add(
    "the status names the agents that wait",
    during?.accountUse?.waiting.toSorted().join() === "Keeper,Worker",
    during,
  );
  checks.add("three agents move", during?.accountUse?.moved === 3, during);

  checks.add("the idle agent: next message on the new account", onAdded(await ask(idle, "where are you")));
  endTurn("fence");
  const painted = await answer(worker, "paint the fence");
  checks.add("the running turn stays on the old account", !onAdded(painted), painted.configDir);
  await until(
    "the worker changes after its turn",
    () => accountOf(worker),
    (account) => account === added,
  );
  checks.add("the working agent: next message on the new account", onAdded(await ask(worker, "and the gate")));
  const meanwhile = await ask(keeper, "are you still there");
  checks.add("background work keeps the old account", !onAdded(meanwhile), meanwhile.configDir);

  writeFileSync(file(`.finish-${helper}`), "");
  await until(
    "the result of the subagent",
    () => read(keeper),
    (chat) =>
      chat.activeTurnId === null && chat.messages.some(({ text }) => text.includes("Count the boats is finished")),
  );
  await until(
    "the last agent changes",
    () => accountOf(keeper),
    (account) => account === added,
    120_000,
  );
  checks.add("after the work: next message on the new account", onAdded(await ask(keeper, "how many boats")));
  const after = await claude();
  checks.add("nothing waits any more", after?.accountUse?.waiting.length === 0, after);
  await picture(host, "host-done");

  const choose = (account: string) =>
    host.call(`async (input) => { await window.codebot.useProviderAccount(input); }`, {
      provider: "claude",
      accountId: account,
    });
  const waiting = async () => (await claude())?.accountUse?.waiting.toSorted() ?? [];
  const settled = (what: string, account: string) =>
    until(
      what,
      () => claude(),
      (row) => row?.accountUse?.waiting.length === 0 && row.accountUse.inUse === account,
      60_000,
    );
  await startTurn(worker, "door", "paint the door");
  await send(worker, "then paint the window", "queue");
  await choose("default");
  checks.add("an agent with a queue waits for the end of its turn", (await waiting()).join() === "Worker");
  endTurn("door");
  const queued = await answer(worker, "then paint the window");
  checks.add("a message from the queue runs on the chosen account", !onAdded(queued), queued.configDir);
  await settled("the agent with a queue changes", "default");

  await startTurn(worker, "roof", "paint the roof");
  await choose(added);
  checks.add("an agent in a long turn waits", (await waiting()).join() === "Worker", await waiting());
  const running = await read(worker);
  await host.call(`async (input) => { await window.codebot.agent.interrupt(input); }`, {
    agentId: worker,
    turnId: running.activeTurnId,
  });
  await settled("the stopped agent changes", added);
  checks.add("a stopped agent changes", (await accountOf(worker)) === added);
  checks.add("after the stop: next message on the chosen account", onAdded(await ask(worker, "leave the roof")));

  const leaver = await agentWith("Leaver");
  checks.add("a new agent starts on the account in use", (await accountOf(leaver)) === added);
  await ask(leaver, "[claude helper Count the gulls] start this work");
  await choose("default");
  checks.add("an agent with a subagent waits", (await waiting()).join() === "Leaver", await waiting());
  await host.call(`async (id) => { await window.codebot.agent.deleteAgent(id); }`, leaver);
  const left = await settled("nobody waits for a deleted agent", "default");
  checks.add("after the deletion the account stays", left?.accountUse?.inUse === "default", left);

  for (const [end, account, turn, work] of [
    ["an orderly end", added, "gate", "Count the crabs"],
    ["a crash", "default", "shed", "Count the whales"],
  ] as const) {
    await startTurn(worker, turn, `paint the ${turn}`);
    await ask(keeper, `[claude helper ${work}] start this work`);
    await choose(account);
    checks.add(`before ${end}: two agents wait`, (await waiting()).join() === "Keeper,Worker", await waiting());
    const gone = new Promise((done) => host.child.once("exit", done));
    endApp(host.child, end === "a crash");
    await gone;
    host = await world.startHostApp();
    await settled(`the waiting agents change after ${end}`, account);
    checks.add(
      `after ${end}: all agents are on the chosen account`,
      (await Promise.all([idle, worker, keeper].map(accountOf))).every((used) => used === account),
    );
    for (const [name, agent] of [
      ["Worker", worker],
      ["Keeper", keeper],
    ] as const) {
      const asked = await ask(agent, `${name} is back after ${end}`);
      checks.add(
        `after ${end}: the next message of ${name} runs on the chosen account`,
        onAdded(asked) === (account === added),
        asked.configDir,
      );
    }
    checks.add(`after ${end}: nothing waits`, (await waiting()).length === 0, await claude());
  }

  await host.call(
    `async (steps) => {
      for (const { selector, label } of steps) {
        const end = Date.now() + 20000;
        for (;;) {
          const found = [...document.querySelectorAll(selector)].find(
            (element) => element.checkVisibility() && (element.getAttribute("aria-label") || element.innerText.trim()).startsWith(label),
          );
          if (found) { found.click(); break; }
          if (Date.now() > end) throw new Error("Not on the page: " + selector + " " + label);
          await new Promise((done) => setTimeout(done, 200));
        }
        await new Promise((done) => setTimeout(done, 700));
      }
    }`,
    [
      { selector: ".window-rail-end .window-rail-button", label: "Settings" },
      { selector: ".settings-page-switch", label: "" },
      { selector: '.settings-modal-nav-item[role="tab"]', label: "Providers" },
      { selector: ".integrations-hub-hitarea", label: "Open Claude" },
    ] satisfies Step[],
  );
  const inSettings = await until(
    "Settings offers the account",
    () =>
      host.call<string[]>(
        `async () => [...document.querySelectorAll(".provider-settings-account .account-use-button")].map((button) => button.getAttribute("aria-label"))`,
      ),
    (names) => names.length > 0,
  );
  checks.add("Settings has the button on the other account only", inSettings.length === 1, inSettings);
  await picture(host, "settings-before");
  await host.call(`async () => { document.querySelector(".provider-settings-account .account-use-button").click(); }`);
  await settled("the button in Settings moves the agents", added);
  await sleep(1_000);
  await picture(host, "settings-after");
  checks.add("pressed in Settings: next message on the new account", onAdded(await ask(idle, "pressed in Settings")));

  const client = await world.startClientApp();
  await world.signInApp(client, world.owner, false);
  const servers = await until(
    "the client sees the host",
    () =>
      client.call<Array<{ id: string; name: string; kind: string; state: string }>>(
        `async () => window.codebot.servers.list()`,
      ),
    (list) => list.some((server) => server.kind === "remote" && server.state === "online"),
    120_000,
  );
  const joined = servers.find((server) => server.kind === "remote");
  if (!joined) throw new Error("No joined host.");
  await client.call(
    `async (id) => { await window.codebot.servers.select(id); await window.codebot.servers.select("local"); }`,
    joined.id,
  );
  const uses = await client.call<Array<{ provider: string; use: Use }> | null>(
    `async (id) => (await window.codebot.providerAdmin.accounts(id)).uses ?? null`,
    joined.id,
  );
  checks.add(
    "a joined computer reads the account in use",
    uses?.find((row) => row.provider === "claude")?.use.inUse === added,
    uses,
  );
  await client.call(
    `async (id) => { await window.codebot.providerAdmin.useAccount({ provider: "claude", accountId: "default" }, id); }`,
    joined.id,
  );
  await until(
    "the agents go back",
    () => accountOf(idle),
    (account) => account === "default",
  );
  checks.add("from the joined computer: next message on the first account", !onAdded(await ask(idle, "back again")));
  writeFileSync(join(client.dir, "claude.jsonl.limits"), "{}");
  await client.call(
    `async () => { await window.codebot.agent.createAgent({ name: "Visitor", description: "Counts gulls.", avatarSeed: "e2e-visitor", avatarHue: null, initialMessage: "hello", provider: "claude", model: "claude-haiku-5-5" }); }`,
  );
  await client.call(`async (input) => { await window.codebot.connectProviderAccount(input); }`, {
    provider: "claude",
    accountId: null,
  });
  await until(
    "the client has two accounts",
    () => claude(client),
    (row) => Boolean(row?.accounts?.length === 2 && row.accounts.every((account) => account.state === "connected")),
  );
  await until(
    "the client read its usage",
    () => client.call<number>(`async () => (await window.codebot.agent.getUsage()).limits.length`),
    (count) => count > 0,
    120_000,
  );
  const named = await pressInPopup(client, joined.name, "client");
  checks.add("the pop-up of the joined computer has the button", named.startsWith("Use the account "), named);
  await until(
    "the agents of the host move",
    () => accountOf(idle),
    (account) => account === added,
  );
  checks.add("pressed on the joined computer: next message on the new account", onAdded(await ask(idle, "once more")));
  passed = await checks.writeReport("switch-account");
} catch (error) {
  say(`ERROR ${error instanceof Error ? (error.stack ?? error.message) : String(error)}`);
} finally {
  say(`run folder ${world.runDir}`);
  for (const close of world.closers.reverse()) await Promise.resolve(close()).catch(() => undefined);
}
for (const check of checks.list)
  say(`${check.passed ? "ok    " : "FAILED"} ${check.name}${check.passed ? "" : `: ${JSON.stringify(check.detail)}`}`);
say(`RESULT: ${passed ? "PASS" : "FAIL"}`);
process.exit(passed ? 0 : 1);

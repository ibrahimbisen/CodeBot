import type { ChildProcess } from "node:child_process";
import { existsSync, readFileSync } from "node:fs";
import { mkdtemp } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { SHELL, say, sleep, startOwner, until } from "./chat-e2e-support";

const RELEASE_SWITCHES = {
  CODEBOT_TAURI_MIGRATE: "1",
  CODEBOT_TAURI_LIVE_PAGES: "1",
  CODEBOT_TAURI_PROTOCOLS: "1",
  CODEBOT_RUST_TEAM_WEBRTC: "1",
};
const REPLY = "E2E claude reply:";

interface Message {
  id: string;
  author: string;
  text: string;
  status: string;
  itemType?: string;
}
interface Snapshot {
  activeTurnId: string | null;
  messages: Message[];
}
interface Prompt {
  session: string;
  prompt: string;
}

const failures: string[] = [];
const check = (label: string, ok: boolean, detail = "") => {
  say(`${ok ? "PASS" : "FAIL"} ${label}${ok ? "" : ` ${detail}`}`);
  if (!ok) failures.push(label);
};

const runDir = await mkdtemp(join(process.env.CODEBOT_E2E_RUN_ROOT ?? tmpdir(), "slash-clear-shell-"));
say(`run folder ${runDir}`);
let owner: ChildProcess | undefined;

const prompts = (): Prompt[] => {
  const file = join(runDir, "owner", "claude.jsonl.prompts");
  if (!existsSync(file)) return [];
  return readFileSync(file, "utf8")
    .split("\n")
    .filter(Boolean)
    .map((line): Prompt => JSON.parse(line));
};

async function main(): Promise<void> {
  if (!existsSync(SHELL)) throw new Error(`No shell binary at ${SHELL}.`);
  const app = await startOwner(join(runDir, "owner"), "http://127.0.0.1:9", SHELL, RELEASE_SWITCHES);
  owner = app.child;
  try {
    if (!(await app.steps.waitForHello(180_000))) throw new Error(`The page did not start. See ${app.log}.`);
    const call = <R>(source: string, arg?: unknown) => app.steps.run<R>(source, arg ?? null, 90_000);
    const read = (agentId: string) =>
      call<Snapshot>(`async (id) => window.codebot.agent.readConversation(id)`, agentId);
    const readTask = (agentId: string, taskId: string) =>
      call<Snapshot>(`async (input) => window.codebot.agent.readTask(input)`, { agentId, taskId });
    const send = (input: { agentId: string; text: string; taskId?: string }) =>
      call<{ messageId: string; deliveries: unknown[] }>(
        `async (input) => window.codebot.agent.sendMessage({ ...input, clientMessageId: crypto.randomUUID() })`,
        input,
      );
    const settled = (snapshot: Snapshot, count: number) =>
      snapshot.activeTurnId === null &&
      snapshot.messages.filter((message) => message.text.includes(REPLY) && message.status !== "streaming").length >=
        count;

    const agent = await call<{ id: string }>(
      `async () => window.codebot.agent.createAgent({ name: "Slash Clear", description: "E2E", avatarSeed: "e2e-slash", avatarHue: null, initialMessage: "first message", provider: "claude", model: "claude-haiku-5-5" })`,
    );
    await until(
      "the first reply",
      () => read(agent.id),
      (value) => settled(value, 1),
    );
    const firstSession = prompts().at(-1)?.session ?? "";

    const receipt = await send({ agentId: agent.id, text: "/clear" });
    const afterClear = await read(agent.id);
    const markers = afterClear.messages.filter((message) => message.itemType === "context-reset");
    check("main chat: /clear makes no delivery", receipt.deliveries.length === 0, JSON.stringify(receipt));
    check("main chat: one context-reset marker", markers.length === 1, JSON.stringify(afterClear.messages.at(-1)));
    check("main chat: receipt points at the marker", receipt.messageId === markers[0]?.id);
    check(
      "main chat: old messages stay",
      afterClear.messages.some((message) => message.text === "first message"),
    );

    await send({ agentId: agent.id, text: "after the clear" });
    await until(
      "the reply after the clear",
      () => read(agent.id),
      (value) => settled(value, 2),
    );
    const afterSession = prompts().at(-1)?.session ?? "";
    check("main chat: /clear never reached Claude", !prompts().some((entry) => entry.prompt.trim() === "/clear"));
    check(
      "main chat: the next turn uses a new Claude session",
      firstSession !== "" && afterSession !== "" && afterSession !== firstSession,
      `${firstSession} ${afterSession}`,
    );

    const task = await call<{ id: string }>(
      `async (id) => window.codebot.agent.startTask({ agentId: id, text: "thread message", clientMessageId: crypto.randomUUID() })`,
      agent.id,
    );
    await until(
      "the thread reply",
      () => readTask(agent.id, task.id),
      (value) => settled(value, 1),
    );
    const threadSession = prompts().at(-1)?.session ?? "";
    const taskReceipt = await send({ agentId: agent.id, taskId: task.id, text: "/clear" });
    const threadAfter = await readTask(agent.id, task.id);
    check("thread: /clear makes no delivery", taskReceipt.deliveries.length === 0, JSON.stringify(taskReceipt));
    check(
      "thread: one context-reset marker",
      threadAfter.messages.filter((message) => message.itemType === "context-reset").length === 1,
      JSON.stringify(threadAfter.messages.at(-1)),
    );
    const mainAfter = await read(agent.id);
    check(
      "thread: the main chat gets no new marker",
      mainAfter.messages.filter((message) => message.itemType === "context-reset").length === 1,
    );
    await send({ agentId: agent.id, taskId: task.id, text: "thread after clear" });
    await until(
      "the thread reply after the clear",
      () => readTask(agent.id, task.id),
      (value) => settled(value, 2),
    );
    const threadNext = prompts().at(-1)?.session ?? "";
    check("thread: the next turn uses a new Claude session", threadNext !== threadSession, `${threadSession}`);
    check("thread: /clear never reached Claude", !prompts().some((entry) => entry.prompt.trim() === "/clear"));

    const refused = await call<string>(
      `async (id) => window.codebot.agent.startTask({ agentId: id, text: "/clear", clientMessageId: crypto.randomUUID() }).then(() => "started", (error) => String(error?.message ?? error))`,
      agent.id,
    );
    check("a new thread with /clear is refused", refused.includes("no context to clear"), refused);

    await send({ agentId: agent.id, text: "/quiet" });
    const quiet = await until(
      "the /quiet delivery fails",
      () => read(agent.id),
      (value) =>
        value.activeTurnId === null &&
        value.messages.some((message) => message.text === "/quiet" && message.status === "failed"),
    );
    const queue = JSON.stringify(await call(`async (id) => window.codebot.agent.listQueue(id)`, agent.id));
    check(
      "a slash command with no answer names the command",
      queue.includes("Claude ran /quiet and showed no result"),
      `${queue.slice(0, 400)} ${JSON.stringify(quiet.messages.at(-1)).slice(0, 300)}`,
    );
  } finally {
    await app.steps.stop();
  }
}

try {
  await main();
} catch (error) {
  failures.push(error instanceof Error ? error.message : String(error));
  say(`ERROR ${failures.at(-1)}`);
} finally {
  const pid = owner?.pid;
  if (pid) {
    const stop = (signal: NodeJS.Signals | 0) => {
      try {
        process.kill(-pid, signal);
        return true;
      } catch {
        return false;
      }
    };
    stop("SIGTERM");
    for (let tries = 0; tries < 20 && stop(0); tries += 1) await sleep(500);
    stop("SIGKILL");
  }
}
say(
  failures.length === 0 ? "slash-clear shell e2e: all checks pass" : `slash-clear shell e2e: ${failures.length} failed`,
);
process.exit(failures.length === 0 ? 0 : 1);

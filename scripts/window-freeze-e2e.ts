import { execFileSync } from "node:child_process";
import { existsSync, mkdtempSync, readFileSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { stripVTControlCharacters } from "node:util";
import { say, sleep, until } from "./chat-e2e-support";
import { World, waitForTurn } from "./server-connection-e2e/world";

const MESSAGES = Number(process.env.WF_MESSAGES ?? 60);
const SCROLLER = ".conversation-scroll:not(.agent-thread-scroll)";
const COMPOSER = ".composer [contenteditable='true']";
const DRAFT = "a draft that is not sent";

const world = new World({ noClientApp: true });
const failures: string[] = [];
const check = (name: string, ok: boolean, detail = "") => {
  say(`${ok ? "ok  " : "FAIL"} ${name}${detail ? ` (${detail})` : ""}`);
  if (!ok) failures.push(name);
};
const call = <R>(source: string, arg?: unknown) => world.host.call<R>(source, arg);
const log = () => stripVTControlCharacters(readFileSync(world.host.log, "utf8"));
const count = (text: string) => log().split(text).length - 1;
const page = () => call<number>(`async () => (await window.__TAURI__.core.invoke("shell_test_processes")).webContent`);
const view = () =>
  call<{ draft: string; top: number; chat: boolean; mark: boolean }>(
    `async ({ scroller, composer }) => {
      const list = document.querySelector(scroller);
      return {
        draft: document.querySelector(composer)?.textContent ?? "",
        top: list ? Math.round(list.scrollHeight - list.clientHeight - list.scrollTop) : -1,
        chat: !!list?.querySelector(".virtual-chat-row"),
        mark: !!window.__wfMark,
      };
    }`,
    { scroller: SCROLLER, composer: COMPOSER },
  );
const newPage = async (limitMs: number) => {
  const end = Date.now() + limitMs;
  while (Date.now() < end) {
    await sleep(2_000);
    const seen = await view().catch(() => null);
    if (seen && !seen.mark && seen.chat) return seen;
  }
  return null;
};
const mark = () => call(`async () => { window.__wfMark = true; return true; }`);
const run = (command: string, args: string[]) => execFileSync(command, args, { encoding: "utf8" });

async function freeze(name: string, make: () => Promise<unknown>): Promise<void> {
  await mark();
  const before = await view();
  const frozen = count("A window is frozen");
  const started = Date.now();
  await make();
  const after = await newPage(90_000);
  const seconds = Math.round((Date.now() - started) / 1_000);
  check(
    `${name}: the window starts again`,
    after !== null && count("A window is frozen") === frozen + 1,
    `${seconds} s`,
  );
  if (!after) return;
  await sleep(9_000);
  const settled = await view();
  check(`${name}: the draft stays`, settled.draft.includes(DRAFT));
  check(
    `${name}: the chat keeps its place`,
    Math.abs(settled.top - before.top) < 40,
    `${before.top} -> ${settled.top} px from the end`,
  );
}

try {
  await waitForTurn(1);
  world.runDir = mkdtempSync(join(process.env.CODEBOT_E2E_RUN_ROOT ?? tmpdir(), "window-freeze-"));
  world.accountPort = 0;
  await world.startAccount();
  world.closers.push(() => world.service.stop());
  await world.startHostApp();
  const agent = await call<string>(
    `async () => (await window.codebot.agent.createAgent({ name: "Freeze", description: "Test", avatarSeed: crypto.randomUUID(), avatarHue: null, avatarColor: null, initialMessage: "hello" }, "local")).id`,
  );
  await sleep(10_000);
  check(
    "the chat opens",
    await call<boolean>(
      `async () => { const row = [...document.querySelectorAll(".agent-row")].find((row) => row.textContent.includes("Freeze")); row?.click(); return !!row; }`,
    ),
  );
  for (let index = 0; index < MESSAGES; index += 1) {
    await call(
      `async ({ agentId, text }) => { await window.codebot.agent.sendMessage({ agentId, text, clientMessageId: crypto.randomUUID() }); return true; }`,
      { agentId: agent, text: `message ${index}\n\nwith a second line` },
    ).catch((error) => say(String(error)));
    await sleep(150);
  }
  await sleep(8_000);
  await until("the composer shows", view, () => true);
  await call(
    `async ({ composer, draft }) => { const box = document.querySelector(composer); box.focus(); document.execCommand("insertText", false, draft); return true; }`,
    { composer: COMPOSER, draft: DRAFT },
  );
  await call(
    `async (scroller) => { const list = document.querySelector(scroller); list.dispatchEvent(new WheelEvent("wheel", { bubbles: true, deltaY: -400 })); list.scrollTop = list.scrollHeight - list.clientHeight - 700; return true; }`,
    SCROLLER,
  );
  await sleep(3_000);
  const placed = await view();
  check("the draft and the place are set", placed.draft.includes(DRAFT) && placed.top > 300, `${placed.top} px`);

  await mark();
  await call(
    `async () => { setTimeout(() => { const end = Date.now() + 15000; while (Date.now() < end); }, 100); return true; }`,
  );
  await sleep(40_000);
  check("a page that is busy for 15 s stays", (await view()).mark && count("A window is frozen") === 0);
  check("the busy time is in the log", count("The page of a window did not answer") >= 1);

  const pid = await page();
  await freeze("a page that runs nothing", async () => {
    process.kill(pid, "SIGSTOP");
  });
  check(
    "a sample of the page is kept",
    existsSync(join(world.host.dir, "user-data", "logs", "main", "window-stuck-sample.txt")),
  );
  await freeze("a page that draws nothing", () =>
    call(`async () => { window.requestAnimationFrame = () => 0; return true; }`),
  );

  await call(`async () => { document.body.style.pointerEvents = "none"; return true; }`);
  await sleep(12_000);
  check("a page that takes no presses is in the log", count("takes no presses") === 1);
  await call(`async () => { document.body.style.pointerEvents = ""; return true; }`);
  say(run("memory_pressure", ["-Q"]).trim());
} catch (error) {
  failures.push("error");
  say(`ERROR ${error instanceof Error ? (error.stack ?? error.message) : String(error)}`);
} finally {
  if (world.host) {
    say(
      log()
        .split("\n")
        .filter((line) => /window|frozen|sample|renderer/iu.test(line))
        .slice(-30)
        .join("\n"),
    );
  }
  await world.stop();
  if (!failures.length) rmSync(world.runDir, { recursive: true, force: true });
}
say(`RESULT: ${failures.length ? `FAIL (${failures.join(", ")})` : "PASS"}`);
process.exit(failures.length ? 1 : 0);

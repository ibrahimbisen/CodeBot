import { execFileSync } from "node:child_process";
import { say, sleep } from "./chat-e2e-support";
import { World, waitForTurn } from "./server-connection-e2e/world";

const OWNER = "Ada Owner";
const AGENTS = 6;
const FILL_ROUNDS = Number(process.env.WL_FILL ?? "4");
const BLOCKS = Number(process.env.WL_BLOCKS ?? "1");
const SWITCHES = Number(process.env.WL_SWITCHES ?? "30");
const INJECT = process.env.WL_INJECT ?? "";
const CSS = process.env.WL_CSS ?? "";
const world = new World({ noClientApp: true });
const run = (command: string, args: string[]) => execFileSync(command, args, { encoding: "utf8", maxBuffer: 64 << 20 });

const webContent = () =>
  run("ps", ["-axo", "pid=,comm="])
    .split("\n")
    .filter((row) => row.endsWith("com.apple.WebKit.WebContent"))
    .map((row) => Number(row.trim().split(/\s+/u)[0]));
let others = new Set<number>();

function page(): { pid: number; mb: number } {
  const pages = webContent()
    .filter((pid) => !others.has(pid))
    .map((pid) => {
      const found = /Footprint: ([\d.]+) (KB|MB|GB)/u.exec(run("footprint", ["-p", String(pid)]));
      const scale = found?.[2] === "GB" ? 1024 : found?.[2] === "KB" ? 1 / 1024 : 1;
      return { pid, mb: Math.round(Number(found?.[1] ?? 0) * scale) };
    })
    .sort((left, right) => right.mb - left.mb);
  if (!pages[0]) throw new Error("no page process");
  return pages[0];
}

async function sample(label: string) {
  await sleep(8_000);
  const { pid, mb } = page();
  const classes = new Map<string, number>();
  for (const line of run("heap", [String(pid)]).split("\n")) {
    const found = /^\s*(\d+)\s+\d+\s+[\d.]+\s+(\S.*?)(\s{2,}.*)?$/u.exec(line);
    if (found?.[2]) classes.set(found[2], (classes.get(found[2]) ?? 0) + Number(found[1]));
  }
  const count = (name: string) => classes.get(`WebCore::${name}`) ?? 0;
  const { dom, liveSpans, running, animations } = await world.host.call<{
    dom: number;
    liveSpans: number;
    running: Record<string, number>;
    animations: Record<string, number>;
  }>(
    `async () => ({ dom: document.getElementsByTagName("*").length, liveSpans: document.getElementsByTagName("span").length, animations: window.__animations ?? {}, running: document.getAnimations().reduce((all, one) => { const name = (one.animationName ?? one.transitionProperty ?? "script") + " " + (one.effect?.target?.classList?.[0] ?? one.effect?.target?.tagName) + " " + one.playState; all[name] = (all[name] ?? 0) + 1; return all; }, {}) })`,
  );
  say(
    JSON.stringify({
      label,
      mb,
      spans: count("HTMLSpanElement"),
      texts: count("Text"),
      divs: count("HTMLDivElement"),
      svgs: count("SVGSVGElement"),
      cssAnimations: count("CSSAnimation"),
      cssTransitions: count("CSSTransition"),
      webAnimations: count("WebAnimation"),
      dom,
      liveSpans,
      animations: process.env.WL_NAMES ? animations : undefined,
      running: process.env.WL_NAMES ? running : undefined,
    }),
  );
}

const send = (agentId: string) =>
  world.host
    .call(
      `async (agentId) => { await window.codebot.agent.sendMessage({ agentId, text: "[claude soak] work", clientMessageId: crypto.randomUUID() }); return true; }`,
      agentId,
    )
    .catch((error) => say(`send: ${String(error)}`));

const openChat = (index: number) =>
  world.host.call(
    `async (index) => { const rows = [...document.querySelectorAll("[data-chat-id]")]; const row = rows[index % Math.max(rows.length, 1)]; (row?.querySelector("button") ?? row)?.click(); return rows.length; }`,
    index,
  );

try {
  await waitForTurn(1);
  await world.start();
  others = new Set(webContent());
  await world.startHost();
  await world.startPage();
  await world.addPeer(OWNER);
  await world.online(OWNER);
  const ids: string[] = [];
  for (let index = 0; index < AGENTS; index += 1) {
    ids.push(
      await world.host.call<string>(
        `async (name) => (await window.codebot.agent.createAgent({ name, description: "Test", avatarSeed: crypto.randomUUID(), avatarHue: null, avatarColor: null, initialMessage: "hello" }, "local")).id`,
        `Leak ${index + 1}`,
      ),
    );
  }
  for (let round = 0; round < FILL_ROUNDS; round += 1) {
    for (const agentId of ids) await send(agentId);
    await sleep(15_000);
  }
  await sleep(10_000);
  await world.host.call(
    `async () => {
      const seen = (window.__animations = {});
      document.addEventListener("animationstart", (event) => {
        const name = event.animationName + " " + (event.target.classList?.[0] ?? event.target.tagName);
        seen[name] = (seen[name] ?? 0) + 1;
      }, true);
      return true;
    }`,
  );
  if (CSS)
    await world.host.call(
      `async (css) => { const style = document.createElement("style"); style.textContent = css; document.head.append(style); return true; }`,
      CSS,
    );
  if (INJECT) say(`inject: ${String(await world.host.call(INJECT))}`);
  await sample("filled");
  let turn = 0;
  for (let block = 1; block <= BLOCKS; block += 1) {
    for (let step = 0; step < SWITCHES; step += 1) {
      turn += 1;
      if (turn % 10 === 1) for (const agentId of ids) await send(agentId);
      await openChat(turn);
      await sleep(2_000);
    }
    await sample(`switches ${block * SWITCHES}`);
    const free = Number(/free percentage: (\d+)/u.exec(run("memory_pressure", ["-Q"]))?.[1] ?? "100");
    if (free < 25) throw new Error(`only ${free}% of the memory is free`);
  }
  if (process.env.WL_LOOK) {
    await openChat(0);
    await sleep(2_000);
    for (const agentId of ids) await send(agentId);
    const lengths: number[] = [];
    for (let step = 0; step < 12; step += 1) {
      lengths.push(
        await world.host.call<number>(
          `async () => (document.querySelector(".virtual-chat-row:last-child") ?? document.querySelectorAll(".ui-message")[document.querySelectorAll(".ui-message").length - 1])?.textContent.length ?? 0`,
        ),
      );
      if (step === 3)
        await world.host.call(`async () => window.__TAURI__.core.invoke("shell_test_snapshot", { name: "streaming" })`);
      await sleep(250);
    }
    await sleep(8_000);
    const code = await world.host.call(
      `async () => { const view = [...document.querySelectorAll(".message-code-block .scroll-edges-view")].at(-1); if (!view) return null; view.scrollIntoView({ block: "center" }); return { overflow: view.scrollWidth - view.clientWidth, start: getComputedStyle(view).getPropertyValue("--scroll-edges-fade-start"), end: getComputedStyle(view).getPropertyValue("--scroll-edges-fade-end") }; }`,
    );
    await sleep(1_000);
    await world.host.call(`async () => window.__TAURI__.core.invoke("shell_test_snapshot", { name: "settled" })`);
    say(JSON.stringify({ lengths, code }));
  }
} catch (error) {
  say(`ERROR ${error instanceof Error ? (error.stack ?? error.message) : String(error)}`);
  process.exitCode = 1;
} finally {
  await world.stop();
}
process.exit();

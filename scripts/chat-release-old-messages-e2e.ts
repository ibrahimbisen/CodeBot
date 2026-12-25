import assert from "node:assert/strict";
import { mkdtempSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { say, sleep } from "./chat-e2e-support";
import { World, waitForTurn } from "./server-connection-e2e/world";

const LIMIT = 200;
const SCROLL = ".conversation-scroll:not(.agent-thread-scroll)";
const world = new World({ noClientApp: true });

const PROBE = `async (selector) => {
  const place = (window.__place = { rows: 0, releases: [], shown: null });
  const watch = () => {
    const view = document.querySelector(selector);
    const rows = [...(view?.querySelectorAll(".virtual-chat-row") ?? [])];
    const last = Math.max(-1, ...rows.map((row) => Number(row.dataset.index))) + 1;
    const top = view?.getBoundingClientRect().top ?? 0;
    const inView = rows.filter((row) => { const box = row.getBoundingClientRect(); return box.bottom > top + 40 && box.top < top + view.clientHeight - 40; });
    const shown = Object.fromEntries(inView.map((row) => [/(E2E .*)?say \\d+\\b/.exec(row.textContent)?.[0] ?? "", Math.round(row.getBoundingClientRect().top - top)]).filter(([name]) => name));
    if (last < place.rows - 40) {
      const moves = Object.entries(shown).filter(([name]) => name in (place.shown ?? {})).map(([name, at]) => at - place.shown[name]);
      place.releases.push({ from: place.rows, to: last, shared: moves.length, moved: moves.length ? Math.max(...moves.map(Math.abs)) : null, before: place.shown, after: shown, fromEnd: Math.round(view.scrollHeight - view.scrollTop - view.clientHeight) });
    }
    place.rows = last;
    place.shown = shown;
    requestAnimationFrame(watch);
  };
  watch();
  return true;
}`;

interface Place {
  rows: number;
  releases: { from: number; to: number; shared: number; moved: number | null; fromEnd: number }[];
}
const place = () =>
  world.host.call<Place>(`async () => ({ rows: window.__place.rows, releases: window.__place.releases })`);

const ask = (agentId: string, text: string) =>
  world.host.call(
    `async ({ agentId, text }) => {
      const answered = new Promise((done) => { const stop = window.codebot.agent.onScopedEvent(({ event }) => { if (event.type === "turn-completed" && event.agentId === agentId) { stop?.(); done(true); } }); setTimeout(() => done(false), 20000); });
      await window.codebot.agent.sendMessage({ agentId, text, clientMessageId: crypto.randomUUID() });
      return answered;
    }`,
    { agentId, text },
  );

const scrollUp = (pixels: number) =>
  world.host.call(
    `async ({ selector, pixels }) => { const view = document.querySelector(selector); view.dispatchEvent(new WheelEvent("wheel", { deltaY: -Math.sign(pixels) * 100, bubbles: true })); view.scrollTop -= pixels; await new Promise((done) => setTimeout(done, 400)); return view.scrollTop; }`,
    { selector: SCROLL, pixels },
  );

let failed = false;
try {
  await waitForTurn(1);
  world.runDir = mkdtempSync(join(process.env.CODEBOT_E2E_RUN_ROOT ?? tmpdir(), "release-chat-"));
  world.accountPort = 0;
  await world.startAccount();
  world.closers.push(() => world.service.stop());
  await world.startHostApp();
  const create = (name: string) =>
    world.host.call<string>(
      `async (name) => (await window.codebot.agent.createAgent({ name, description: "Test", avatarSeed: crypto.randomUUID(), avatarHue: null, avatarColor: null, initialMessage: "hello" }, "local")).id`,
      name,
    );
  await create("Other chat");
  const agentId = await create("Long chat");
  await sleep(10_000);
  const open = async (name: string) => {
    const found = await world.host.call<boolean>(
      `async (name) => { const row = [...document.querySelectorAll(".agent-row")].find((row) => row.textContent.includes(name)); row?.click(); return !!row; }`,
      name,
    );
    assert.ok(found, `${name} is not in the sidebar`);
    await sleep(3_000);
  };
  await open("Long chat");
  let said = 0;
  while (said < 60) {
    said += 1;
    await ask(agentId, `say ${said}`);
  }
  await open("Other chat");
  await open("Long chat");
  await world.host.call(PROBE, SCROLL);
  const fill = async (releases: number) => {
    for (let turn = 0; turn < 150; turn += 1) {
      said += 1;
      await ask(agentId, `say ${said}`);
      if (said % 20 === 0) say(`${said} questions, ${(await place()).rows} messages`);
      if ((await place()).releases.length >= releases) return;
      assert.ok((await place()).rows <= LIMIT + 20, `the open chat holds ${(await place()).rows} messages`);
    }
    throw new Error("the open chat did not release its old messages");
  };
  await fill(1);
  const [atEnd] = (await place()).releases;
  say(`at the end: ${JSON.stringify(atEnd)}`);
  assert.ok(atEnd && (atEnd.moved ?? 99) <= 2, "the rows in view moved at the end");
  await sleep(1_500);
  const fromEnd = await world.host.call<number>(
    `async (selector) => { const view = document.querySelector(selector); return Math.round(view.scrollHeight - view.scrollTop - view.clientHeight); }`,
    SCROLL,
  );
  say(`from the end after the release: ${fromEnd}`);
  assert.ok(fromEnd <= 4, "the chat did not stay at the end");
  while ((await place()).rows < LIMIT - 6) {
    said += 1;
    await ask(agentId, `say ${said}`);
  }
  await scrollUp(400);
  await fill(2);
  const above = (await place()).releases[1];
  say(`above the end: ${JSON.stringify(above)}`);
  assert.ok(above && above.shared > 0 && (above.moved ?? 99) <= 2, "the rows in view moved");
  const seen = new Set<string>();
  const walk = async (pixels: number, arrived: string) => {
    for (let step = 0; step < 900; step += 1) {
      await scrollUp(step === 0 ? 0 : pixels);
      const drawn = await world.host.call<{ top: boolean; end: boolean; seen: string[] }>(
        `async (selector) => { const view = document.querySelector(selector); const rows = [...view.querySelectorAll(".virtual-chat-row")]; return { top: view.scrollTop < 5 && view.textContent.includes("hello"), end: view.scrollHeight - view.scrollTop - view.clientHeight < 5, seen: rows.flatMap((row) => { const text = /say (\\d+)\\b/.exec(row.textContent)?.[1]; return text ? [(row.textContent.includes("[done") ? "answer " : "question ") + text] : []; }) }; }`,
        SCROLL,
      );
      for (const message of drawn.seen) seen.add(message);
      if (arrived === "hello" ? drawn.top : drawn.end && seen.has(arrived)) return true;
    }
    return false;
  };
  const first = (await walk(450, "hello")) ? "hello" : "";
  const gaps = (from: number, to: number) =>
    Array.from({ length: to - from + 1 }, (_, index) => [`question ${from + index}`, `answer ${from + index}`])
      .flat()
      .filter((message) => !seen.has(message));
  const highest = Math.max(...[...seen].map((message) => Number(message.split(" ")[1])));
  const missing = gaps(1, highest - 1);
  say(`seen while scrolling up: 1 to ${highest}, missing ${missing.join(", ") || "none"}`);
  say(`first message after the scroll up: ${first}, ${(await place()).rows} rows, ${said} questions`);
  assert.equal(first, "hello", "the old messages did not load again");
  assert.equal(missing.length, 0, "messages are missing");
  for (let more = 0; more < 30; more += 1) {
    said += 1;
    await ask(agentId, `say ${said}`);
  }
  seen.clear();
  assert.ok(await walk(-450, `answer ${said}`), "the newest message did not show after the scroll down");
  say(`seen while scrolling down: missing ${gaps(1, said).join(", ") || "none"}`);
  assert.deepEqual(gaps(1, said), [], "messages are missing on the way down");
} catch (error) {
  failed = true;
  say(`ERROR ${error instanceof Error ? (error.stack ?? error.message) : String(error)}`);
} finally {
  await world.stop();
}
say(`RESULT: ${failed ? "FAIL" : "PASS"}`);
process.exit(failed ? 1 : 0);

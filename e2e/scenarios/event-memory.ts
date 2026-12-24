import { execFile } from "node:child_process";
import { promisify } from "node:util";
import { call, sendAndWait, waitForReply } from "../harness/codebot";
import { type PageLike, type Scenario, type ScenarioReturn, Skipped, until } from "../harness/scenario";

const run = promisify(execFile);
const MODEL = "gpt-5.5";
const REPLY_KB = 8;
const WARM_UP_TURNS = 100;
const MEASURED_TURNS = 50;
const HELD_LIMIT_MB = 20;
const MB = 1024 * 1024;

interface HeldMemory {
  totalMb: number;
  heldMb: number;
  heldBlocks: number;
}

interface SeenEvents {
  snapshots: number;
  snapshotMb: number;
  backwards: number;
}

type LostAnswer = "refused" | "broken";

interface DeliveryWatch {
  lose: LostAnswer | null;
  lost: LostAnswer[];
  threw: number;
  seen: number;
  backwards: number;
  last: number;
  text: string;
  sequences: number[];
}

declare global {
  interface Window {
    __eventMemory?: { snapshots: number; bytes: number; last: number; backwards: number };
    __eventDelivery?: DeliveryWatch;
  }
}

async function heldMemory(pid: number): Promise<HeldMemory> {
  const { stdout } = await run("/usr/bin/footprint", ["-p", String(pid), "-f", "bytes"], { maxBuffer: 16 * MB });
  const held = /^\s*(\d+) B\s+\d+ B\s+\d+ B\s+(\d+)\s+Owned physical footprint \(unmapped\)$/mu.exec(stdout);
  const total = /phys_footprint: (\d+)/u.exec(stdout);
  if (!total) throw new Error("footprint gave no total.");
  return {
    totalMb: Math.round(Number(total[1]) / MB),
    heldMb: Math.round(Number(held?.[1] ?? 0) / MB),
    heldBlocks: Number(held?.[2] ?? 0),
  };
}

async function watchEvents(page: PageLike): Promise<void> {
  await page.evaluate(() => {
    const seen = { snapshots: 0, bytes: 0, last: -1, backwards: 0 };
    window.__eventMemory = seen;
    window.codebot.agent.onScopedEvent(({ event }) => {
      if (event.type !== "conversation" && event.type !== "conversation-delta") return;
      const revision = event.type === "conversation" ? event.snapshot.revision : event.revision;
      if (revision < seen.last) seen.backwards += 1;
      seen.last = revision;
      if (event.type !== "conversation") return;
      seen.snapshots += 1;
      seen.bytes += JSON.stringify(event).length;
    });
  }, null);
}

async function seenEvents(page: PageLike): Promise<SeenEvents> {
  const seen = await page.evaluate(() => window.__eventMemory ?? null, null);
  if (!seen) throw new Error("The page was loaded again during the run.");
  return { snapshots: seen.snapshots, snapshotMb: Math.round(seen.bytes / MB), backwards: seen.backwards };
}

async function turns(page: PageLike, agentId: string, from: number, count: number): Promise<void> {
  for (let n = from; n < from + count; n += 1) {
    await sendAndWait(page, agentId, `go [big kb=${REPLY_KB} n=${n}]`, `n${n} `, 60_000);
  }
}

const eventMemory: Scenario = {
  id: "event-memory",
  phase: "first",
  title: "Large app events leave no memory behind in the Tauri shell",
  async run({ app, page, profile, note }): Promise<ScenarioReturn> {
    if (profile.name !== "tauri" || process.platform !== "darwin") throw new Skipped("The Tauri shell on macOS only.");
    await call(page, "saveSetup", { preferredProvider: "codex", preferredModel: MODEL });
    const agent = await call<{ id: string }>(page, "agent.createAgent", {
      name: "Event memory",
      description: "Created by the end-to-end harness.",
      avatarSeed: "event-memory",
      avatarHue: null,
      initialMessage: "Hello",
      provider: "codex",
      model: MODEL,
    });
    await waitForReply(page, agent.id, new Set(), "E2E reply:", Date.now(), 120_000);
    await watchEvents(page);
    await turns(page, agent.id, 0, WARM_UP_TURNS);
    const before = await heldMemory(app.pid);
    const seenBefore = await seenEvents(page);
    note(`after ${WARM_UP_TURNS} turns: ${JSON.stringify(before)} ${JSON.stringify(seenBefore)}`);
    await turns(page, agent.id, WARM_UP_TURNS, MEASURED_TURNS);
    const after = await heldMemory(app.pid);
    const seen = await seenEvents(page);
    note(`after ${WARM_UP_TURNS + MEASURED_TURNS} turns: ${JSON.stringify(after)} ${JSON.stringify(seen)}`);
    if (after.heldMb > HELD_LIMIT_MB)
      throw new Error(`The shell holds ${after.heldMb} MB of sent events in ${after.heldBlocks} blocks.`);
    return {
      outcome: { heldUnderLimit: true, eventsInOrder: seen.backwards === 0, largeEventsArrived: seen.snapshotMb > 20 },
      evidence: { before: { ...before }, after: { ...after }, seenBefore: { ...seenBefore }, seen: { ...seen } },
    };
  },
};

async function watchDelivery(page: PageLike, throwing: boolean): Promise<void> {
  await page.evaluate((throwing: boolean) => {
    const watch: DeliveryWatch = {
      lose: null,
      lost: [],
      threw: 0,
      seen: 0,
      backwards: 0,
      last: -1,
      text: "",
      sequences: [],
    };
    window.__eventDelivery = watch;
    if (throwing)
      window.codebot.agent.onScopedEvent(() => {
        watch.threw += 1;
        throw new Error("A listener of the event test throws.");
      });
    window.codebot.agent.onScopedEvent(({ event }) => {
      watch.seen += 1;
      if (event.type !== "conversation") return;
      if (event.snapshot.revision < watch.last) watch.backwards += 1;
      watch.last = event.snapshot.revision;
      watch.text = event.snapshot.messages.at(-1)?.text.slice(0, 40) ?? "";
    });
    const realFetch = window.fetch.bind(window);
    window.fetch = async (input, init) => {
      const url = decodeURIComponent(String(input instanceof Request ? input.url : input));
      const response = await realFetch(input, init);
      if (!/app_events_read|__TAURI_CHANNEL__/u.test(url)) return response;
      const text = await response.text();
      const lose = watch.lose;
      if (lose && text.length > 1024) {
        watch.lose = null;
        watch.lost.push(lose);
        if (lose === "broken") throw new TypeError("The event test broke this answer.");
        return new Response(JSON.stringify("lost"), {
          headers: { "content-type": "application/json", "Tauri-Response": "error" },
        });
      }
      const answer = JSON.parse(text);
      if (Array.isArray(answer))
        for (const item of answer)
          if (item.event.channel === "agent:event" && !watch.sequences.includes(item.sequence))
            watch.sequences.push(item.sequence);
      return new Response(text, { status: response.status, headers: response.headers });
    };
  }, throwing);
}

async function deliveryState(page: PageLike): Promise<DeliveryWatch> {
  const watch = await page.evaluate(() => window.__eventDelivery ?? null, null);
  if (!watch) throw new Error("The page was loaded again during the run.");
  return watch;
}

async function turnReachesListener(page: PageLike, agentId: string, n: number): Promise<DeliveryWatch> {
  await turns(page, agentId, n, 1);
  return until(
    `the event of reply ${n}`,
    () => deliveryState(page),
    (watch) => watch.text.includes(`n${n} `),
    20_000,
    200,
  );
}

async function deliveryAgent(page: PageLike, name: string): Promise<string> {
  await call(page, "saveSetup", { preferredProvider: "codex", preferredModel: MODEL });
  const agent = await call<{ id: string }>(page, "agent.createAgent", {
    name,
    description: "Created by the end-to-end harness.",
    avatarSeed: "event-delivery",
    avatarHue: null,
    initialMessage: "Hello",
    provider: "codex",
    model: MODEL,
  });
  await waitForReply(page, agent.id, new Set(), "E2E reply:", Date.now(), 120_000);
  return agent.id;
}

const eventListenerError: Scenario = {
  id: "event-listener-error",
  phase: "first",
  title: "A listener that throws takes no app event away from the other listeners",
  async run({ page, profile, note }): Promise<ScenarioReturn> {
    if (profile.name !== "tauri" || process.platform !== "darwin") throw new Skipped("The Tauri shell on macOS only.");
    const agentId = await deliveryAgent(page, "Event listener");
    await watchDelivery(page, true);
    for (let n = 0; n < 2; n += 1) await turnReachesListener(page, agentId, n);
    const { threw, seen, backwards } = await deliveryState(page);
    note(`a listener threw ${threw} times, the next listener saw ${seen} events`);
    return {
      outcome: { listenerThrew: threw > 0, nextListenerSawAll: seen === threw, eventsInOrder: backwards === 0 },
      evidence: { threw, seen },
    };
  },
};

const eventAnswerLost: Scenario = {
  id: "event-answer-lost",
  phase: "first",
  title: "App events go on in order, each once, after a large answer is lost",
  async run({ page, profile, note }): Promise<ScenarioReturn> {
    if (profile.name !== "tauri" || process.platform !== "darwin") throw new Skipped("The Tauri shell on macOS only.");
    const agentId = await deliveryAgent(page, "Event answer");
    await watchDelivery(page, false);
    let n = 0;
    for (const lose of ["refused", "broken"] as const) {
      await page.evaluate((kind: LostAnswer) => {
        if (window.__eventDelivery) window.__eventDelivery.lose = kind;
      }, lose);
      for (let turn = 0; turn < 3; turn += 1) await turnReachesListener(page, agentId, n++);
      const state = await deliveryState(page);
      note(`${lose}: lost ${state.lost.join(" ")}, read ${state.sequences.length}, seen ${state.seen}`);
      if (!state.lost.includes(lose)) throw new Error(`No large answer was lost (${lose}).`);
      if (lose === "refused" && state.seen !== state.sequences.length)
        throw new Error(`The page read ${state.sequences.length} events and its listener saw ${state.seen}.`);
    }
    const { lost, seen, backwards } = await deliveryState(page);
    return { outcome: { eventsInOrder: backwards === 0, lost: lost.join(" ") }, evidence: { seen } };
  },
};

export const EVENT_MEMORY_SCENARIOS: Scenario[] = [eventMemory, eventListenerError, eventAnswerLost];

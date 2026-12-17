import { execFile } from "node:child_process";
import { promisify } from "node:util";
import { call, waitForReply } from "../harness/codebot";
import { type PageLike, type Scenario, type ScenarioReturn, Skipped } from "../harness/scenario";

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

declare global {
  interface Window {
    __eventMemory?: { snapshots: number; bytes: number; last: number; backwards: number };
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
    const known = new Set<string>();
    await call(page, "agent.sendMessage", {
      agentId,
      text: `go [big kb=${REPLY_KB} n=${n}]`,
      clientMessageId: crypto.randomUUID(),
    });
    await waitForReply(page, agentId, known, `n${n} `, Date.now(), 60_000);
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

export const EVENT_MEMORY_SCENARIOS: Scenario[] = [eventMemory];

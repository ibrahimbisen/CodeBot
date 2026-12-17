// Records the decoding direction of the event codecs (decodeTeamProtocolVNBaseCurrentEvent, decodeTeamProtocolV1CurrentEvent,
// createTeamProtocolVNEvent, decodeTeamProtocolVNCurrentEvent for v2 and v4..v8) into
// crates/team/tests/fixtures/adapter-events-decode.json. The sample path carries the version ("/event/v8").
// Run: NOPAD=1 MAX=14 bun crates/team/tests/ts/record-events-decode.ts
import { join } from "node:path";
import * as a2 from "../../../../packages/contracts/src/team-protocol/v2-adapter";
import * as a1 from "../../../../packages/contracts/src/team-protocol/v1-adapter";
import * as a4 from "../../../../packages/contracts/src/team-protocol/v4-base-adapter";
import * as a5 from "../../../../packages/contracts/src/team-protocol/v5-base-adapter";
import * as a6 from "../../../../packages/contracts/src/team-protocol/v6-base-adapter";
import * as a7 from "../../../../packages/contracts/src/team-protocol/v7-base-adapter";
import * as a8 from "../../../../packages/contracts/src/team-protocol/v8-base-adapter";
import * as w4 from "../../../../packages/contracts/src/team-protocol/v4-webrtc-adapter";
import * as w5 from "../../../../packages/contracts/src/team-protocol/v5-webrtc-adapter";
import * as w6 from "../../../../packages/contracts/src/team-protocol/v6-webrtc-adapter";
import * as w7 from "../../../../packages/contracts/src/team-protocol/v7-webrtc-adapter";
import * as w8 from "../../../../packages/contracts/src/team-protocol/v8-webrtc-adapter";
import { record, save, type FnTable } from "./adapter-lib";
import { X } from "./event-current-samples";
import type { Sample } from "./adapter-samples";

const ALL = ["browserSignIn", "browserVaultSkip", "uiBlocks", "subagents", "promptMultiSelect", "videoGeneration", "contextUsage", "backgroundWork", "subagentTurns", "usageTertiary", "usageGroups", "usageReadFailed", "agentPendingRuntime", "memoryChanges", "queueHold", "queueHoldSignIn", "errorLink"];
const ALL_OPTIONS: Record<string, boolean> = { preserveBrowserSecrets: true, ...Object.fromEntries(ALL.map((k) => [k, true])) };
const base: Record<string, any> = { 4: a4, 5: a5, 6: a6, 7: a7, 8: a8 };
const webrtc: Record<string, any> = { 4: w4, 5: w5, 6: w6, 7: w7, 8: w8 };
const versions = [2, 4, 5, 6, 7, 8];
const version = (sample: Sample) => Number(sample.path.slice("/event/v".length));
const J = (value: unknown) => JSON.stringify(value);
const frame = (payload: unknown) => ({ version: 2, type: "event", sequence: 3, payload });

// the shared samples carry placeholder reactions and a short sidebar order that the current validators refuse: make them valid here
const EMOJI = ["\u{1F44D}", "\u{2764}\u{FE0F}", "\u{1F389}"];
const LAYOUT = { revision: 3, sections: [{ id: "s1", name: "Work" }, { id: "s2", name: "Play", parentId: "s1" }], order: ["people", "s1", "unassigned", "s2"], agentAssignments: { "agent-1": "s1" }, agentOrder: ["agent-1", "agent-2"] };
const fix = (value: any, key = ""): any => {
  if (Array.isArray(value)) return value.map((item) => fix(item));
  if (value && typeof value === "object") {
    if (value.type === "sidebar-layout-changed") return { ...value, layout: LAYOUT };
    return Object.fromEntries(Object.entries(value).map(([k, v]) => [k, typeof v === "string" && (k === "reaction" || k === "emoji") ? EMOJI[v.length % 3] : fix(v, k)]));
  }
  return value;
};
const samples: Sample[] = [];
for (const n of versions) for (const sample of X) samples.push({ ...sample, value: fix(sample.value), id: `v${n} ${sample.id}`, path: `/event/v${n}` });

const decodeBase = (n: number, value: unknown) => (n === 2 ? a1.decodeTeamProtocolV1CurrentEvent(value) : base[n][`decodeTeamProtocolV${n}BaseCurrentEvent`](value));
const create = (n: number, value: unknown, options: Record<string, boolean>) =>
  n === 2 ? a2.createTeamProtocolV2Event(3, value, options) : webrtc[n][`createTeamProtocolV${n}Event`](3, value, options);
const decodeFrame = (n: number, payload: unknown) =>
  n === 2 ? a2.decodeTeamProtocolV2CurrentEvent(frame(payload) as any) : webrtc[n][`decodeTeamProtocolV${n}CurrentEvent`](frame(payload));

const table: FnTable = {
  toWire: (sample, value) => {
    const n = version(sample);
    const text = n === 2 ? a1.encodeTeamProtocolV1CurrentEvent(value as any, {}) : base[n][`encodeTeamProtocolV${n}BaseCurrentEvent`](value, ALL_OPTIONS);
    return text ?? J(value);
  },
  c: { req: {}, res: {} },
  // the host hands the WebRTC peer events in the wire key set ("botId"), so create* takes the wire form too
  w: {
    req: {},
    res: {
      dec: (s, v) => J(decodeBase(version(s), v)),
      frame: (s, v) => J(decodeFrame(version(s), v)),
      create: (s, v) => J(create(version(s), v, {})),
      createAll: (s, v) => J(create(version(s), v, version(s) === 2 ? { preserveSemanticTags: true } : ALL_OPTIONS)),
    },
  },
};
const out = record(table, Number(process.env.MAX ?? 14), samples);
save(join(import.meta.dir, "..", "fixtures", "adapter-events-decode.json"), { samples: out.samples, cases: out.cases });
console.log("samples", out.samples.length, "cases", out.cases.length);
for (const failed of out.failedBases.slice(0, 400)) console.log("BASE FAILS", failed);

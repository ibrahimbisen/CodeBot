// Records the current-shape event encoders of the base adapters v4..v8 into
// crates/team/tests/fixtures/adapter-events-current.json. Run: NOPAD=1 MAX=40 bun crates/team/tests/ts/record-events-current.ts
import { join } from "node:path";
import { toWireAgentKeys } from "../../../../packages/contracts/src/team-protocol/current-agent-keys";
import * as a4 from "../../../../packages/contracts/src/team-protocol/v4-base-adapter";
import * as a5 from "../../../../packages/contracts/src/team-protocol/v5-base-adapter";
import * as a6 from "../../../../packages/contracts/src/team-protocol/v6-base-adapter";
import * as a7 from "../../../../packages/contracts/src/team-protocol/v7-base-adapter";
import * as a8 from "../../../../packages/contracts/src/team-protocol/v8-base-adapter";
import { record, save, type FnTable } from "./adapter-lib";
import { X } from "./event-current-samples";

const table: FnTable = { toWire: (_s, v) => JSON.stringify(v), c: { req: {}, res: {} }, w: { req: {}, res: {} } };
const show = (r: unknown) => JSON.stringify(r);
const ALL = ["browserSignIn", "browserVaultSkip", "uiBlocks", "subagents", "promptMultiSelect", "videoGeneration", "contextUsage", "backgroundWork", "subagentTurns", "usageTertiary", "usageGroups", "usageReadFailed", "agentPendingRuntime", "memoryChanges", "queueHold", "queueHoldSignIn", "errorLink"];
const sets: Record<string, Record<string, boolean>> = {
  n: {}, tags: { preserveSemanticTags: true }, secrets: { preserveBrowserSecrets: true },
  all: { preserveBrowserSecrets: true, ...Object.fromEntries(ALL.map((k) => [k, true])) },
  allNoSignIn: { ...Object.fromEntries(ALL.map((k) => [k, true])), queueHoldSignIn: false },
};
for (const [n, adapter] of [[4, a4], [5, a5], [6, a6], [7, a7], [8, a8]] as const) {
  for (const [name, options] of Object.entries(sets)) {
    table.c.res[`v${n}.${name}`] = (_s, v) =>
      v === null || typeof v !== "object" || Array.isArray(v) ? "null" : show((adapter as any)[`encodeTeamProtocolV${n}BaseCurrentEvent`](v, options));
  }
}
void toWireAgentKeys;
const out = record(table, Number(process.env.MAX ?? 40), X);
save(join(import.meta.dir, "..", "fixtures", "adapter-events-current.json"), { samples: out.samples, cases: out.cases });
console.log("samples", out.samples.length, "cases", out.cases.length);
for (const failed of out.failedBases.slice(0, 40)) console.log("BASE FAILS", failed);

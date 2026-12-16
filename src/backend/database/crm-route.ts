// CODEBOT_RUST_DB_CRM: the CRM store, its source store and its agent view run on the Rust database only outside TS
// save steps (same rule as threads-route.ts and messaging-route.ts). The reads are statements (`db:crm.q`,
// `db:crm.find`); each write is one endpoint that runs the CRM rules whole in Rust (`db:crm.apply`, `propose`,
// `sourceInsert`, `sourceDelete`, `sourceApply`: crates/db/src/crm/writes.rs). Inside a TS save step all of it stays on TS.
import { type AreaRust, areaGoesToRust } from "./area-route";
import type { DatabaseCore } from "./database-core";

let rust: AreaRust | null = null;

/** `null` restores the TypeScript implementation everywhere. */
export function setCrmRust(next: AreaRust | null): void {
  rust = next;
}

export function crmGoesToRust(core: Pick<DatabaseCore, "connection">): AreaRust | null {
  return areaGoesToRust(rust, core);
}

// The ids of the Rust writes. In the app Rust makes them (random, as `newCrmId`). A test that compares both paths
// gives its id source here: the ids are taken from it in the order the TS code would take them (a pool that each
// write sends; Rust answers how many it used).
const ID_POOL = 256;
let idSource: (() => string) | null = null;
let idPool: string[] = [];

/** Tests only. `null`: Rust makes the ids. */
export function setCrmRustIds(next: (() => string) | null): void {
  idSource = next;
  idPool = [];
}

/** The ids to send with one Rust write; `undefined` when Rust makes them. */
export function crmRustIds(): string[] | undefined {
  if (idSource === null) return undefined;
  while (idPool.length < ID_POOL) idPool.push(idSource());
  return [...idPool];
}

/** After a Rust write that got ids: drops the ones it used. */
export function crmRustIdsUsed(count: number): void {
  idPool = idPool.slice(count);
}

// @vitest-environment node
// biome-ignore-all lint/nursery/noUnsafeTypeAssertion: replies are plain JSON.
// CODEBOT_RUST_DB_CRM: the CRM store, its source store and its agent view call the Rust helper only when the switch is
// on AND the TS connection is not inside a transaction. (a) on, outside: the reads reach Rust and give what the
// TypeScript statements give on the same file, `setState` writes the same row; (b) on, inside a TS transaction: TS
// runs (also the writes), no Rust call, no hang, rollback works; (c) off: nothing reaches Rust; (d) on, outside: each
// write is one Rust call (the CRM rules run in Rust) and the CRM ends with the rows and answers of the TypeScript
// writes, the same errors included; (e) the local date of a Rust write is the app's (two clocks around midnight).
// "recorded CRM reads" writes the same scripts as a fixture (crates/db/tests/slices_a/crm.json) that
// `crates/db/tests/slices_a.rs` replays without Node: the seeded rows, then every `db:crm.q` / `db:crm.find` call with
// the rows the TypeScript statement gave; and every write of (d) from an empty CRM, with the clock and the ids the
// TypeScript write used, its answer, and the tables. Run with CODEBOT_DB_WRITE_SLICE_FIXTURES=1 to write it; without
// it the test checks the file is current (this part needs no helper binary).
import { existsSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import type { DatabaseSync } from "node:sqlite";
import type { CrmChange } from "@codebot/contracts/ipc";
import { Effect } from "effect";
import { afterAll, afterEach, describe, expect, it, vi } from "vitest";
import { CodeBotDatabase } from "../../backend/codebot-database";
import { type CrmAgentChange, CrmAgentView, type FindParts, findStatement } from "../../backend/crm/crm-agent-view";
import { CrmError } from "../../backend/crm/crm-handle";
import {
  CrmSourceStore,
  type SourceBatch,
  type SourceCustomer,
  type SourceSkips,
} from "../../backend/crm/crm-source-store";
import { CrmStore, encodeCrmCursor, newCrmId, type RustCrmInput } from "../../backend/crm/crm-store";
import type { AreaStatements } from "../../backend/database/area-statements";
import { setCrmRust, setCrmRustIds } from "../../backend/database/crm-route";
import { databaseRow, databaseRows } from "../../backend/database/database-rows";
import { withTransaction } from "../../backend/database/sqlite-transaction";
import { createSyncRustDb, resolveMainDbBinary, type SyncRustDb } from "./db-sync";

// CRM ids come from `randomBytes(16)`: a counter here, so the recorded script is the same on every run.
const crmIds = vi.hoisted(() => ({ next: 0 }));
vi.mock("node:crypto", async (importOriginal) => {
  const original = await importOriginal<typeof import("node:crypto")>();
  return {
    ...original,
    randomBytes: (size: number) => Buffer.from(String(++crmIds.next).padStart(size * 2, "0"), "hex"),
  };
});

const binary = resolveMainDbBinary();
const FIXTURES = join(import.meta.dirname, "..", "..", "..", "crates", "db", "tests", "slices_a", "crm.json");
const PERSON = { kind: "person", id: "owner", name: "Owner" } as const;
const NOW = new Date("2026-06-15T12:00:00.000Z");

/** `setState` rounds: each starts from `SOURCE_START`, so a column the patch leaves alone shows too. One patch per
 * statement (`sourceState:<s|->:<k|->`). */
const SOURCE_START = {
  state: "error",
  errorCode: "permission",
  syncedAt: "2026-01-01T00:00:00.000Z",
  skipped: { currency: 9, interval: 9, limit: 9 },
} as const;
const SOURCE_PATCHES = [
  { state: "syncing", syncedAt: "2026-06-15T12:00:00.000Z", skipped: { currency: 1, interval: 2, limit: 3 } },
  { state: "ok", syncedAt: "2026-06-16T08:00:00.000Z" },
  { state: "syncing", skipped: { currency: 0, interval: 0, limit: 5 } },
  { state: "ok" },
] as const;

function id(result: unknown): string {
  const value = (result as { id?: unknown }).id;
  if (typeof value !== "string") throw new Error(`no id in ${JSON.stringify(result)}`);
  return value;
}

/** CRM data through the TS writes (each runs in `CrmStore.transaction`). */
function seed(store: CrmStore): { acme: string; beta: string; vip: string; source: string } {
  const apply = (change: CrmChange) => store.apply(change, PERSON);
  const vip = id(apply({ kind: "tag-create", label: "VIP" }));
  apply({ kind: "tag-create", label: "Late payer" });
  const trial = id(apply({ kind: "status-create", label: "Trial" }));
  const acme = id(
    apply({
      kind: "customer-create",
      customer: { name: "Acme GmbH", currency: "EUR", contactEmail: "Ada@Acme.example", tagIds: [vip] },
    }),
  );
  const beta = id(apply({ kind: "customer-create", customer: { name: "Beta Ltd", currency: "USD", statusId: trial } }));
  for (let index = 0; index < 4; index++)
    apply({ kind: "customer-create", customer: { name: `Customer ${index}`, currency: "USD", notes: `n${index}` } });
  const monthly = id(
    apply({
      kind: "plan-create",
      plan: { customerId: acme, name: "Support", amountMinor: 12_500, every: "month", startsOn: "2026-01-31" },
    }),
  );
  apply({ kind: "plan-end", planId: monthly, endsOn: "2026-09-30" });
  apply({
    kind: "payment-create",
    payment: { customerId: beta, label: "Consulting", amountMinor: 30_000, dueOn: "2026-06-01", method: "cash" },
  });
  apply({
    kind: "payment-create",
    payment: {
      customerId: beta,
      label: "Deposit",
      amountMinor: 5_000,
      dueOn: "2026-05-01",
      paidAt: "2026-05-02T09:30:00Z",
    },
  });
  apply({
    kind: "customer-update",
    customerId: acme,
    baseRevision: store.customerRecord(acme).revision,
    patch: { phone: "+90 555 000 00 00", notes: "met in Berlin" },
  });
  apply({ kind: "agent-access", agentIds: ["agent-1", "agent-2"] });
  apply({ kind: "private-fields", fields: ["notes", "phone"] });
  const view = new CrmAgentView(store);
  view.propose("agent-1", {
    threadId: "thread-1",
    reason: "Paid by wire",
    change: { kind: "customer-update", customerId: beta, patch: { contactName: "Bea" } },
  });
  const source = new CrmSourceStore(store).insert({
    kind: "stripe",
    testMode: true,
    accountLabel: "Test account",
    keyHint: "…1234",
  }).id;
  return { acme, beta, vip, source };
}

/** Every read of the three CRM modules that runs outside a TS transaction, each statement variant at least once
 * (the agent view's `plain` variants run when the test makes the dates private). */
function reads(store: CrmStore, ids: { acme: string; beta: string; vip: string; source: string }): unknown[] {
  const view = new CrmAgentView(store);
  const sources = new CrmSourceStore(store);
  const firstPayments = store.payments({ state: "open" });
  const openFrom = encodeCrmCursor(["2026-03-01", 1]);
  const paidBefore = encodeCrmCursor(["2027-01-01T00:00:00Z", 999]);
  const results: unknown[] = [
    store.overview(),
    store.customers({}),
    store.customers({ after: 2 }),
    store.customer(ids.acme),
    store.customerRecord(ids.beta),
    store.payments({ state: "open" }),
    store.payments({ state: "paid" }),
    store.payments({ state: "open", customerId: ids.acme }),
    store.activity({ customerId: ids.acme }),
    store.tags(),
    store.statuses(),
    store.privateFields(),
    store.sources(),
    store.source(ids.source),
    store.hasAgentAccess("agent-1"),
    store.hasAgentAccess("nobody"),
    store.tagIdsOf(ids.acme),
    store.tag(ids.vip),
    store.status("lead"),
    sources.openRefs(ids.source),
    store.payments({ state: "paid", customerId: ids.beta }),
    store.payments({ state: "open", after: openFrom }),
    store.payments({ state: "open", customerId: ids.acme, after: openFrom }),
    store.payments({ state: "paid", after: paidBefore }),
    store.payments({ state: "paid", customerId: ids.beta, after: paidBefore }),
    attempt(() => view.find("agent-1", {})),
    attempt(() => view.find("agent-1", { query: "acme" })),
    attempt(() => view.find("agent-1", { query: "#2" })),
    attempt(() => view.find("agent-1", { query: "berlin" })),
    attempt(() => view.find("agent-1", { payment: "late" })),
    attempt(() => view.find("agent-1", { payment: "open", limit: 1 })),
    attempt(() => view.find("agent-1", { status: "Trial" })),
    attempt(() => view.find("agent-1", { tag: "vip", cursor: "0" })),
    attempt(() => view.customer("agent-1", ids.acme)),
    attempt(() => view.customer("agent-1", ids.beta)),
    attempt(() => view.payments("agent-1", { state: "open" })),
    attempt(() => view.payments("agent-1", { state: "open", customerId: ids.acme })),
    attempt(() => view.payments("agent-1", { state: "late" })),
    attempt(() => view.payments("agent-1", { state: "late", customerId: ids.beta })),
    attempt(() => view.payments("agent-1", { state: "open", limit: 1 })),
    attempt(() => view.payments("agent-1", { state: "open", cursor: openFrom })),
    attempt(() => view.payments("agent-1", { state: "open", customerId: ids.acme, cursor: openFrom })),
    attempt(() => view.payments("agent-1", { state: "late", cursor: encodeCrmCursor(["2026-01-01", 0]) })),
    attempt(() =>
      view.payments("agent-1", { state: "late", customerId: ids.beta, cursor: encodeCrmCursor(["2026-01-01", 0]) }),
    ),
  ];
  const next = (firstPayments as { next: string | null }).next;
  if (next !== null) results.push(store.payments({ state: "open", after: next }));
  const firstActivity = store.activity({ customerId: ids.acme }) as { activity: { createdAt: string; id: string }[] };
  expect(firstActivity.activity.length).toBeGreaterThan(1);
  const newest = firstActivity.activity[0];
  if (newest !== undefined)
    results.push(store.activity({ customerId: ids.acme, after: encodeCrmCursor([newest.createdAt, newest.id]) }));
  for (const missing of [
    () => store.customer("nobody"),
    () => store.plan("nobody"),
    () => store.payment("nobody"),
    () => store.tag("nobody"),
    () => store.status("nobody"),
  ])
    results.push(errorOf(missing));
  return results;
}

const STRIPE_A: SourceCustomer = {
  ref: "stripe:cus_A",
  externalId: "cus_A",
  name: "Stripe A",
  email: "ada@acme.example",
  phone: "",
  currency: "EUR",
};
const STRIPE_B: SourceCustomer = {
  ref: "stripe:cus_B",
  externalId: "cus_B",
  name: "",
  email: "bob@new.example",
  phone: "+1 555 0100",
  currency: "USD",
};
const SUB_PRO = {
  ref: "stripe:sub_1",
  customer: STRIPE_B,
  name: "Pro",
  amountMinor: 9_900,
  currency: "USD",
  every: "month",
  startsOn: "2026-05-01",
  endsOn: null,
} as const;
const INVOICE_SETUP = {
  ref: "stripe:in_2",
  customer: STRIPE_A,
  planRef: null,
  label: "Setup",
  amountMinor: 20_000,
  currency: "EUR",
  dueOn: "2026-06-20",
  paidAt: null,
  removed: false,
} as const;
/** Links Acme by its e-mail, makes a customer, a plan, two payments; skips a plan without interval and one in the
 * wrong currency. */
const FIRST_BATCH: SourceBatch = {
  customers: [STRIPE_A, STRIPE_B],
  plans: [
    SUB_PRO,
    { ...SUB_PRO, ref: "stripe:sub_2", name: "Odd", amountMinor: 100, every: null },
    { ...SUB_PRO, ref: "stripe:sub_3", customer: STRIPE_A, name: "Euro", every: "year" },
  ],
  payments: [
    {
      ref: "stripe:in_1",
      customer: STRIPE_B,
      planRef: "stripe:sub_1",
      label: "Invoice 1",
      amountMinor: 9_900,
      currency: "USD",
      dueOn: "2026-05-01",
      paidAt: "2026-05-03T10:00:00.000Z",
      removed: false,
    },
    INVOICE_SETUP,
  ],
};
/** Ends the plan, removes the open payment. */
const SECOND_BATCH: SourceBatch = {
  customers: [],
  plans: [{ ...SUB_PRO, endsOn: "2026-12-31" }],
  payments: [{ ...INVOICE_SETUP, removed: true }],
};

/** A write's answer, or its error with the code and whether it is a `CrmError`. */
function written<T>(run: () => T): T | { error: string; code?: string; crm: boolean } {
  try {
    return run();
  } catch (error) {
    if (error instanceof CrmError) return { error: error.message, code: error.code, crm: true };
    return { error: error instanceof Error ? error.message : String(error), crm: false };
  }
}

/** Every write after `seed`: the person's changes and their errors, the three decisions (approve, reject, and the
 * errors a decision throws after its commit), the source store's insert, delete and two batches. */
function writes(store: CrmStore, ids: { acme: string; beta: string; vip: string; source: string }): unknown[] {
  const sources = new CrmSourceStore(store);
  const view = new CrmAgentView(store);
  const apply = (change: CrmChange) => written(() => store.apply(change, PERSON));
  const propose = (change: CrmAgentChange) =>
    written(() => view.propose("agent-2", { threadId: null, reason: "From the call", change }));
  const proposalId = (result: unknown): string => {
    if (typeof result !== "string") throw new Error(`no proposal: ${JSON.stringify(result)}`);
    return result;
  };
  const customers = store.customers({}) as { customers: { id: string; name: string }[] };
  const named = (name: string): string => {
    const found = customers.customers.find((customer) => customer.name === name);
    if (!found) throw new Error(`no customer ${name}`);
    return found.id;
  };
  const openOf = (customerId: string) =>
    (store.payments({ state: "open", customerId }) as { payments: { id: string; label: string }[] }).payments;
  const results: unknown[] = [
    apply({ kind: "tag-create", label: "VIP" }),
    apply({ kind: "customer-delete", customerId: "nobody" }),
    apply({ kind: "status-rename", statusId: "lead", label: "Prospect" }),
    apply({ kind: "proposal-decide", proposalId: "nobody", approve: true }),
  ];
  const seeded = (store.overview() as { proposals: { id: string }[] }).proposals[0];
  if (!seeded) throw new Error("no seeded proposal");
  results.push(apply({ kind: "proposal-decide", proposalId: seeded.id, approve: false }));
  const domain = propose({ kind: "customer-update", customerId: ids.acme, patch: { domain: "acme.example" } });
  results.push(domain, apply({ kind: "proposal-decide", proposalId: proposalId(domain), approve: true }));
  // The customer goes before the decision: the decision rejects it and throws `missing` after its commit.
  const gone = named("Customer 0");
  const contact = propose({ kind: "customer-update", customerId: gone, patch: { contactName: "Cy" } });
  results.push(contact, apply({ kind: "customer-delete", customerId: gone }));
  results.push(apply({ kind: "proposal-decide", proposalId: proposalId(contact), approve: true }));
  // Asked before Stripe owns Acme, decided after: rejected, `refused` after the commit.
  const linked = propose({ kind: "customer-update", customerId: ids.acme, patch: { stripeCustomerId: "cus_other" } });
  results.push(linked);
  results.push(written(() => sources.insert({ kind: "stripe", testMode: false, accountLabel: "x", keyHint: "…0000" })));
  const skips = { currency: 0, interval: 0, limit: 0 };
  results.push(
    written(() => sources.apply(ids.source, FIRST_BATCH, skips)),
    { ...skips },
  );
  results.push(apply({ kind: "proposal-decide", proposalId: proposalId(linked), approve: true }));
  const consulting = openOf(ids.beta).find((payment) => payment.label === "Consulting");
  const setup = openOf(ids.acme).find((payment) => payment.label === "Setup");
  if (!consulting || !setup) throw new Error("payments missing");
  const june = { amountMinor: 10_000, dueOn: "2026-06-01" };
  const july = { amountMinor: 20_000, dueOn: "2026-07-01" };
  results.push(
    apply({ kind: "payment-split", paymentId: consulting.id, parts: [{ ...june, amountMinor: 1 }, july] }),
    apply({ kind: "payment-split", paymentId: consulting.id, parts: [june, july] }),
    apply({ kind: "payment-update", paymentId: setup.id, patch: { label: "Mine now" } }),
  );
  const first = openOf(ids.beta)[0];
  if (!first) throw new Error("no open payment");
  results.push(apply({ kind: "payment-paid", paymentIds: [first.id], paidAt: "2026-06-15T09:00:00.000Z" }));
  const hosting = apply({
    kind: "plan-create",
    plan: { customerId: ids.beta, name: "Hosting", amountMinor: 1_500, every: "quarter", startsOn: "2026-02-28" },
  });
  results.push(hosting);
  const hostingId = id(hosting);
  results.push(
    apply({ kind: "plan-update", planId: hostingId, patch: { amountMinor: 2_000 } }),
    apply({ kind: "plan-delete", planId: hostingId }),
  );
  results.push(
    written(() => sources.apply(ids.source, SECOND_BATCH, skips)),
    { ...skips },
  );
  const trial = store.statuses().find((status) => status.label === "Trial");
  if (!trial) throw new Error("no Trial status");
  results.push(
    apply({ kind: "tag-delete", tagId: ids.vip }),
    apply({ kind: "status-delete", statusId: trial.id, replaceWith: "lead" }),
    written(() => sources.delete(ids.source)),
    written(() => sources.delete(ids.source)),
  );
  const live = written(() =>
    sources.insert({ kind: "stripe", testMode: false, accountLabel: "  Live account  ", keyHint: "…9999" }),
  );
  results.push(live);
  const again = { currency: 0, interval: 0, limit: 0 };
  results.push(
    written(() => sources.apply(id(live), FIRST_BATCH, again)),
    { ...again },
  );
  results.push(apply({ kind: "agent-access", agentIds: [] }), apply({ kind: "private-fields", fields: [] }));
  return results;
}

/** Every CRM table, all its rows (ordered by all columns, as the Rust replay orders them). */
function crmDump(connection: DatabaseSync): Record<string, unknown[]> {
  const tables: Record<string, unknown[]> = {};
  for (const table of CRM_TABLES) {
    const columns = connection
      .prepare(`PRAGMA table_info(${table})`)
      .all()
      .map((row) => String(row.name));
    tables[table] = plain(connection.prepare(`SELECT * FROM ${table} ORDER BY ${columns.join(", ")}`).all());
  }
  return tables;
}

function attempt<T>(run: () => T): T | { error: string } {
  try {
    return run();
  } catch (error) {
    return { error: error instanceof Error ? error.message : String(error) };
  }
}

function errorOf(run: () => unknown): string {
  try {
    run();
    return "no error";
  } catch (error) {
    return error instanceof Error ? error.message : String(error);
  }
}

describe.skipIf(!existsSync(binary))("CRM routing rule (CODEBOT_RUST_DB_CRM)", () => {
  const dirs: string[] = [];
  let helper: SyncRustDb | undefined;
  let calls: string[] = [];
  const ops = new Set<string>();
  const rust = {
    call: <T>(method: string, params?: unknown): T => {
      calls.push(method);
      const op = (params as { op?: unknown } | undefined)?.op;
      ops.add(typeof op === "string" ? op : method);
      if (!helper) throw new Error("no helper");
      return helper.call<T>(method, params);
    },
  };

  afterEach(() => {
    setCrmRust(null);
    setCrmRustIds(null);
    calls = [];
  });

  afterAll(() => {
    helper?.close();
    for (const dir of dirs) rmSync(dir, { recursive: true, force: true });
  });

  async function open(withHelper: boolean): Promise<CodeBotDatabase> {
    const dir = mkdtempSync(join(tmpdir(), "codebot-crm-route-"));
    dirs.push(dir);
    if (withHelper) {
      helper?.close();
      helper = createSyncRustDb({ binary, env: { CODEBOT_USER_DATA: dir, CODEBOT_RUST_DB_CRM: "1" } });
      helper.call("db:init", { userData: dir, appVersion: "test" });
    }
    const database = new CodeBotDatabase(dir);
    await Effect.runPromise(database.initialize());
    return database;
  }

  it("(a) on, outside a transaction: the reads run on Rust and equal the TypeScript statements", async () => {
    const database = await open(true);
    const store = new CrmStore({ database, now: () => NOW });
    const ids = seed(store);
    const ts = reads(store, ids);
    expect(calls).toEqual([]);

    setCrmRust(rust);
    const onRust = reads(store, ids);
    expect(onRust).toEqual(ts);
    expect(new Set(calls)).toEqual(new Set(["db:crm.q", "db:crm.find"]));

    // setState: each of its four statements writes the same row whether Rust or TypeScript runs it.
    const sources = new CrmSourceStore(store);
    for (const patch of SOURCE_PATCHES) {
      setCrmRust(null);
      sources.setState(ids.source, SOURCE_START);
      setCrmRust(rust);
      calls = [];
      expect(sources.setState(ids.source, patch)).toBe(true);
      expect(calls).toEqual(["db:crm.q"]);
      const written = store.source(ids.source);
      setCrmRust(null);
      sources.setState(ids.source, SOURCE_START);
      sources.setState(ids.source, patch);
      expect(store.source(ids.source)).toEqual(written);
    }
    setCrmRust(rust);
    calls = [];
    expect(sources.setState("nobody", { state: "ok" })).toBe(false);
    expect(calls).toEqual(["db:crm.q"]);

    // Dates private: the agent view switches to its `plain` statements and to the number cursor.
    setCrmRust(null);
    store.apply({ kind: "private-fields", fields: ["notes", "phone", "dates"] }, PERSON);
    const tsPlain = reads(store, ids);
    setCrmRust(rust);
    calls = [];
    expect(reads(store, ids)).toEqual(tsPlain);
    expect(new Set(calls)).toEqual(new Set(["db:crm.q", "db:crm.find"]));
    // Every statement of `crates/db/src/crm/mod.rs` ran on Rust at least once (`agentPayments:l:*:*:plain` cannot run:
    // the view refuses a late list when the dates are private).
    const variants = (prefix: string, ...parts: string[][]): string[] =>
      parts.reduce((names, part) => names.flatMap((name) => part.map((p) => `${name}:${p}`)), [prefix]);
    expect([...ops].sort()).toEqual(
      [
        ...["customerRecord", "customer", "plan", "payment", "status", "tag", "statuses", "tags", "privateFields"],
        "sources",
        ...["source", "hasAgentAccess", "tagIdsOf", "pendingProposals", "agentIds", "customersPage", "openRefs"],
        ...["customerActivity", "db:crm.find"],
        ...variants("paymentsPage", ["open", "paid"], ["c", "-"], ["a", "-"]),
        ...variants("activityPage", ["a", "-"]),
        ...variants("sourceState", ["s", "-"], ["k", "-"]),
        ...variants("customerPayments", ["open", "paid"], ["dates", "plain"]),
        ...variants("agentPayments", ["l", "-"], ["c", "-"], ["d", "-"], ["dates"]),
        ...variants("agentPayments", ["-"], ["c", "-"], ["n", "-"], ["plain"]),
      ].sort(),
    );
    database.close();
  });

  it("(b) on, inside a TS transaction: TypeScript runs the statements and the writes, rollback works", async () => {
    const database = await open(true);
    const store = new CrmStore({ database, now: () => NOW });
    const ids = seed(store);
    const baseRevision = store.customerRecord(ids.beta).revision;
    setCrmRust(rust);
    calls = [];
    // Outside a transaction a write is one Rust call.
    store.apply(
      { kind: "customer-update", customerId: ids.beta, baseRevision, patch: { domain: "beta.example" } },
      PERSON,
    );
    expect(calls).toEqual(["db:crm.apply"]);
    const before = store.customerRecord(ids.beta);
    const tags = store.tags();
    calls = [];
    // Inside a TS save step: the reads, `setState` and the writes run on TS (no wait on the lock) and roll back.
    expect(() =>
      withTransaction(database.connection, () => {
        expect(store.customerRecord(ids.beta).domain).toBe("beta.example");
        new CrmSourceStore(store).setState(ids.source, { state: "syncing" });
        store.apply({ kind: "tag-create", label: "Inside" }, PERSON);
        new CrmSourceStore(store).apply(ids.source, FIRST_BATCH, { currency: 0, interval: 0, limit: 0 });
        database.connection.prepare("UPDATE crm_customers SET domain = 'x' WHERE customer_id = ?").run(ids.beta);
        throw new Error("roll back");
      }),
    ).toThrow("roll back");
    expect(calls).toEqual([]);
    expect(store.customerRecord(ids.beta)).toEqual(before);
    expect(store.tags()).toEqual(tags);
    expect(calls).toEqual(["db:crm.q", "db:crm.q"]);
    database.close();
  });

  it("(c) off: nothing reaches Rust", async () => {
    const database = await open(false);
    const store = new CrmStore({ database, now: () => NOW });
    const ids = seed(store);
    reads(store, ids);
    new CrmSourceStore(store).setState(ids.source, { state: "ok" });
    writes(store, ids);
    expect(calls).toEqual([]);
    database.close();
  });

  it("(d) on, outside a transaction: each write is one Rust call and leaves the rows TypeScript leaves", async () => {
    crmIds.next = 0;
    const tsDatabase = await open(false);
    const tsStore = new CrmStore({ database: tsDatabase, now: () => NOW });
    const tsIds = seed(tsStore);
    const tsResults = writes(tsStore, tsIds);
    const tsRows = crmDump(tsDatabase.connection);
    tsDatabase.close();
    expect(calls).toEqual([]);

    const database = await open(true);
    crmIds.next = 0;
    setCrmRust(rust);
    setCrmRustIds(newCrmId);
    const store = new CrmStore({ database, now: () => NOW });
    const ids = seed(store);
    expect(ids).toEqual(tsIds);
    expect(writes(store, ids)).toEqual(tsResults);
    expect(crmDump(database.connection)).toEqual(tsRows);
    const writeCalls = calls.filter((method) => method !== "db:crm.q" && method !== "db:crm.find");
    expect(new Set(writeCalls)).toEqual(
      new Set(["db:crm.apply", "db:crm.propose", "db:crm.sourceInsert", "db:crm.sourceDelete", "db:crm.sourceApply"]),
    );
    // The errors came back as `CrmError`s with their codes, also those thrown after a decision's commit.
    const errors = tsResults.filter((result) => (result as { crm?: boolean }).crm === true);
    expect(errors.map((result) => (result as { code: string }).code)).toEqual([
      ...["refused", "missing", "refused", "missing", "missing", "refused", "refused", "refused", "refused"],
      "missing",
    ]);
    database.close();
  });

  it("(e) a Rust write takes the local date of the app (a plan that ends today, just before and after midnight)", async () => {
    // Local time: before midnight the plan is still running (Stripe's plan is kept), after it the plan has ended.
    for (const [now, plans] of [
      [new Date(2026, 6, 31, 23, 59, 30), 1],
      [new Date(2026, 7, 1, 0, 0, 30), 0],
    ] as const) {
      const ended: SourceBatch = { customers: [], plans: [{ ...SUB_PRO, endsOn: "2026-07-31" }], payments: [] };
      const run = (store: CrmStore) => {
        const sources = new CrmSourceStore(store);
        const source = sources.insert({ kind: "stripe", testMode: true, accountLabel: "Test", keyHint: "…1234" });
        return written(() => sources.apply(source.id, ended, { currency: 0, interval: 0, limit: 0 }));
      };
      crmIds.next = 0;
      const tsDatabase = await open(false);
      const tsResult = run(new CrmStore({ database: tsDatabase, now: () => now }));
      const tsRows = crmDump(tsDatabase.connection);
      tsDatabase.close();
      expect(tsRows.crm_plans).toHaveLength(plans);

      const database = await open(true);
      crmIds.next = 0;
      setCrmRust(rust);
      setCrmRustIds(newCrmId);
      calls = [];
      expect(run(new CrmStore({ database, now: () => now }))).toEqual(tsResult);
      expect(calls).toEqual(["db:crm.sourceInsert", "db:crm.sourceApply"]);
      expect(crmDump(database.connection)).toEqual(tsRows);
      setCrmRust(null);
      setCrmRustIds(null);
      database.close();
    }
  });
});

type Step =
  | { kind: "sql"; sql: string; params: (string | number | null)[] }
  | { kind: "call"; method: string; params: unknown; result: unknown }
  | { kind: "dump"; tables: Record<string, unknown[]> };

/** In the order of their foreign keys; the replay writes the TS rows again (`OR REPLACE`: the migration adds statuses). */
const CRM_TABLES = [
  "crm_counters",
  "crm_statuses",
  "crm_sources",
  "crm_source_ignored",
  "crm_customers",
  "crm_tags",
  "crm_customer_tags",
  "crm_plans",
  "crm_payments",
  "crm_activity",
  "crm_proposals",
  "crm_private_fields",
  "crm_agent_access",
];

const plain = <T>(value: T): T => JSON.parse(JSON.stringify(value ?? null));

/** The CRM reads of the routing test as a script: what TypeScript sent and what its statement returned. */
async function recordCrmReads(): Promise<{ name: string; steps: Step[] }> {
  crmIds.next = 0;
  const dir = mkdtempSync(join(tmpdir(), "codebot-crm-record-"));
  const database = new CodeBotDatabase(dir);
  await Effect.runPromise(database.initialize());
  try {
    const store = new CrmStore({ database, now: () => NOW });
    const ids = seed(store);
    const connection = database.connection;
    const steps: Step[] = [];
    for (const table of CRM_TABLES)
      for (const row of connection.prepare(`SELECT * FROM ${table}`).all()) {
        const columns = Object.keys(row);
        steps.push({
          kind: "sql",
          sql: `INSERT OR REPLACE INTO ${table} (${columns.join(", ")}) VALUES (${columns.map(() => "?").join(", ")})`,
          params: plain(Object.values(row)) as (string | number | null)[],
        });
      }
    const call = (method: string, params: unknown, result: unknown): void => {
      steps.push({ kind: "call", method, params: plain(params), result: plain(result) });
    };
    // The TS statements, each call written down with the arguments the Rust catalogue gets.
    const recording: AreaStatements = {
      all: (op, sql, args, rustArgs = args) => {
        const rows = connection.prepare(sql).all(...args);
        call("db:crm.q", { op, args: rustArgs }, rows);
        return databaseRows(rows);
      },
      get: (op, sql, args, rustArgs = args) => {
        const row = connection.prepare(sql).get(...args);
        call("db:crm.q", { op, args: rustArgs }, row);
        return databaseRow(row);
      },
      exec: (op, sql, args, rustArgs = args) => {
        const changes = Number(connection.prepare(sql).run(...args).changes);
        call("db:crm.q", { op, args: rustArgs }, changes);
        return changes;
      },
    };
    (store as { sql: AreaStatements }).sql = recording;
    setCrmRust({
      call: <T>(method: string, params?: unknown): T => {
        if (method !== "db:crm.find") throw new Error(`unexpected ${method}`);
        const statement = findStatement(params as FindParts);
        const rows = connection.prepare(statement.sql).all(...statement.values);
        call(method, params, rows);
        return rows as T;
      },
    });
    reads(store, ids);
    const sources = new CrmSourceStore(store);
    const sourceRow = (): void => {
      steps.push({
        kind: "dump",
        tables: { crm_sources: plain(connection.prepare("SELECT * FROM crm_sources").all()) },
      });
    };
    for (const patch of SOURCE_PATCHES) {
      sources.setState(ids.source, SOURCE_START);
      sources.setState(ids.source, patch);
      sourceRow();
    }
    sources.setState("nobody", { state: "ok" });
    // Dates private: the agent view's `plain` statements and number cursor.
    const hide = "INSERT INTO crm_private_fields (field) VALUES ('dates')";
    connection.prepare(hide).run();
    steps.push({ kind: "sql", sql: hide, params: [] });
    reads(store, ids);
    return { name: "crm-reads", steps };
  } finally {
    setCrmRust(null);
    database.close();
    rmSync(dir, { recursive: true, force: true });
  }
}

/** The writes of (d) as a script from an empty CRM: each TS write (`seed`, then `writes`) with the input of its Rust
 * endpoint (the clock and the ids the TS write took) and its answer; then every CRM table. */
async function recordCrmWrites(): Promise<{ name: string; steps: Step[] }> {
  crmIds.next = 0;
  const dir = mkdtempSync(join(tmpdir(), "codebot-crm-record-"));
  const database = new CodeBotDatabase(dir);
  await Effect.runPromise(database.initialize());
  const steps: Step[] = [];
  const idText = (count: number): string => Buffer.from(String(count).padStart(32, "0"), "hex").toString("hex");
  /** Runs one TS write and writes down the Rust call that does the same. */
  const recorded = <T>(method: string, params: RustCrmInput, run: () => T, extra?: () => { skips: SourceSkips }): T => {
    const first = crmIds.next;
    let reply: { result: T } | { error: { code: string; message: string } };
    const note = (): void => {
      const ids = Array.from({ length: crmIds.next - first }, (_, index) => idText(first + index + 1));
      steps.push({
        kind: "call",
        method,
        params: plain({ ...params, now: NOW.getTime(), ids }),
        result: plain({ ...reply, ...extra?.(), idsUsed: ids.length }),
      });
    };
    try {
      const result = run();
      reply = { result };
      note();
      return result;
    } catch (error) {
      if (!(error instanceof CrmError)) throw error;
      reply = { error: { code: error.code, message: error.message } };
      note();
      throw error;
    }
  };
  const store = CrmStore.prototype;
  const source = CrmSourceStore.prototype;
  const original = { apply: store.apply, propose: store.propose, insert: source.insert, delete: source.delete };
  const sourceApply = source.apply;
  store.apply = function (this: CrmStore, change, actor) {
    return recorded("db:crm.apply", { change, actor }, () => original.apply.call(this, change, actor));
  };
  store.propose = function (this: CrmStore, input) {
    return recorded("db:crm.propose", input, () => original.propose.call(this, input));
  };
  source.insert = function (this: CrmSourceStore, input) {
    return recorded("db:crm.sourceInsert", input, () => original.insert.call(this, input));
  };
  source.delete = function (this: CrmSourceStore, sourceId) {
    return recorded("db:crm.sourceDelete", { sourceId }, () => original.delete.call(this, sourceId));
  };
  source.apply = function (this: CrmSourceStore, sourceId, batch, skips) {
    const before = { ...skips };
    return recorded(
      "db:crm.sourceApply",
      { sourceId, batch, skips: before },
      () => sourceApply.call(this, sourceId, batch, skips),
      () => ({ skips: { ...skips } }),
    );
  };
  try {
    const crm = new CrmStore({ database, now: () => NOW });
    const ids = seed(crm);
    writes(crm, ids);
    steps.push({ kind: "dump", tables: crmDump(database.connection) });
    return { name: "crm-writes", steps };
  } finally {
    Object.assign(store, { apply: original.apply, propose: original.propose });
    Object.assign(source, { insert: original.insert, delete: original.delete, apply: sourceApply });
    database.close();
    rmSync(dir, { recursive: true, force: true });
  }
}

describe("recorded CRM reads and writes for the Rust replay (crates/db/tests/slices_a/crm.json)", () => {
  it("are current (or are written with CODEBOT_DB_WRITE_SLICE_FIXTURES=1)", async () => {
    const scenarios = [await recordCrmReads(), await recordCrmWrites()];
    const text = `${JSON.stringify(scenarios, null, 1)}\n`;
    if (process.env.CODEBOT_DB_WRITE_SLICE_FIXTURES === "1") {
      writeFileSync(FIXTURES, text);
      return;
    }
    expect(JSON.parse(readFileSync(FIXTURES, "utf8"))).toEqual(JSON.parse(text));
  });
});

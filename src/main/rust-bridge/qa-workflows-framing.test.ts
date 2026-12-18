// @vitest-environment node
// QA (QA-WT): JSON-lines framing between the app and the Rust helpers. serde_json writes U+2028 and U+2029 as raw
// characters (valid JSON), and node:readline ends a line at them as well as at "\n" and "\r". A reply that holds one is
// cut in two, neither half parses, and the request never settles. The core connection (`RustBridgeClient`, client.ts)
// splits at "\n" only and is not affected; the readline users are (`RustWorkflowsClient` in workflows.ts and the
// worker of db-sync.ts, which blocks the calling thread with `Atomics.wait` until its time-out).
import { existsSync, mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { afterAll, beforeAll, describe, expect, it } from "vitest";
import { RustAgentMemoryStore } from "./db-memory";
import { createSyncRustDb, resolveMainDbBinary, type SyncRustDb } from "./db-sync";
import { RustWorkflowsClient, resolveWorkflowsProbeBinary } from "./workflows";

const within = <T>(promise: Promise<T>, ms: number): Promise<T> =>
  Promise.race([
    promise,
    new Promise<never>((_, reject) => setTimeout(() => reject(new Error(`No reply in ${ms} ms.`)), ms)),
  ]);

const probe = resolveWorkflowsProbeBinary();
describe.skipIf(!existsSync(probe))("QA framing: RustWorkflowsClient (workflows-probe child)", () => {
  let client: RustWorkflowsClient | undefined;
  const fill = (text: string) => {
    client ??= new RustWorkflowsClient(probe);
    return client.request("workflows:answers.call", { fn: "fill", args: { text, values: [["title", "x"]] } });
  };
  afterAll(() => client?.stop());

  it("answers a template without line separators", async () => {
    await expect(within(fill("a {{title}} b"), 5000)).resolves.toBe("a x b");
  });

  // QA bug #4 (see 69bec9a41:docs/rust-migration/status/qa-workflows-team-services.md).
  it("answers a template that holds U+2028 or U+2029", async () => {
    await expect(within(fill("a\u2028{{title}}\u2029b"), 3000)).resolves.toBe("a\u2028x\u2029b");
  });
});

const mainDb = resolveMainDbBinary();
describe.skipIf(!existsSync(mainDb))("QA framing: synchronous Rust database helper (db-sync.ts)", () => {
  let dir = "";
  let db: SyncRustDb | undefined;
  let store: RustAgentMemoryStore;

  beforeAll(() => {
    dir = mkdtempSync(join(tmpdir(), "qa-wt-framing-"));
    db = createSyncRustDb({
      binary: mainDb,
      env: { CODEBOT_USER_DATA: dir, CODEBOT_RUST_DB_MEMORY: "1" },
      timeoutMs: 5000,
    });
    db.call("db:init", { userData: dir, appVersion: "test" });
    store = new RustAgentMemoryStore(db);
  });

  afterAll(() => {
    db?.close();
    rmSync(dir, { recursive: true, force: true });
  });

  it("saves and returns a memory without line separators", () => {
    expect(store.createManual("agent-1", "first line second line").text).toBe("first line second line");
  });

  // QA bug #4 (fixed by REV-BD: db-sync.ts ends reply lines at "\n" only): the reply line was cut at U+2028.
  it("saves and returns a memory that holds U+2028 (pasted text)", () => {
    expect(store.createManual("agent-1", "first line\u2028second line").text).toBe("first line\u2028second line");
  });

  it("answers calls whose reply holds no such character", () => {
    expect(store.list("agent-2")).toEqual([]);
  });

  // Every list of this agent's memories holds U+2028 from now on.
  it("lists the memories of the agent once such a memory is saved", () => {
    expect(store.list("agent-1").map((memory) => memory.text)).toEqual(
      expect.arrayContaining(["first line second line", "first line\u2028second line"]),
    );
  });
});

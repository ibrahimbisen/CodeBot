// @vitest-environment node
// QA-BD: the line-JSON link between TS (`RustBrowserHost`) and `codebot-browser-host`, checked against the real host
// binary. No browser is launched: every call below gets an error reply from the host, and the tests only look at
// whether a reply comes at all. The "QA bug #n" tests were tracked bugs, fixed by REV-BD
// (69bec9a41:docs/rust-migration/status/qa-browser-db.md).
import { chmodSync, existsSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { afterAll, describe, expect, it } from "vitest";
import { RustBrowserHost, resolveBrowserHostBinary } from "./browser";

const target = process.env.CARGO_TARGET_DIR ?? "";
const binary = resolveBrowserHostBinary({ CARGO_TARGET_DIR: target });
const built = target !== "" && existsSync(binary);

type Outcome = { settled: "reply"; message: string } | { settled: "none" };

/** How a call ended within `ms`: a reply (resolved or rejected; no browser runs, so it is an error) or nothing. */
function outcome(call: Promise<unknown>, ms: number): Promise<Outcome> {
  return Promise.race([
    call.then(
      () => ({ settled: "reply", message: "ok" }) as const,
      (error: unknown) =>
        ({ settled: "reply", message: error instanceof Error ? error.message : String(error) }) as const,
    ),
    new Promise<Outcome>((resolve) => setTimeout(() => resolve({ settled: "none" }), ms)),
  ]);
}

const hosts: RustBrowserHost[] = [];
const dirs: string[] = [];
afterAll(() => {
  for (const host of hosts) host.close();
  for (const dir of dirs) rmSync(dir, { recursive: true, force: true });
});

function startHost(program = binary): RustBrowserHost {
  const host = new RustBrowserHost(program);
  hosts.push(host);
  return host;
}

describe.skipIf(!built)("QA: browser host line transport", () => {
  // A string cut in the middle of an emoji (`.slice` counts UTF-16 units) holds a lone surrogate. JSON.stringify writes
  // it as `\ud83d`; serde_json refuses that escape, and main.rs skips a line it cannot parse without any reply.
  const LONE = "Cut emoji \uD83D";

  it("QA bug #6 (fixed): a call whose text holds a lone surrogate gets a reply", async () => {
    const host = startHost();
    expect(await outcome(host.pageContains("tab-1", LONE, 1_000), 3_000)).toMatchObject({ settled: "reply" });
  });

  describe.skipIf(process.platform === "win32")("host death (POSIX wrapper records the pid)", () => {
    function wrappedHost(): { host: RustBrowserHost; pid: () => number } {
      const dir = mkdtempSync(join(tmpdir(), "qa-browser-host-"));
      dirs.push(dir);
      const pidFile = join(dir, "pid");
      const script = join(dir, "host.sh");
      writeFileSync(script, `#!/bin/sh\necho $$ > '${pidFile}'\nexec '${binary}'\n`);
      chmodSync(script, 0o755);
      return { host: startHost(script), pid: () => Number(readFileSync(pidFile, "utf8").trim()) };
    }

    async function afterDeath(): Promise<{ before: Outcome; after: Outcome }> {
      const { host, pid } = wrappedHost();
      const before = await outcome(host.call("tabs"), 3_000);
      process.kill(pid(), "SIGKILL");
      await new Promise((resolve) => setTimeout(resolve, 300));
      return { before, after: await outcome(host.call("tabs"), 3_000) };
    }

    it("QA bug #7 (fixed): a call made after the host process died is rejected (or the host is restarted)", async () => {
      const { after } = await afterDeath();
      expect(after.settled).toBe("reply");
    });
  });
});

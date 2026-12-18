// @vitest-environment node
// QA-BD: snapshots of a hosted page (CODEBOT_RUST_BROWSER_PAGES) against the real host and the test Chrome (never the
// user's browser), with the obvious test card 4242 4242 4242 4242 and local http pages only. They are compared with
// what the TS engine guarantees: `BrowserCdpEngine.snapshot` hides a filled card in every string of the snapshot
// (`CardValueScrub.snapshot`, title and URL included; `pageStatus` too) and bounds the whole serialized snapshot to
// 128 KiB (`boundSerializedSnapshot`). Skipped when the host binary or the test Chrome is missing.
// The "QA bug #n" tests were tracked bugs, fixed by REV-BD (69bec9a41:docs/rust-migration/status/qa-browser-db.md).
import { existsSync, mkdtempSync, rmSync } from "node:fs";
import { createServer, type Server } from "node:http";
import { tmpdir } from "node:os";
import { join } from "node:path";
import type { BrowserDiagnosticEntry, BrowserSnapshot } from "@codebot/contracts/ipc";
import { Effect } from "effect";
import { afterEach, describe, expect, it } from "vitest";
import type { BrowserCdpEngine, SnapshotContext } from "../../backend/browser-cdp";
import { CardValueScrub } from "../../backend/browser-cdp-snapshot";
import { type RustPageRoute, routeEngine } from "../../backend/browser-rust-pages";
import { RustBrowserHost, resolveBrowserHostBinary } from "./browser";

const target = process.env.CARGO_TARGET_DIR ?? "";
const binary = resolveBrowserHostBinary({ CARGO_TARGET_DIR: target });
const chromeRoot = join(process.env.CB_BROWSER_ROOT ?? "/nonexistent", "chrome");
const built = target !== "" && existsSync(binary);
const hasChrome = existsSync(join(chromeRoot, "158.0.8127.107"));

const NUMBER = "4242 4242 4242 4242";
const DIGITS = "4242424242424242";
const CARD_PAGE = `<!doctype html><meta charset=utf-8><title>Card ${NUMBER} saved</title><p>Thank you</p>`;
/** 64 fields with 2,000-character values: the elements alone fill the 128 KiB budget. */
const LONG_PAGE = `<!doctype html><meta charset=utf-8><title>Long</title><form>${Array.from(
  { length: 64 },
  (_, index) => `<input aria-label="Field ${index}" value="${"v".repeat(2_000)}">`,
).join("")}</form>`;
/** `MAX_SERIALIZED_SNAPSHOT_BYTES` of browser-cdp-snapshot.ts. */
const SNAPSHOT_LIMIT = 128 * 1024;

let cleanup: (() => Promise<void>) | undefined;
afterEach(async () => {
  await cleanup?.();
  cleanup = undefined;
});

/** A hosted tab on a local page, and the routed engine with a TS `CardValueScrub` standing in for the TS engine. */
async function hostedPage(page: string, path: string) {
  const dir = mkdtempSync(join(tmpdir(), "qa-browser-pages-"));
  const server: Server = createServer((_request, response) => {
    response.writeHead(200, { "content-type": "text/html" });
    response.end(page);
  });
  await new Promise<void>((resolve) => server.listen(0, "127.0.0.1", resolve));
  const address = server.address();
  const port = address && typeof address === "object" ? address.port : 0;
  process.env.CODEBOT_BROWSER_TESTS = "1";
  const host = new RustBrowserHost(binary);
  cleanup = async () => {
    await host.closeBrowser().catch(() => undefined);
    host.close();
    server.close();
    rmSync(dir, { recursive: true, force: true });
  };
  await host.launch({ profile: join(dir, "profile"), chromeRoot, headless: true, downloadDir: join(dir, "downloads") });
  const url = `http://127.0.0.1:${port}${path}`;
  const { tabId } = await host.openTab(url);
  await host.navigate(tabId, url, "load", 20_000);
  const scrub = new CardValueScrub();
  const inner = {
    forContents: () => inner,
    rememberCard: (number: string, code: string) => scrub.add(number, code),
    scrubText: (text: string) => scrub.text(text),
  };
  const route: RustPageRoute = {
    host,
    hostTabId: () => tabId,
    state: () => ({ document: 1, secret: false, httpSignIn: false }),
    documentChanged: () => {},
    // biome-ignore lint/nursery/noUnsafeTypeAssertion: no image is made in this test.
    createImage: (png) => ({ png }) as never,
  };
  // biome-ignore lint/nursery/noUnsafeTypeAssertion: a stub with the engine members the hosted snapshot reads.
  const engine = routeEngine(inner as unknown as BrowserCdpEngine, route);
  const snapshot = async (diagnostics: BrowserDiagnosticEntry[] = []): Promise<BrowserSnapshot> => {
    const context = {
      tabId: "tab-1",
      revision: 1,
      environment: { viewport: { width: 1280, height: 800 } },
      diagnostics,
      actions: [],
      deadline: Date.now() + 20_000,
      // biome-ignore lint/nursery/noUnsafeTypeAssertion: the hosted snapshot reads only these members.
    } as unknown as SnapshotContext;
    return (await Effect.runPromise(engine.snapshot(context))).snapshot;
  };
  return { host, tabId, scrub, inner, engine, snapshot };
}

async function readFilledCardPage() {
  const page = await hostedPage(CARD_PAGE, `/receipt?card=${DIGITS}`);
  // What `fillHostedCard` does once the card is typed: the TS engine and the host both learn the card.
  page.inner.rememberCard(NUMBER, "123");
  await page.host.cardFilled(page.tabId, NUMBER, "123");
  const snapshot = await page.snapshot();
  const status = await Effect.runPromise(page.engine.pageStatus());
  const raw = await page.host.location(page.tabId);
  const hostSnapshot = await page.host.snapshot(page.tabId, true);
  return {
    /** What the TS engine reports for the same strings. */
    expected: { title: page.scrub.text(raw.title), url: page.scrub.text(raw.url) },
    snapshot,
    status: { title: status.title, url: status.url },
    hostSnapshotTitle: hostSnapshot.title ?? "",
  };
}

/** A large form plus ten console errors of 500 characters (TS puts up to 20 recent diagnostics in every snapshot). */
async function longPageBytes(): Promise<{ bytes: number; truncated: boolean; diagnostics: number }> {
  const page = await hostedPage(LONG_PAGE, "/long");
  const diagnostics: BrowserDiagnosticEntry[] = Array.from({ length: 10 }, (_, index) => ({
    timestamp: "2026-12-09T10:00:00.000Z",
    kind: "console",
    level: "error",
    message: `${index} ${"e".repeat(500)}`,
  }));
  const snapshot = await page.snapshot(diagnostics);
  return {
    bytes: Buffer.byteLength(JSON.stringify(snapshot)),
    truncated: snapshot.truncated,
    diagnostics: snapshot.diagnostics.length,
  };
}

describe.skipIf(!built || !hasChrome)("QA: snapshots of a hosted page", () => {
  it("QA bug #8 (fixed): snapshot and page status hide the filled card in title and URL, as the TS engine does", async () => {
    const reads = await readFilledCardPage();
    expect(reads.snapshot.title).toBe(reads.expected.title);
    expect(reads.snapshot.url).toBe(reads.expected.url);
    expect(reads.status).toEqual(reads.expected);
  }, 60_000);

  it("QA bug #9 (fixed): the whole serialized snapshot stays within 128 KiB, as boundSerializedSnapshot keeps it", async () => {
    const read = await longPageBytes();
    expect(read.bytes).toBeLessThanOrEqual(SNAPSHOT_LIMIT);
  }, 60_000);
});

import { describe, expect, it } from "vitest";
import { getRoutes, passiveRoutes, readRoutes, readTable, scanRoutes } from "./server-connection-e2e/routes";

// The inventory of the routes for the test of the server connection. A new route in the Rust code must get a tag in
// `scripts/server-connection-e2e/routes.known.json`: "read" (the connection test sends it as each role),
// "write" (it is not sent) or "skip". Run `bun scripts/server-connection-e2e/routes-update.ts` to add the new ones.
describe("the routes of the server connection test", () => {
  const found = scanRoutes();
  const table = readTable();

  it("tags every route of the code", () => {
    const missing = [...found.keys()].filter((path) => !(path in table)).sort();
    expect(missing, "routes without a tag: run routes-update.ts, then check the tag of each").toEqual([]);
  });

  it("has no tag for a route that the code does not have", () => {
    const stale = Object.keys(table).filter((path) => !found.has(path));
    expect(stale, "tags of removed routes: run routes-update.ts").toEqual([]);
  });

  it("reads every passive route of the host and every GET route", () => {
    const reads = new Set(readRoutes(table));
    const notRead = [...passiveRoutes(), ...getRoutes()].filter((path) => table[path] === "write" && !reads.has(path));
    // A passive route that a person tagged "write" is a report or a change: say why in `routes.notes` below.
    const unexplained = notRead.filter((path) => !EXPLAINED_WRITES.has(path));
    expect(unexplained).toEqual([]);
  });

  it("has a read table that is not empty", () => {
    expect(readRoutes(table).length).toBeGreaterThan(150);
  });
});

/** Passive or GET routes that change state (a registration, a focus report, a run): the test does not send them. */
const EXPLAINED_WRITES = new Set([
  "/v1/live-activity/registration",
  "/v1/live-activity/registration/remove",
  "/v1/push-notifications/android-registration",
  "/v1/push-notifications/android-registration/remove",
  "/v1/push-notifications/registration",
  "/v1/push-notifications/registration/remove",
  "/v1/workflows/run",
  "/v1/client/activity",
  "/v1/client/focus",
  "/v1/browser/preview",
  "/v1/instance-transfer/summary",
  "/v1/admin/mcp-servers/sign-in/status",
  "/v1/admin/sign-in-relay/status",
  "/v1/admin/providers/host-sign-in/status",
  "/v1/admin/providers/accounts/sign-in/status",
  "/v1/admin/providers/accounts/code/status",
  "/v1/admin/connectors/whatsapp/link/state",
]);

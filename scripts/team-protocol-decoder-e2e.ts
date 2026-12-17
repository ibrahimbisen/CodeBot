import assert from "node:assert/strict";
import { mkdir, readFile, writeFile } from "node:fs/promises";
import { resolve } from "node:path";
import { decodeServerAuditLog } from "@codebot/contracts/ipc";
import {
  createTeamProtocolV2Event,
  decodeTeamProtocolSupportV1,
  decodeTeamProtocolSupportV9,
  decodeTeamProtocolSupportV10,
  decodeTeamProtocolV1Event,
  decodeTeamProtocolV1HttpRequest,
  decodeTeamProtocolV2CurrentEvent,
  decodeTeamProtocolV3CurrentHttpRequest,
  TEAM_PROTOCOL_V1,
  TEAM_PROTOCOL_V3,
} from "@codebot/contracts/team-protocol";
import { TEAM_PROTOCOL_CAPABILITY_LIMITS } from "@codebot/contracts/team-protocol/capability-limits";
import { isTeamCurrentCapability } from "@codebot/contracts/team-protocol/current";
import { optionalTeamEvent } from "@codebot/contracts/team-protocol/optional-events";
import { optionalRouteCodec } from "@codebot/contracts/team-protocol/optional-routes";
import {
  PROJECT_SHARING_CAPABILITY,
  PROJECT_SHARING_ROUTES,
} from "@codebot/contracts/team-protocol/project-sharing-v1";
import { SERVER_AUDIT_ROUTES } from "@codebot/contracts/team-protocol/server-audit-v1";
import { decodeTeamProtocolV4BaseCurrentHttpRequest } from "../packages/contracts/src/team-protocol/v4-base-adapter";
import { decodeTeamProtocolV5BaseCurrentHttpRequest } from "../packages/contracts/src/team-protocol/v5-base-adapter";
import {
  decodeTeamProtocolV6BaseEvent,
  decodeTeamProtocolV6BaseHttpRequest,
} from "../packages/contracts/src/team-protocol/v6-base";
import {
  decodeTeamProtocolV7BaseEvent,
  decodeTeamProtocolV7BaseHttpRequest,
} from "../packages/contracts/src/team-protocol/v7-base";
import {
  decodeTeamProtocolV8BaseEvent,
  decodeTeamProtocolV8BaseHttpRequest,
} from "../packages/contracts/src/team-protocol/v8-base";
import {
  decodeTeamCapabilitiesV10,
  TEAM_PROTOCOL_V10,
  TEAM_PROTOCOL_V10_ABSENT_LIMIT,
} from "../packages/contracts/src/team-protocol/v10";

const ROOT = resolve(import.meta.dirname, "..");
const FIXTURE_PATH = resolve(ROOT, "packages/contracts/src/team-protocol/fixtures/decoder-edge-cases.json");
const REPORT_PATH = resolve(ROOT, ".codebot-build/team-protocol-decoder-e2e/report.json");
const fixture = JSON.parse(await readFile(FIXTURE_PATH, "utf8"));

const steps: { name: string; passed: boolean; error?: string }[] = [];

function step(name: string, run: () => void): void {
  try {
    run();
    steps.push({ name, passed: true });
  } catch (error) {
    steps.push({ name, passed: false, error: error instanceof Error ? error.message : String(error) });
  }
}

function oversized(length: number): string[] {
  return Array.from({ length }, (_, index) => `capability-${index}`);
}

step("all released protocols are represented", () => {
  const released = Object.keys(TEAM_PROTOCOL_CAPABILITY_LIMITS).map(Number);
  assert.equal(released[0], TEAM_PROTOCOL_V1);
  assert.ok(released.includes(TEAM_PROTOCOL_V3));
  assert.equal(Math.max(...released), TEAM_PROTOCOL_V10);
  assert.deepEqual(
    released,
    Array.from({ length: TEAM_PROTOCOL_V10 }, (_, index) => index + 1),
  );
});

step("protocol 1 event ignores unknown optional fields", () => {
  assert.deepEqual(decodeTeamProtocolV1Event(fixture.event), {
    kind: "known",
    event: { type: "conversation-invalidated", botId: "agent-1", revision: 7 },
  });
});

step("protocol 2 event round trips", () => {
  const frame = createTeamProtocolV2Event(42, fixture.event);
  assert.equal(decodeTeamProtocolV2CurrentEvent(frame).status, "known");
});

step("protocol 3 rejects malformed duplicate requests", () => {
  assert.throws(() => decodeTeamProtocolV3CurrentHttpRequest("POST", "/v1/agents/agent-1/duplicate", {}));
});

step("provider-aware protocols round trip a valid request", () => {
  const route = "PATCH";
  const path = "/v1/agents/agent-1";
  assert.deepEqual(decodeTeamProtocolV4BaseCurrentHttpRequest(route, path, { provider: "codex" }), {
    provider: "codex",
  });
  assert.deepEqual(decodeTeamProtocolV5BaseCurrentHttpRequest(route, path, { provider: "codex" }), {
    provider: "codex",
  });
  assert.deepEqual(decodeTeamProtocolV6BaseHttpRequest(route, path, { provider: "cursor" }), { provider: "cursor" });
  assert.deepEqual(decodeTeamProtocolV7BaseHttpRequest(route, path, { provider: "pi" }), { provider: "pi" });
  assert.deepEqual(
    decodeTeamProtocolV8BaseHttpRequest(route, path, fixture.providerAwareRequest),
    fixture.providerAwareRequest,
  );
});

step("provider-aware event keeps unknown event optional data compatible", () => {
  assert.deepEqual(decodeTeamProtocolV6BaseEvent(fixture.event), {
    kind: "known",
    event: { type: "conversation-invalidated", botId: "agent-1", revision: 7 },
  });
  assert.deepEqual(decodeTeamProtocolV7BaseEvent(fixture.unknownEvent), { kind: "unknown", type: "future-event" });
  assert.deepEqual(decodeTeamProtocolV8BaseEvent(fixture.providerAwareEvent), {
    kind: "known",
    event: { type: "team-direct-typing", senderMemberId: "member-1", recipientMemberId: "member-2", typing: true },
  });
});

step("protocol 9 and 10 support responses decode", () => {
  assert.deepEqual(decodeTeamProtocolSupportV9(fixture.support).protocol, { minimum: 1, maximum: 10 });
  const decoded = decodeTeamProtocolSupportV10({ ...fixture.support, ...fixture.v10 });
  assert.deepEqual(decoded.absent, fixture.v10.absent);
});

step("project sharing event decodes and drops unknown fields", () => {
  const event = { type: "project-sharing-changed", projectId: "project-1" };
  assert.deepEqual(optionalTeamEvent({ ...event, names: ["left out"] }), event);
  assert.throws(() => optionalTeamEvent({ type: "project-sharing-changed" }));
  assert.ok(isTeamCurrentCapability(PROJECT_SHARING_CAPABILITY));
});

step("project sharing routes decode the request, the answer and an error", () => {
  const request = { input: { projectId: "project-1" } };
  for (const path of Object.values(PROJECT_SHARING_ROUTES)) {
    const codec = optionalRouteCodec(path);
    assert.ok(codec, `${path} has no codec.`);
    assert.deepEqual(codec.request({ ...request, extra: 1 }), request);
    assert.throws(() => codec.request({}));
    assert.deepEqual(codec.response(200, {}), {});
    assert.deepEqual(codec.response(409, { error: "stale", extra: 1 }), { error: "stale" });
  }
});

step("project sharing audit kinds decode on the wire", () => {
  const name = { id: "x", name: "X" };
  const changes = [
    { kind: "project-shared", project: name, member: null, level: "view", chats: "picked" },
    { kind: "project-share-level", project: name, member: name, from: "view", to: "manage" },
    { kind: "project-share-chats", project: name, member: name, chats: "picked", added: 2, removed: 0 },
    { kind: "project-unshared", project: name, member: null },
    { kind: "project-left", project: name, member: name },
    { kind: "project-trust", project: name },
  ];
  const log = {
    entries: changes.map((change, index) => ({ id: `e${index}`, at: "2026-12-17T10:00:00.000Z", actor: null, change })),
  };
  assert.deepEqual(optionalRouteCodec(SERVER_AUDIT_ROUTES.read)?.response(200, log), log);
  assert.deepEqual(decodeServerAuditLog(log), log);
});

step("malformed known fields fail closed", () => {
  assert.deepEqual(decodeTeamProtocolV1Event(fixture.malformedEvent), {
    kind: "invalid",
    type: "conversation-invalidated",
  });
  assert.throws(() => decodeTeamProtocolV1HttpRequest("POST", "/v1/invitations/preview", { inviteToken: 7 }));
  assert.throws(() => decodeTeamProtocolSupportV1({ ...fixture.support, protocol: { minimum: "1", maximum: 10 } }));
});

step("capability and absent lists enforce released limits", () => {
  assert.throws(() =>
    decodeTeamProtocolSupportV1({
      ...fixture.support,
      capabilities: oversized(TEAM_PROTOCOL_CAPABILITY_LIMITS[1] + 1),
    }),
  );
  assert.throws(() =>
    decodeTeamProtocolSupportV9({
      ...fixture.support,
      capabilities: oversized(TEAM_PROTOCOL_CAPABILITY_LIMITS[9] + 1),
    }),
  );
  assert.equal(
    decodeTeamCapabilitiesV10(fixture.v10.capabilities, oversized(TEAM_PROTOCOL_V10_ABSENT_LIMIT)).absent.length,
    TEAM_PROTOCOL_V10_ABSENT_LIMIT,
  );
  assert.throws(() =>
    decodeTeamCapabilitiesV10(fixture.v10.capabilities, oversized(TEAM_PROTOCOL_V10_ABSENT_LIMIT + 1)),
  );
});

await mkdir(resolve(ROOT, ".codebot-build/team-protocol-decoder-e2e"), { recursive: true });
const failed = steps.filter((entry) => !entry.passed);
await writeFile(REPORT_PATH, `${JSON.stringify({ passed: failed.length === 0, steps }, null, 2)}\n`);
for (const entry of failed) process.stderr.write(`FAIL ${entry.name}: ${entry.error}\n`);
if (failed.length > 0) process.exitCode = 1;

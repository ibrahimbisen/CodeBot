import { isIdentifier } from "../ipc-bounded-values";
import { isDynamicRecord, isString } from "../runtime-values";

export const GUEST_CAPABILITY = "guest-v1";

export const GUEST_STORED_FILE = "codebot-guests-v1.json";

export const GUEST_FILE_VERSION = 1;

export const GUEST_PENDING_INVITE_DAYS = 14;

export const GUEST_ROUTES = {
  invite: "/v1/guests/invite",
  list: "/v1/guests/list",
  grant: "/v1/guests/grant",
  revoke: "/v1/guests/revoke",
  promote: "/v1/guests/promote",
} as const;

export type GuestGrant = { kind: "project"; projectId: string } | { kind: "chat"; channelId: string };

export interface GuestRecord {
  memberId: string;
  email: string;
  grants: GuestGrant[];
  since: string;
  invitedBy: string;
}

export interface PendingGuestInvite {
  email: string;
  grants: GuestGrant[];
  expiresAt: string;
  invitedBy: string;
}

export interface GuestFile {
  version: typeof GUEST_FILE_VERSION;
  guests: GuestRecord[];
  pending: PendingGuestInvite[];
}

export const GUEST_ROUTE_RULES = [
  "ownProfile",
  "project",
  "agent",
  "chat",
  "attachment",
  "pushRegistration",
  "people",
] as const;

export const GUEST_EVENT_RULES = ["serverName", "project", "agent", "chat"] as const;

export const GUEST_ENFORCEMENTS = ["own", "grant", "filter", "grantAndFilter"] as const;

export type GuestRouteRule = (typeof GUEST_ROUTE_RULES)[number];

export type GuestEventRule = (typeof GUEST_EVENT_RULES)[number];

export type GuestEnforcement = (typeof GUEST_ENFORCEMENTS)[number];

export interface GuestRouteRow {
  method: string;
  path: string;
  rule: GuestRouteRule;
  enforce: GuestEnforcement;
  planned?: true;
  bodyField?: string;
  allow?: string[];
}

export interface GuestEventRow {
  type: string;
  rule: GuestEventRule;
  enforce: GuestEnforcement;
  planned?: true;
}

export interface GuestUpgradeRow {
  path: string;
  rule: "events";
}

export interface GuestScope {
  version: 1;
  rules: Record<string, string>;
  routes: GuestRouteRow[];
  events: GuestEventRow[];
  upgrades: GuestUpgradeRow[];
}

export const GUEST_ROUTE_DECISIONS = ["closed", "public", "open"] as const;

export const GUEST_EVENT_DECISIONS = ["closed", "open"] as const;

export const GUEST_SEND_DECISIONS = ["byEvent", "closed"] as const;

export const GUEST_UPGRADE_DECISIONS = ["closed", "open", "refused", "clientSide", "helper"] as const;

export const GUEST_PUSH_DECISIONS = ["closed", "local", "wiring"] as const;

export type GuestRouteDecision = (typeof GUEST_ROUTE_DECISIONS)[number];

export interface GuestDecisions {
  version: 1;
  routes: Record<string, GuestRouteDecision>;
  planned: Record<string, GuestRouteDecision>;
  instances: Record<string, string>;
  events: Record<string, (typeof GUEST_EVENT_DECISIONS)[number]>;
  plannedEvents: Record<string, (typeof GUEST_EVENT_DECISIONS)[number]>;
  sends: {
    ts: Record<string, (typeof GUEST_SEND_DECISIONS)[number]>;
    rust: Record<string, (typeof GUEST_SEND_DECISIONS)[number]>;
  };
  upgradeFiles: Record<string, (typeof GUEST_UPGRADE_DECISIONS)[number]>;
  upgradePaths: Record<string, (typeof GUEST_UPGRADE_DECISIONS)[number]>;
  pushFiles: Record<string, (typeof GUEST_PUSH_DECISIONS)[number]>;
}

function oneOf<const Values extends readonly string[]>(values: Values, value: unknown): value is Values[number] {
  return isString(value) && values.some((item) => item === value);
}

function normalizedEmail(value: unknown): string | null {
  if (!isString(value)) return null;
  const email = value.trim().toLowerCase();
  return email.length > 0 && email.length <= 320 && email.includes("@") ? email : null;
}

function validTime(value: unknown): value is string {
  return isString(value) && Number.isFinite(Date.parse(value));
}

function decodeGrant(value: unknown): GuestGrant | null {
  if (!isDynamicRecord(value)) return null;
  if (value.kind === "project" && isIdentifier(value.projectId)) return { kind: "project", projectId: value.projectId };
  if (value.kind === "chat" && isIdentifier(value.channelId)) return { kind: "chat", channelId: value.channelId };
  return null;
}

function decodeGrants(value: unknown): GuestGrant[] | null {
  if (!Array.isArray(value)) return null;
  const grants: GuestGrant[] = [];
  for (const item of value) {
    const grant = decodeGrant(item);
    if (!grant) return null;
    grants.push(grant);
  }
  return grants;
}

function decodeGuestRecord(value: unknown): GuestRecord | null {
  if (!isDynamicRecord(value)) return null;
  const email = normalizedEmail(value.email);
  const grants = decodeGrants(value.grants);
  if (!isIdentifier(value.memberId) || !email || !grants || !validTime(value.since) || !isIdentifier(value.invitedBy))
    return null;
  return { memberId: value.memberId, email, grants, since: value.since, invitedBy: value.invitedBy };
}

function decodePendingInvite(value: unknown): PendingGuestInvite | null {
  if (!isDynamicRecord(value)) return null;
  const email = normalizedEmail(value.email);
  const grants = decodeGrants(value.grants);
  if (!email || !grants || !validTime(value.expiresAt) || !isIdentifier(value.invitedBy)) return null;
  return { email, grants, expiresAt: value.expiresAt, invitedBy: value.invitedBy };
}

export function decodeGuestFile(value: unknown): GuestFile | null {
  if (!isDynamicRecord(value) || value.version !== GUEST_FILE_VERSION) return null;
  if (!Array.isArray(value.guests) || !Array.isArray(value.pending)) return null;
  const guests: GuestRecord[] = [];
  for (const item of value.guests) {
    const guest = decodeGuestRecord(item);
    if (!guest) return null;
    guests.push(guest);
  }
  const pending: PendingGuestInvite[] = [];
  for (const item of value.pending) {
    const invite = decodePendingInvite(item);
    if (!invite) return null;
    pending.push(invite);
  }
  return { version: GUEST_FILE_VERSION, guests, pending };
}

export function emptyGuestFile(): GuestFile {
  return { version: GUEST_FILE_VERSION, guests: [], pending: [] };
}

function decodeRouteRow(value: unknown): GuestRouteRow {
  if (
    !isDynamicRecord(value) ||
    !isString(value.method) ||
    !isString(value.path) ||
    !value.path.startsWith("/v1/") ||
    !oneOf(GUEST_ROUTE_RULES, value.rule) ||
    !oneOf(GUEST_ENFORCEMENTS, value.enforce)
  )
    throw new Error("Invalid guest scope route row.");
  const allow = value.allow;
  if (allow !== undefined && (!Array.isArray(allow) || !allow.every(isString)))
    throw new Error("Invalid guest scope route row.");
  if (value.bodyField !== undefined && !isString(value.bodyField)) throw new Error("Invalid guest scope route row.");
  if (value.planned !== undefined && value.planned !== true) throw new Error("Invalid guest scope route row.");
  return {
    method: value.method,
    path: value.path,
    rule: value.rule,
    enforce: value.enforce,
    ...(value.planned === true ? { planned: true as const } : {}),
    ...(value.bodyField === undefined ? {} : { bodyField: value.bodyField }),
    ...(allow === undefined ? {} : { allow }),
  };
}

function decodeEventRow(value: unknown): GuestEventRow {
  if (
    !isDynamicRecord(value) ||
    !isString(value.type) ||
    !oneOf(GUEST_EVENT_RULES, value.rule) ||
    !oneOf(GUEST_ENFORCEMENTS, value.enforce)
  )
    throw new Error("Invalid guest scope event row.");
  if (value.planned !== undefined && value.planned !== true) throw new Error("Invalid guest scope event row.");
  return {
    type: value.type,
    rule: value.rule,
    enforce: value.enforce,
    ...(value.planned === true ? { planned: true as const } : {}),
  };
}

function decodeUpgradeRow(value: unknown): GuestUpgradeRow {
  if (!isDynamicRecord(value) || !isString(value.path) || value.rule !== "events")
    throw new Error("Invalid guest scope upgrade row.");
  return { path: value.path, rule: "events" };
}

function wordTable<const Words extends readonly string[]>(words: Words, value: unknown): Record<string, Words[number]> {
  if (!isDynamicRecord(value)) throw new Error("Invalid guest decisions table.");
  const table: Record<string, Words[number]> = {};
  for (const [key, word] of Object.entries(value)) {
    if (!oneOf(words, word)) throw new Error(`Invalid guest decision for ${key}.`);
    table[key] = word;
  }
  return table;
}

function textTable(value: unknown): Record<string, string> {
  if (!isDynamicRecord(value)) throw new Error("Invalid guest decisions table.");
  const table: Record<string, string> = {};
  for (const [key, text] of Object.entries(value)) {
    if (!isString(text)) throw new Error(`Invalid guest decision for ${key}.`);
    table[key] = text;
  }
  return table;
}

export function decodeGuestDecisions(value: unknown): GuestDecisions {
  if (!isDynamicRecord(value) || value.version !== 1 || !isDynamicRecord(value.sends))
    throw new Error("Invalid guest decisions.");
  return {
    version: 1,
    routes: wordTable(GUEST_ROUTE_DECISIONS, value.routes),
    planned: wordTable(GUEST_ROUTE_DECISIONS, value.planned),
    instances: textTable(value.instances),
    events: wordTable(GUEST_EVENT_DECISIONS, value.events),
    plannedEvents: wordTable(GUEST_EVENT_DECISIONS, value.plannedEvents),
    sends: {
      ts: wordTable(GUEST_SEND_DECISIONS, value.sends.ts),
      rust: wordTable(GUEST_SEND_DECISIONS, value.sends.rust),
    },
    upgradeFiles: wordTable(GUEST_UPGRADE_DECISIONS, value.upgradeFiles),
    upgradePaths: wordTable(GUEST_UPGRADE_DECISIONS, value.upgradePaths),
    pushFiles: wordTable(GUEST_PUSH_DECISIONS, value.pushFiles),
  };
}

export function decodeGuestScope(value: unknown): GuestScope {
  if (
    !isDynamicRecord(value) ||
    value.version !== 1 ||
    !isDynamicRecord(value.rules) ||
    !Array.isArray(value.routes) ||
    !Array.isArray(value.events) ||
    !Array.isArray(value.upgrades)
  )
    throw new Error("Invalid guest scope.");
  const rules: Record<string, string> = {};
  for (const [name, text] of Object.entries(value.rules)) {
    if (!isString(text)) throw new Error("Invalid guest scope rule text.");
    rules[name] = text;
  }
  return {
    version: 1,
    rules,
    routes: value.routes.map(decodeRouteRow),
    events: value.events.map(decodeEventRow),
    upgrades: value.upgrades.map(decodeUpgradeRow),
  };
}

const PARAMETER_SEGMENT = /^[A-Za-z0-9._~-]+$/u;

function segmentMatches(pattern: string, actual: string): boolean {
  if (pattern.startsWith(":")) return PARAMETER_SEGMENT.test(actual) && actual !== "." && actual !== "..";
  return pattern === actual;
}

export function guestPathMatches(pattern: string, pathname: string): boolean {
  if (!pathname.startsWith("/v1/") || pathname.endsWith("/")) return false;
  const wanted = pattern.split("/");
  const actual = pathname.split("/");
  return wanted.length === actual.length && wanted.every((part, index) => segmentMatches(part, actual[index] ?? ""));
}

export function guestRouteRow(scope: GuestScope, method: string, pathname: string): GuestRouteRow | null {
  return (
    scope.routes.find((row) => !row.planned && row.method === method && guestPathMatches(row.path, pathname)) ?? null
  );
}

export function guestRouteAllowsBody(row: GuestRouteRow, body: unknown): boolean {
  if (row.allow === undefined) return true;
  if (!isDynamicRecord(body) || row.bodyField === undefined) return false;
  const value = body[row.bodyField];
  return isString(value) && row.allow.includes(value);
}

export function guestEventRow(scope: GuestScope, type: string): GuestEventRow | null {
  return scope.events.find((row) => !row.planned && row.type === type) ?? null;
}

export function guestUpgradeRow(scope: GuestScope, pathname: string): GuestUpgradeRow | null {
  return scope.upgrades.find((row) => row.path === pathname) ?? null;
}

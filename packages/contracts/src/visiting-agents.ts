import { INPUT_LIMITS } from "./input-limits";
import { type AgentLook, decodeAgentLook } from "./ipc-agent-identity";
import { isBoundedString, isIdentifier } from "./ipc-bounded-values";
import { decodeRecord } from "./ipc-decoding";
import { isBoolean, isDynamicRecord, isNumber, isOneOf, isString } from "./runtime-values";

export const VISITING_AGENT_PREFIX = "visiting:";
export const VISITING_AGENT_STATES = ["ready", "working", "offline", "limit", "paused", "failed"] as const;
export const VISITING_AGENT_PROVIDERS = ["claude", "codex"] as const;
export const VISITING_AGENTS_LIMIT = 8;
export const VISITING_AGENTS_OF_PERSON = 3;
export const VISITING_AGENT_DAILY_LIMIT = 40;
export const VISITING_AGENT_DAILY_LIMIT_MAX = 200;
export const VISITING_AGENT_BRIEF_LIMIT = 2_000;
export const VISITING_AGENT_NAME_LIMIT = 120;
const TRUSTED_LIMIT = 200;
const WAITING_LIMIT = 100;
const FORMER_LIMIT = 32;

export type VisitingAgentState = (typeof VISITING_AGENT_STATES)[number];

export interface OwnVisitingAgent {
  localAgentId: string;
  brief: string;
  dailyLimit: number;
  usedToday: number;
  paused: boolean;
}

export interface VisitingAgent {
  agentId: string;
  name: string;
  ownerMemberId: string;
  ownerName: string;
  state: VisitingAgentState;
  waiting: number;
  look?: AgentLook;
  mine?: OwnVisitingAgent;
}

export interface VisitingAgents {
  mayBring: boolean;
  canTrust: boolean;
  trusted: string[];
  agents: VisitingAgent[];
  former?: { agentId: string; look: AgentLook }[];
}

export type VisitingAgentsInput =
  | { channelId: string; action: "list" }
  | { channelId: string; action: "trust"; memberId: string; mayBring: boolean }
  | { channelId: string; action: "remove"; agentId: string }
  | { channelId: string; action: "bring"; localAgentId: string; brief: string; dailyLimit: number }
  | { channelId: string; action: "set"; agentId: string; brief?: string; dailyLimit?: number; paused?: boolean };

export const NO_VISITING_AGENTS: VisitingAgents = { mayBring: false, canTrust: false, trusted: [], agents: [] };

export function isVisitingAgentId(id: string): boolean {
  return id.startsWith(VISITING_AGENT_PREFIX);
}

function isDailyLimit(value: unknown): value is number {
  return isNumber(value) && Number.isSafeInteger(value) && value >= 1 && value <= VISITING_AGENT_DAILY_LIMIT_MAX;
}

function isCount(value: unknown): value is number {
  return isNumber(value) && Number.isSafeInteger(value) && value >= 0;
}

function isBrief(value: unknown): value is string {
  return isString(value) && value.length <= VISITING_AGENT_BRIEF_LIMIT * 2;
}

function decodeOwn(value: unknown): OwnVisitingAgent | null {
  if (
    !isDynamicRecord(value) ||
    !isIdentifier(value.localAgentId) ||
    !isBrief(value.brief) ||
    !isDailyLimit(value.dailyLimit) ||
    !isCount(value.usedToday) ||
    !isBoolean(value.paused)
  )
    return null;
  return {
    localAgentId: value.localAgentId,
    brief: value.brief,
    dailyLimit: value.dailyLimit,
    usedToday: value.usedToday,
    paused: value.paused,
  };
}

/** The only picture another person can give: the one that the computer of the chat keeps for their agent. */
const SHARED_PICTURE = /^codebot-(?:avatar:\/\/agent|remote-avatar:\/\/[^/?#]+)\/visiting%3A[0-9a-f-]+\?/iu;

function decodeSharedLook(value: unknown): AgentLook | null {
  const look = decodeAgentLook(value);
  if (look?.avatarUrl && !SHARED_PICTURE.test(look.avatarUrl)) delete look.avatarUrl;
  return look;
}

function decodeFormer(value: unknown): { agentId: string; look: AgentLook }[] {
  const look = decodeSharedLook(value);
  return look && isDynamicRecord(value) && isIdentifier(value.agentId) ? [{ agentId: value.agentId, look }] : [];
}

function decodeAgent(value: unknown): VisitingAgent | null {
  if (
    !isDynamicRecord(value) ||
    !isIdentifier(value.agentId) ||
    !isVisitingAgentId(value.agentId) ||
    !isBoundedString(value.name, VISITING_AGENT_NAME_LIMIT) ||
    !isIdentifier(value.ownerMemberId) ||
    !isBoundedString(value.ownerName, INPUT_LIMITS.accountName) ||
    !isOneOf(VISITING_AGENT_STATES, value.state) ||
    !isCount(value.waiting)
  )
    return null;
  const mine = decodeOwn(value.mine);
  const look = decodeSharedLook(value);
  return {
    agentId: value.agentId,
    name: value.name,
    ownerMemberId: value.ownerMemberId,
    ownerName: value.ownerName,
    state: value.state,
    waiting: Math.min(value.waiting, WAITING_LIMIT),
    ...(look ? { look } : {}),
    ...(mine ? { mine } : {}),
  };
}

export function decodeVisitingAgents(value: unknown): VisitingAgents {
  const record = decodeRecord(value, "agents of other people");
  const agents = Array.isArray(record.agents) ? record.agents.slice(0, VISITING_AGENTS_LIMIT) : [];
  const trusted = Array.isArray(record.trusted) ? record.trusted.slice(0, TRUSTED_LIMIT) : [];
  const former = Array.isArray(record.former) ? record.former.slice(0, FORMER_LIMIT).flatMap(decodeFormer) : [];
  return {
    ...(former.length > 0 ? { former } : {}),
    mayBring: record.mayBring === true,
    canTrust: record.canTrust === true,
    trusted: trusted.filter(isIdentifier),
    agents: agents.flatMap((agent) => {
      const decoded = decodeAgent(agent);
      return decoded ? [decoded] : [];
    }),
  };
}

export function parseVisitingAgents(value: unknown): VisitingAgentsInput {
  const invalid = () => new Error("Provide a valid request for the agents of the people in a chat.");
  if (!isDynamicRecord(value) || !isIdentifier(value.channelId)) throw invalid();
  const { channelId, action } = value;
  if (action === "list") return { channelId, action };
  if (action === "trust" && isIdentifier(value.memberId) && isBoolean(value.mayBring))
    return { channelId, action, memberId: value.memberId, mayBring: value.mayBring };
  if (action === "remove" && isIdentifier(value.agentId)) return { channelId, action, agentId: value.agentId };
  if (action === "bring" && isIdentifier(value.localAgentId) && isBrief(value.brief) && isDailyLimit(value.dailyLimit))
    return {
      channelId,
      action,
      localAgentId: value.localAgentId,
      brief: value.brief,
      dailyLimit: value.dailyLimit,
    };
  if (action === "set" && isIdentifier(value.agentId)) {
    const { brief, dailyLimit, paused } = value;
    if (
      (brief === undefined || isBrief(brief)) &&
      (dailyLimit === undefined || isDailyLimit(dailyLimit)) &&
      (paused === undefined || isBoolean(paused))
    )
      return {
        channelId,
        action,
        agentId: value.agentId,
        ...(brief === undefined ? {} : { brief }),
        ...(dailyLimit === undefined ? {} : { dailyLimit }),
        ...(paused === undefined ? {} : { paused }),
      };
  }
  throw invalid();
}

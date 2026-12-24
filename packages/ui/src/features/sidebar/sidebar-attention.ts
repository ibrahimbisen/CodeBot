import { type QueueSnapshot, SIDEBAR_UNASSIGNED_SECTION_ID } from "@codebot/contracts/ipc";
import { markdownPreviewText } from "@codebot/contracts/markdown-preview-text";
import type { AppFormat, AppTranslate } from "@codebot/i18n";
import { redactPostText } from "@codebot/logging";
import { hideRedactionMarks, messageSummary } from "@codebot/team-client/message-summary";
import { sidebarSectionResolver, sortByLayoutOrder } from "./sidebar-agent-order";
import { sidebarMessageTime } from "./sidebar-filtering";
import type { SidebarProps } from "./sidebar-types";

export type SidebarAttentionTone = "unread" | "waiting";

export interface SidebarNextTarget {
  kind: "agent" | "channel" | "person";
  id: string;
  waiting: boolean;
}

const LINE_LENGTH = 180;
const MINUTE = 60_000;
const HOUR = 60 * MINUTE;
const DAY = 24 * HOUR;

export function sidebarMessageLine(text: string): string {
  const plain = markdownPreviewText(messageSummary(text, LINE_LENGTH));
  return hideRedactionMarks(redactPostText(plain));
}

export function sidebarAgentAttention(props: SidebarProps, agentId: string): SidebarAttentionTone | undefined {
  const hiddenByUser = props.userHiddenAgents?.some((entry) => entry.agentId === agentId) === true;
  if (hiddenByUser && props.userHiddenAgentsWork !== true) return undefined;
  const state = props.agentStates[agentId];
  if (state?.kind === "waiting") return "waiting";
  return state?.kind === "unread" && !state.muted ? "unread" : undefined;
}

export function sidebarChannelAttention(
  props: SidebarProps,
  channel: { id: string; unreadCount: number },
): SidebarAttentionTone | undefined {
  if (props.channelWaits?.[channel.id]) return "waiting";
  return channel.unreadCount > 0 && !(props.mutedAgentIds?.has(channel.id) ?? false) ? "unread" : undefined;
}

export function sidebarNextTargets(props: SidebarProps): SidebarNextTarget[] {
  const agents = new Map(props.agents.map((agent) => [agent.id, agent]));
  const channels = new Map((props.channels ?? []).map((channel) => [channel.id, channel]));
  const sectionOf = sidebarSectionResolver(props.layout);
  const listed = sortByLayoutOrder(
    [...channels.keys(), ...agents.keys()].map((id) => ({ id })),
    props.layout.agentOrder,
  );
  const bySection = new Map<string, string[]>();
  for (const { id } of listed) {
    const section = sectionOf(id);
    bySection.set(section, [...(bySection.get(section) ?? []), id]);
  }
  const parents = new Map(props.layout.sections.map((section) => [section.id, section.parentId ?? null]));
  const inOrder = (parentId: string | null): string[] =>
    props.layout.order
      .filter((sectionId) => (parents.get(sectionId) ?? null) === parentId)
      .flatMap((sectionId) => [...(bySection.get(sectionId) ?? []), ...inOrder(sectionId)]);
  const pinned = props.pinnedItems.flatMap((item) => (item.kind === "person" ? [] : [item.id]));
  const ordered = new Set([
    ...pinned,
    ...inOrder(null),
    ...(bySection.get(SIDEBAR_UNASSIGNED_SECTION_ID) ?? []),
    ...listed.map((item) => item.id),
  ]);
  const targets: SidebarNextTarget[] = [];
  for (const id of ordered) {
    const channel = channels.get(id);
    const tone = channel
      ? sidebarChannelAttention(props, channel)
      : agents.has(id)
        ? sidebarAgentAttention(props, id)
        : undefined;
    if (tone) targets.push({ kind: channel ? "channel" : "agent", id, waiting: tone === "waiting" });
  }
  if (props.showPeople !== false) {
    for (const thread of props.directThreads) {
      if (thread.unreadCount > 0 && props.people.some((member) => member.id === thread.otherMemberId))
        targets.push({ kind: "person", id: thread.otherMemberId, waiting: false });
    }
  }
  return [...targets.filter((target) => target.waiting), ...targets.filter((target) => !target.waiting)];
}

export function sidebarNextTarget(
  targets: readonly SidebarNextTarget[],
  currentId: string,
): SidebarNextTarget | undefined {
  const index = targets.findIndex((target) => target.id === currentId);
  const next = targets[(index + 1) % targets.length];
  return next?.id === currentId ? undefined : next;
}

export function sidebarRelativeTime(value: string, now: number, t: AppTranslate, format: AppFormat): string {
  const time = Date.parse(value);
  if (!Number.isFinite(time)) return "";
  const age = Math.max(0, now - time);
  if (age < MINUTE) return t("sidebar.time.now");
  if (age < HOUR) return t("sidebar.time.minutes", { minutes: Math.floor(age / MINUTE) });
  if (age < DAY) return t("sidebar.time.hours", { hours: Math.floor(age / HOUR) });
  return sidebarMessageTime(value, format);
}

export function sidebarRunTime(startedAt: string | undefined, now: number, t: AppTranslate): string {
  const time = startedAt ? Date.parse(startedAt) : Number.NaN;
  if (!Number.isFinite(time)) return "";
  const age = Math.max(0, now - time);
  if (age < MINUTE) return t("sidebar.time.underMinute");
  if (age < HOUR) return t("sidebar.time.minutes", { minutes: Math.floor(age / MINUTE) });
  return t("sidebar.time.hours", { hours: Math.floor(age / HOUR) });
}

export function sidebarRunStarts(queues: Readonly<Record<string, QueueSnapshot>>): Record<string, string> {
  const starts: Record<string, string> = {};
  for (const [agentId, queue] of Object.entries(queues)) {
    const running = queue.deliveries.find(
      (delivery) => delivery.status === "starting" || delivery.status === "running",
    );
    if (running) starts[agentId] = running.createdAt;
  }
  return starts;
}

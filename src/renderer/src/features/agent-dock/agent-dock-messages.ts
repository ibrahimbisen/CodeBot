import type { AgentProviderRef } from "@codebot/contracts/agent-providers";
import { INPUT_LIMITS } from "@codebot/contracts/input-limits";
import { AGENT_DOCK_LIMITS, type AgentDockMessage, isAttachmentSummary } from "@codebot/contracts/ipc";
import type { AgentMessage } from "@codebot/ui/data";
import {
  isDockDivider,
  isDockMessage,
  isDockPeerMessage,
  isDockVisualReply,
} from "@codebot/ui/features/agent-dock/AgentDockChat";
import { narrationRows, placeTurnRowsByTime } from "../conversation/narration-rows";

export function dockMessage(message: AgentMessage): AgentDockMessage {
  const attachments = (message.attachments ?? [])
    .filter(isAttachmentSummary)
    .slice(0, INPUT_LIMITS.attachments)
    .map((attachment) => ({
      id: attachment.id,
      name: attachment.name,
      size: attachment.size,
      kind: attachment.kind,
      mimeType: attachment.mimeType,
      previewKind: attachment.previewKind,
      previewUrl: attachment.previewUrl,
    }));
  return {
    id: message.id.slice(0, INPUT_LIMITS.identifier),
    author: message.author,
    senderAgentId: message.senderAgentId ? message.senderAgentId.slice(0, INPUT_LIMITS.identifier) : null,
    senderMember: message.senderMember ? { id: message.senderMember.id, name: message.senderMember.name } : null,
    kind: isDockDivider(message) ? "context-reset" : message.kind === "error" ? "error" : "text",
    body: message.body.slice(0, INPUT_LIMITS.messageText),
    attachments,
    ...(isDockVisualReply({ ...message, attachments }) ? { visual: true } : {}),
    ...dockExchange(message),
  };
}

function dockExchange(message: AgentMessage): Pick<AgentDockMessage, "exchange"> {
  const marker = message.actionMarker;
  if (marker?.kind !== "agent-message" || !isDockPeerMessage(message)) return {};
  return {
    exchange: {
      direction: marker.direction,
      sourceAgentId: marker.sourceAgentId.slice(0, INPUT_LIMITS.identifier),
      targetDeliveries: marker.targetDeliveries
        .slice(0, AGENT_DOCK_LIMITS.peers)
        .map(({ agentId, status }) => ({ agentId: agentId.slice(0, INPUT_LIMITS.identifier), status })),
      peers: (marker.peers ?? []).slice(0, AGENT_DOCK_LIMITS.peers).map((peer) => ({
        id: peer.id.slice(0, INPUT_LIMITS.identifier),
        name: peer.name.slice(0, INPUT_LIMITS.agentName),
        server: peer.server.slice(0, INPUT_LIMITS.agentName),
      })),
      timestamp: marker.timestamp,
    },
  };
}

export function withStepAnswers(
  messages: readonly AgentMessage[],
  running: ReadonlySet<string>,
  provider: (row: AgentMessage) => AgentProviderRef | undefined,
): AgentMessage[] {
  const answered = new Set<string>();
  for (const message of messages)
    if (message.turnId && message.author === "agent" && isDockMessage(message)) answered.add(message.turnId);
  const notes: AgentMessage[][] = [];
  const rows = messages.flatMap((message) => {
    const turnId = message.turnId;
    if (message.kind !== "thinking" || message.streaming || !turnId || answered.has(turnId) || running.has(turnId))
      return [message];
    const note = stepNote(message, provider);
    if (!note) return [message];
    if (!note.createdAt) return [note];
    notes.push([note]);
    return [];
  });
  return notes.length > 0 ? placeTurnRowsByTime(rows, notes) : rows;
}

const stepNotes = new WeakMap<AgentMessage, { count: number; note: AgentMessage | undefined }>();
function stepNote(
  steps: AgentMessage,
  provider: (row: AgentMessage) => AgentProviderRef | undefined,
): AgentMessage | undefined {
  const count = steps.items?.length ?? 0;
  const known = stepNotes.get(steps);
  if (known?.count === count) return known.note;
  const note = narrationRows(steps, provider(steps)).at(-1);
  stepNotes.set(steps, { count, note });
  return note;
}

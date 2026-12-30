import { isDynamicRecord, isNumber, isString } from "../runtime-values";
import type { TeamProtocolV2Json } from "./webrtc-framing";

export const CONVERSATION_CHANGES_CAPABILITY = "conversation-changes-v1";
const CONVERSATION_CHANGES_EVENT = "conversation-changes";
const AGENT_LIST_EVENT = "agents-changed";
const RECEIVED_CHATS_LIMIT = 64;

export type ReceivedConversation =
  | { status: "other" }
  | { status: "lost" }
  | { status: "event"; payload: TeamProtocolV2Json };

export class ReceivedConversations {
  readonly #chats = new Map<string, readonly TeamProtocolV2Json[]>();

  clear(): void {
    this.#chats.clear();
  }

  read(payload: TeamProtocolV2Json): ReceivedConversation {
    if (!isDynamicRecord(payload) || payload.type !== CONVERSATION_CHANGES_EVENT) return { status: "other" };
    const event = this.#whole(payload);
    return event ? { status: "event", payload: event } : { status: "lost" };
  }

  #whole(changes: { [key: string]: TeamProtocolV2Json }): TeamProtocolV2Json | null {
    const { base, state, forget, event, messages: parts } = changes;
    const known = base === null ? [] : this.#take(base);
    if (!known || !isString(state) || !Array.isArray(parts)) return null;
    if (!isDynamicRecord(event)) return null;
    const messages: TeamProtocolV2Json[] = [];
    for (const part of parts) {
      if (!Array.isArray(part)) messages.push(part);
      else {
        const [from, count] = part;
        if (!isPosition(from) || !isPosition(count) || from + count > known.length) return null;
        for (let at = from; at < from + count; at += 1) {
          const message = known[at];
          if (message !== undefined) messages.push(message);
        }
      }
    }
    if (Array.isArray(forget)) for (const forgotten of forget) this.#take(forgotten);
    const whole = withList(event, messages);
    if (!whole) return null;
    this.#chats.set(state, messages);
    for (const oldest of this.#chats.keys()) {
      if (this.#chats.size <= RECEIVED_CHATS_LIMIT) break;
      this.#chats.delete(oldest);
    }
    return whole;
  }

  #take(state: TeamProtocolV2Json | undefined): readonly TeamProtocolV2Json[] | undefined {
    if (!isString(state)) return undefined;
    const messages = this.#chats.get(state);
    this.#chats.delete(state);
    return messages;
  }
}

function withList(
  event: { [key: string]: TeamProtocolV2Json },
  list: readonly TeamProtocolV2Json[],
): TeamProtocolV2Json | null {
  if (event.type === AGENT_LIST_EVENT) return Array.isArray(event.agents) ? { ...event, agents: [...list] } : null;
  const { snapshot } = event;
  if (!isDynamicRecord(snapshot) || !Array.isArray(snapshot.messages)) return null;
  return { ...event, snapshot: { ...snapshot, messages: [...list] } };
}

export function withoutConversationChanges(capabilities: readonly string[]): string[] {
  return capabilities.filter((capability) => capability !== CONVERSATION_CHANGES_CAPABILITY);
}

function isPosition(value: TeamProtocolV2Json | undefined): value is number {
  return isNumber(value) && Number.isSafeInteger(value) && value >= 0;
}

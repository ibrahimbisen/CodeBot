interface NewChat {
  serverId: string;
  agentId: string;
}

const listeners = new Set<(chat: NewChat) => void>();

/** Tells the app that the user started a new thread of an agent, or a new chat with it. */
export function newChatStarted(chat: NewChat): void {
  for (const listener of [...listeners]) listener(chat);
}

export function onNewChat(listener: (chat: NewChat) => void): () => void {
  listeners.add(listener);
  return () => listeners.delete(listener);
}

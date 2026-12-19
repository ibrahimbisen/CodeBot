import { createContext, type ParentProps, useContext } from "solid-js";

/** The mute of a chat for the person who uses this app: the settings page of a chat reads and changes it. */
export interface ChatMute {
  /** `false` when the server of the chat cannot keep a mute of one person. */
  supported: () => boolean;
  muted: (chatId: string) => boolean;
  /** `until`: the end of a timed mute (ms since 1970); none: until the person turns it off. */
  setMuted: (chatId: string, muted: boolean, until?: number) => void;
}

const ChatMuteContext = createContext<ChatMute | undefined>(undefined, { name: "Chat mute" });

export function ChatMuteProvider(props: ParentProps<{ value: ChatMute }>) {
  return <ChatMuteContext value={props.value}>{props.children}</ChatMuteContext>;
}

/** `undefined` where the app has no mute (a story, a preview). */
export function useChatMute(): ChatMute | undefined {
  try {
    return useContext(ChatMuteContext);
  } catch {
    return undefined;
  }
}

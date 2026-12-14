import { Show } from "solid-js";
import { usePlatform } from "../../platform";
import { TerminalPanel } from "./TerminalPanel";
import {
  closeTerminalsOfRemovedOwners,
  stopDevServersOfRemovedProjects,
  trackCurrentTerminal,
  useConversationTerminal,
} from "./terminal-scope";

export function ConversationTerminal() {
  const platform = usePlatform();
  const target = useConversationTerminal();
  trackCurrentTerminal(target);
  if (!platform.chatWindow) {
    closeTerminalsOfRemovedOwners();
    stopDevServersOfRemovedProjects();
  }
  return (
    <Show when={target()?.scope} keyed>
      {(scope) => <TerminalPanel scope={scope} cwd={target()?.cwd ?? null} />}
    </Show>
  );
}

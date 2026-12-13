import { Show } from "solid-js";
import { usePlatform } from "../../platform";
import { devServersPort } from "../dev-servers/dev-servers-store";
import { ProjectActionsBar } from "../dev-servers/ProjectActionsBar";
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
      {(scope) => (
        <>
          <Show when={devServersPort() ? target()?.cwd : null} keyed>
            {(folder) => <ProjectActionsBar scope={scope} folder={folder} />}
          </Show>
          <TerminalPanel scope={scope} cwd={target()?.cwd ?? null} />
        </>
      )}
    </Show>
  );
}

import { ServerRail } from "@codebot/ui/features/servers/ServerRail";
import { onSettled, Show } from "solid-js";
import { playActionSound } from "../../action-sounds";
import { useLayout } from "../../layout";
import { usePlatform } from "../../platform";
import { useServerActions } from "./server-actions";
import { guestChatName, isGuestChatServer } from "./server-capabilities";

export function WorkspaceServerRail(props: { guestChat?: boolean }) {
  const platform = usePlatform();
  const layout = useLayout();
  const { orderedServers, reorder, select, add, addCreatesServer, hiddenServers, callbacks } = useServerActions();

  onSettled(() => {
    const handleServerShortcut = (event: KeyboardEvent) => {
      const isMac = platform.appInfo()?.platform === "darwin";
      if (
        platform.landingPreview ||
        !platform.appInfo() ||
        event.defaultPrevented ||
        event.isComposing ||
        event.repeat ||
        event.altKey ||
        event.shiftKey ||
        (isMac ? !event.metaKey || event.ctrlKey : !event.ctrlKey || event.metaKey) ||
        !/^[1-9]$/.test(event.key)
      ) {
        return;
      }
      const server = orderedServers()[Number(event.key) - 1];
      if (!server) return;
      event.preventDefault();
      event.stopImmediatePropagation();
      if (server.active) return;
      playActionSound("navigate");
      select(server.id);
    };
    window.addEventListener("keydown", handleServerShortcut);
    return () => window.removeEventListener("keydown", handleServerShortcut);
  });

  return (
    <Show when={layout.serverRailVisible() || props.guestChat === true}>
      <ServerRail
        servers={orderedServers()}
        onSelect={select}
        onReorder={reorder}
        onAdd={add}
        addCreatesServer={addCreatesServer()}
        hiddenServers={hiddenServers()}
        guestChatName={(server) => (isGuestChatServer(server) ? guestChatName(server.name) : null)}
        {...callbacks}
      />
    </Show>
  );
}

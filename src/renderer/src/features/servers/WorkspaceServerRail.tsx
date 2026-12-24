import { ServerRail } from "@codebot/ui/features/servers/ServerRail";
import { shortcutDigit } from "@codebot/ui/features/settings/keyboard-shortcuts";
import { onSettled, Show } from "solid-js";
import { playActionSound } from "../../action-sounds";
import { useLayout } from "../../layout";
import { usePlatform } from "../../platform";
import { useServerActions } from "./server-actions";

export function WorkspaceServerRail() {
  const platform = usePlatform();
  const layout = useLayout();
  const { orderedServers, reorder, select, openServerChat, add, addCreatesServer, hiddenServers, callbacks } =
    useServerActions();

  onSettled(() => {
    const handleServerShortcut = (event: KeyboardEvent) => {
      const isMac = platform.appInfo()?.platform === "darwin";
      const digit = shortcutDigit(event);
      if (
        platform.landingPreview ||
        !platform.appInfo() ||
        event.defaultPrevented ||
        event.isComposing ||
        event.repeat ||
        event.altKey ||
        event.shiftKey ||
        (isMac ? !event.metaKey || event.ctrlKey : !event.ctrlKey || event.metaKey) ||
        digit === null
      ) {
        return;
      }
      const server = orderedServers()[digit - 1];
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
    <Show when={layout.serverRailVisible()}>
      <ServerRail
        servers={orderedServers()}
        onSelect={select}
        onOpenChat={openServerChat}
        onReorder={reorder}
        onAdd={add}
        addCreatesServer={addCreatesServer()}
        hiddenServers={hiddenServers()}
        {...callbacks}
      />
    </Show>
  );
}

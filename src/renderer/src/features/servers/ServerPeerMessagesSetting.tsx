import type { CodeBotDesktopApi, PeerMessagesSettings } from "@codebot/contracts/ipc";
import {
  Item,
  ItemActions,
  ItemContent,
  ItemDescription,
  ItemGroup,
  ItemTitle,
  SettingsSection,
  Switch,
} from "@codebot/ui";
import { useText } from "@codebot/ui/text";
import { createEffect, createSignal, Show, untrack } from "solid-js";

export type PeerMessagesCalls = Pick<CodeBotDesktopApi["agent"], "getPeerMessages" | "setPeerMessages">;

export interface ServerPeerMessagesOptions {
  calls?: PeerMessagesCalls;
}

export function ServerPeerMessagesSetting(
  props: ServerPeerMessagesOptions & {
    serverId: string;
    disabled: boolean;
    run: (key: string, action: () => Promise<void>) => Promise<boolean>;
  },
) {
  const { t, errorMessage } = useText();
  const calls = (): PeerMessagesCalls => props.calls ?? window.codebot.agent;
  const [settings, setSettings] = createSignal<PeerMessagesSettings | null>(null);
  const [loadError, setLoadError] = createSignal<string | null>(null);

  createEffect(
    () => props.serverId,
    (serverId) => {
      let current = true;
      setSettings(null);
      setLoadError(null);
      untrack(calls)
        .getPeerMessages(serverId)
        .then(
          (next) => {
            if (current) setSettings(next);
          },
          (error: unknown) => {
            if (current) setLoadError(errorMessage(error, t("server.settings.peerMessagesUnavailable")));
          },
        );
      return () => {
        current = false;
      };
    },
  );

  const description = () => {
    const current = settings();
    if (current && !current.available) return t("server.settings.peerMessagesUnavailable");
    return loadError() ?? t("server.settings.peerMessagesDescription");
  };

  function change(enabled: boolean): void {
    const serverId = props.serverId;
    void props.run("peerMessages", async () => {
      const next = await calls().setPeerMessages({ enabled }, serverId);
      if (serverId === props.serverId) setSettings(next);
    });
  }

  return (
    <SettingsSection title={t("server.settings.peerMessagesTitle")}>
      <ItemGroup class="settings-modal-card">
        <Item>
          <ItemContent>
            <ItemTitle>{t("server.settings.peerMessages")}</ItemTitle>
            <ItemDescription>{description()}</ItemDescription>
          </ItemContent>
          <Show when={settings()}>
            {(current) => (
              <ItemActions>
                <Switch
                  aria-label={t("server.settings.peerMessages")}
                  checked={current().enabled}
                  disabled={props.disabled || !current().available}
                  onChange={change}
                />
              </ItemActions>
            )}
          </Show>
        </Item>
      </ItemGroup>
    </SettingsSection>
  );
}

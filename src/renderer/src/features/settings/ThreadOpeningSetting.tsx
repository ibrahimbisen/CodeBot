import type { AgentThreadOpening, AgentThreadOpeningSettings } from "@codebot/contracts/ipc";
import { AGENT_THREAD_OPENING_CAPABILITY } from "@codebot/contracts/team-protocol/agent-thread-opening-v1";
import { Item, ItemActions, ItemContent, ItemDescription, ItemTitle, toast } from "@codebot/ui";
import { AgentThreadOpeningSelect } from "@codebot/ui/features/settings/AgentThreadOpeningSelect";
import { useText } from "@codebot/ui/text";
import { createEffect, createMemo, createSignal, Show } from "solid-js";
import { serverCanAdminister, serverSupportsCapability } from "../servers/server-capabilities";
import { useServers } from "../servers/servers-context";
import { settingsPort } from "./settings-port";

export function ThreadOpeningSetting(props: { mount?: HTMLElement | undefined }) {
  const { t } = useText();
  const { activeServer } = useServers();
  const [settings, setSettings] = createSignal<AgentThreadOpeningSettings | undefined>(undefined);
  const serverId = createMemo(() => {
    const server = activeServer();
    if (server?.kind !== "remote") return server?.id;
    return server.state === "online" && serverSupportsCapability(server, AGENT_THREAD_OPENING_CAPABILITY)
      ? server.id
      : undefined;
  });
  let generation = 0;
  createEffect(serverId, (id) => {
    const request = ++generation;
    setSettings(undefined);
    if (id === undefined) return;
    settingsPort()
      .replies.getThreadOpening(id)
      .then(
        (current) => {
          if (request === generation) setSettings(current);
        },
        () => undefined,
      );
  });
  const save = async (opening: AgentThreadOpening) => {
    const id = serverId();
    if (id === undefined) return;
    try {
      const saved = await settingsPort().replies.setThreadOpening({ opening }, id);
      if (serverId() === id) setSettings(saved);
    } catch {
      toast.error(t("reply.threads.failed"));
    }
  };
  return (
    <Show when={serverId() !== undefined}>
      <Item data-settings-row="reply.threads.title" class="settings-modal-row">
        <ItemContent>
          <ItemTitle>{t("reply.threads.title")}</ItemTitle>
          <ItemDescription>{t("reply.threads.description")}</ItemDescription>
        </ItemContent>
        <ItemActions>
          <AgentThreadOpeningSelect
            value={settings()?.opening ?? "when-asked"}
            onChange={(opening) => void save(opening)}
            disabled={settings() === undefined || !serverCanAdminister(activeServer(), AGENT_THREAD_OPENING_CAPABILITY)}
            mount={props.mount}
          />
        </ItemActions>
      </Item>
    </Show>
  );
}

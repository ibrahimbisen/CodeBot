import { DEFAULT_WORKING_STYLE, WORKING_STYLE_LIMIT, type WorkingStyleSettings } from "@codebot/contracts/ipc";
import { WORKING_STYLE_CAPABILITY } from "@codebot/contracts/team-protocol/working-style-v1";
import { Item, ItemContent, toast } from "@codebot/ui";
import { ReplyRuleField } from "@codebot/ui/features/settings/ReplyRuleField";
import { useText } from "@codebot/ui/text";
import { createEffect, createMemo, createSignal, Show } from "solid-js";
import { serverCanAdminister, serverSupportsCapability } from "../servers/server-capabilities";
import { useServers } from "../servers/servers-context";
import { settingsPort } from "./settings-port";

export function WorkingStyleSetting() {
  const { t } = useText();
  const { activeServer } = useServers();
  const [settings, setSettings] = createSignal<WorkingStyleSettings | undefined>(undefined);
  const serverId = createMemo(() => {
    const server = activeServer();
    if (server?.kind !== "remote") return server?.id;
    return server.state === "online" && serverSupportsCapability(server, WORKING_STYLE_CAPABILITY)
      ? server.id
      : undefined;
  });
  let generation = 0;
  createEffect(serverId, (id) => {
    const request = ++generation;
    setSettings(undefined);
    if (id === undefined) return;
    settingsPort()
      .replies.getWorkingStyle(id)
      .then(
        (current) => {
          if (request === generation) setSettings(current);
        },
        () => undefined,
      );
  });
  const save = async (style: string | null) => {
    const id = serverId();
    if (id === undefined) return;
    try {
      const saved = await settingsPort().replies.setWorkingStyle({ style }, id);
      if (serverId() === id) setSettings(saved);
      toast.success(t("reply.style.saved"));
    } catch {
      toast.error(t("reply.style.failed"));
    }
  };
  return (
    <Show when={serverId() !== undefined}>
      <Item data-settings-row="reply.style.title" class="settings-modal-row reply-rule-row">
        <ItemContent>
          <ReplyRuleField
            title={t("reply.style.title")}
            description={t("reply.style.description")}
            value={settings()?.style ?? null}
            defaultRule={DEFAULT_WORKING_STYLE}
            maxLength={WORKING_STYLE_LIMIT}
            rows={10}
            text={{
              label: t("reply.style.label"),
              save: t("reply.style.save"),
              reset: t("reply.style.reset"),
              empty: t("reply.style.empty"),
            }}
            disabled={settings() === undefined || !serverCanAdminister(activeServer(), WORKING_STYLE_CAPABILITY)}
            onSave={save}
          />
        </ItemContent>
      </Item>
    </Show>
  );
}

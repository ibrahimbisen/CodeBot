import { Button, Item, ItemActions, ItemContent, ItemGroup, ItemTitle, SettingsSection, Text } from "@codebot/ui";
import { For, Show } from "solid-js";
import { useText } from "../../text";

export interface BlockedPerson {
  userId: string;
  name: string | null;
}

export interface BlockedPeopleModel {
  people: readonly BlockedPerson[];
  loading: boolean;
  failed: boolean;
  unblocking: string | null;
  onUnblock: (userId: string) => void;
  onRetry: () => void;
}

export function BlockedPeopleSection(props: { model: BlockedPeopleModel }) {
  const { t } = useText();
  const nameOf = (person: BlockedPerson) => person.name?.trim() || t("chat-invitations.card.fallbackName");
  return (
    <SettingsSection
      data-settings-row="chat-invitations.blocks.title"
      title={t("chat-invitations.blocks.title")}
      description={t("chat-invitations.blocks.description")}
    >
      <Show when={props.model.failed}>
        <Text role="alert" class="settings-modal-error">
          {t("chat-invitations.blocks.failed")}
        </Text>
        <Button variant="outline" size="sm" onClick={props.model.onRetry}>
          {t("chat-invitations.blocks.retry")}
        </Button>
      </Show>
      <Show when={!props.model.failed && !props.model.loading && props.model.people.length === 0}>
        <Text>{t("chat-invitations.blocks.empty")}</Text>
      </Show>
      <Show when={props.model.people.length > 0}>
        <ItemGroup class="settings-modal-card">
          <For each={props.model.people}>
            {(person) => (
              <Item>
                <ItemContent>
                  <ItemTitle dir="auto">{nameOf(person)}</ItemTitle>
                </ItemContent>
                <ItemActions>
                  <Button
                    variant="outline"
                    size="sm"
                    aria-label={t("chat-invitations.blocks.unblockLabel", { name: nameOf(person) })}
                    loading={props.model.unblocking === person.userId}
                    disabled={props.model.unblocking !== null}
                    onClick={() => props.model.onUnblock(person.userId)}
                  >
                    {t("chat-invitations.blocks.unblock")}
                  </Button>
                </ItemActions>
              </Item>
            )}
          </For>
        </ItemGroup>
      </Show>
    </SettingsSection>
  );
}

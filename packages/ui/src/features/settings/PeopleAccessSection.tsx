import type { PersonAccess } from "@codebot/contracts/chat-invitations";
import {
  Button,
  Item,
  ItemActions,
  ItemContent,
  ItemDescription,
  ItemGroup,
  ItemTitle,
  SettingsSection,
  SwitchField,
  Text,
} from "@codebot/ui";
import type { JSX } from "@solidjs/web";
import { For, Show } from "solid-js";
import { useText } from "../../text";

export interface AccessPerson {
  userId: string;
  name: string | null;
  email: string;
  unconfirmed: boolean;
  createdAt: number;
  access: PersonAccess;
}

export interface PeopleAccessModel {
  people: readonly AccessPerson[];
  loading: boolean;
  failed: boolean;
  saveFailed: boolean;
  /** The ID of the person whose change is being saved. */
  saving: string | null;
  onSet: (userId: string, access: PersonAccess) => void;
  /** `null`: the service is too old for this switch, so the window does not show it. */
  allowNew: boolean | null;
  savingAllowNew: boolean;
  onAllowNew: (allowNew: boolean) => void;
  onRetry: () => void;
}

const SIGN_UP_DATE: Intl.DateTimeFormatOptions = { year: "numeric", month: "short", day: "numeric" };

export function PeopleAccessSection(props: { model: PeopleAccessModel }) {
  const { t, format } = useText();
  const nameOf = (person: AccessPerson) => person.name?.trim() || person.email;
  const inState = (access: PersonAccess) => props.model.people.filter((person) => person.access === access);
  const details = (person: AccessPerson) =>
    [
      person.name?.trim() ? person.email : null,
      person.unconfirmed ? t("chat-invitations.access.unconfirmed") : null,
      person.createdAt > 0
        ? t("chat-invitations.access.signedUp", { date: format.date(person.createdAt, SIGN_UP_DATE) })
        : null,
    ]
      .filter(Boolean)
      .join(" · ");
  const button = (person: AccessPerson, access: PersonAccess, label: string, aria: string, accent = false) => (
    <Button
      variant={accent ? "default" : "outline"}
      size="sm"
      aria-label={aria}
      loading={props.model.saving === person.userId}
      disabled={props.model.saving !== null}
      onClick={() => props.model.onSet(person.userId, access)}
    >
      {label}
    </Button>
  );
  const group = (
    access: PersonAccess,
    title: string,
    empty: string | null,
    actions: (person: AccessPerson) => JSX.Element,
  ) => (
    <Show when={inState(access).length > 0 || empty !== null}>
      <Text variant="label" data-people-access-group={access}>
        {title}
      </Text>
      <Show when={inState(access).length === 0}>
        <Text>{empty}</Text>
      </Show>
      <Show when={inState(access).length > 0}>
        <ItemGroup class="settings-modal-card">
          <For each={inState(access)}>
            {(person) => (
              <Item data-person-access={person.access}>
                <ItemContent>
                  <ItemTitle dir="auto">{nameOf(person)}</ItemTitle>
                  <ItemDescription dir="auto">{details(person)}</ItemDescription>
                </ItemContent>
                <ItemActions>{actions(person)}</ItemActions>
              </Item>
            )}
          </For>
        </ItemGroup>
      </Show>
    </Show>
  );
  return (
    <SettingsSection
      data-settings-row="chat-invitations.access.title"
      title={t("chat-invitations.access.title")}
      description={t("chat-invitations.access.description")}
    >
      <Show when={props.model.failed}>
        <Text role="alert" class="settings-modal-error">
          {t("chat-invitations.access.failed")}
        </Text>
        <Button variant="outline" size="sm" onClick={props.model.onRetry}>
          {t("chat-invitations.access.retry")}
        </Button>
      </Show>
      <Show when={props.model.saveFailed}>
        <Text role="alert" class="settings-modal-error">
          {t("chat-invitations.access.saveFailed")}
        </Text>
      </Show>
      <Show when={!props.model.failed && !props.model.loading}>
        <Show when={props.model.allowNew !== null}>
          <SwitchField
            data-settings-row="chat-invitations.access.allowNew"
            checked={props.model.allowNew === true}
            disabled={props.model.savingAllowNew}
            onChange={props.model.onAllowNew}
            label={t("chat-invitations.access.allowNew")}
            description={t("chat-invitations.access.allowNewDescription")}
          />
        </Show>
        {group(
          "waiting",
          t("chat-invitations.access.waiting", { count: inState("waiting").length }),
          t("chat-invitations.access.nobodyWaiting"),
          (person) => (
            <>
              {button(
                person,
                "allowed",
                t("chat-invitations.access.allow"),
                t("chat-invitations.access.allowName", { name: nameOf(person) }),
                true,
              )}
              {button(
                person,
                "refused",
                t("chat-invitations.access.refuse"),
                t("chat-invitations.access.refuseName", { name: nameOf(person) }),
              )}
            </>
          ),
        )}
        {group(
          "allowed",
          t("chat-invitations.access.allowed", { count: inState("allowed").length }),
          t("chat-invitations.access.nobodyAllowed"),
          (person) =>
            button(
              person,
              "waiting",
              t("chat-invitations.access.remove"),
              t("chat-invitations.access.removeName", { name: nameOf(person) }),
            ),
        )}
        {group("refused", t("chat-invitations.access.refused", { count: inState("refused").length }), null, (person) =>
          button(
            person,
            "allowed",
            t("chat-invitations.access.allow"),
            t("chat-invitations.access.allowName", { name: nameOf(person) }),
          ),
        )}
      </Show>
    </SettingsSection>
  );
}

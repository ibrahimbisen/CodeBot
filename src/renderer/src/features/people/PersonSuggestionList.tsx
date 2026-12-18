import { Button } from "@codebot/ui";
import { GroupPersonRow } from "@codebot/ui/features/channels/GroupChatParts";
import { useText } from "@codebot/ui/text";
import { createMemo, For, Show } from "solid-js";
import { type KnownPerson, suggestPeople } from "./known-people";

export function PersonSuggestionList(props: {
  query: string;
  known: readonly KnownPerson[];
  members: ReadonlySet<string>;
  disabled: boolean;
  onPick: (email: string) => void;
  onInvite: () => void;
}) {
  const { t } = useText();
  const typed = () => props.query.trim().toLowerCase();
  const found = createMemo(() => suggestPeople({ query: props.query, known: props.known, taken: props.members }));
  const people = () => found().known.filter((person) => person.email !== typed());
  return (
    <fieldset class="person-suggestions" aria-label={t("people.search.suggestions")}>
      <For each={people()} keyed={(person) => person.email}>
        {(person) => (
          <Button type="button" variant="ghost" class="person-suggestion" onClick={() => props.onPick(person().email)}>
            <GroupPersonRow
              person={{
                memberId: person().email,
                name: person().name ?? person().email,
                avatarUrl: person().avatarUrl,
              }}
              description={person().name ? person().email : undefined}
            />
          </Button>
        )}
      </For>
      <Show when={found().invite}>
        {(email) => (
          <Button
            type="button"
            variant="ghost"
            class="person-suggestion"
            disabled={props.disabled}
            onClick={() => props.onInvite()}
          >
            <GroupPersonRow
              person={{ memberId: email(), name: t("people.search.invite", { email: email() }), avatarName: email() }}
            />
          </Button>
        )}
      </Show>
      <Show when={props.members.has(typed())}>
        <p class="person-suggestion-note" role="status">
          {t("people.search.alreadyMember")}
        </p>
      </Show>
    </fieldset>
  );
}

import { Checkbox, Input, Search } from "@codebot/ui";
import { type GroupPerson, GroupPersonRow } from "@codebot/ui/features/channels/GroupChatParts";
import { useText } from "@codebot/ui/text";
import type { JSX } from "@solidjs/web";
import { createStore, For, Show } from "solid-js";

export function matchesPersonSearch(person: GroupPerson, search: string): boolean {
  return person.name.toLowerCase().includes(search.trim().toLowerCase());
}

interface GroupPeoplePickerProps {
  people: readonly GroupPerson[];
  selected: readonly string[];
  onToggle: (memberId: string, checked: boolean) => void;
  idPrefix: string;
  empty?: JSX.Element;
  noMatch?: string | undefined;
}

export function GroupPeoplePicker(props: GroupPeoplePickerProps) {
  const { t } = useText();
  const [view, setView] = createStore({ search: "" });
  const filtered = () => props.people.filter((person) => matchesPersonSearch(person, view.search));
  return (
    <div class="group-people-picker">
      <Show when={props.people.length > 0} fallback={props.empty}>
        <Show when={props.people.length > 6}>
          <label class="search-field channel-member-search">
            <span class="sr-only">{t("channel.group.create.searchPeople")}</span>
            <Search class="channel-search-icon" aria-hidden="true" />
            <Input
              type="search"
              aria-label={t("channel.group.create.searchPeople")}
              placeholder={t("channel.group.create.searchPeople")}
              value={view.search}
              onValueChange={(search) =>
                setView((state) => {
                  state.search = search;
                })
              }
            />
          </label>
        </Show>
        <div class="group-people-list">
          <For each={filtered()}>
            {(person) => (
              <label class="channel-picker-entry" for={`${props.idPrefix}-${person.memberId}`}>
                <GroupPersonRow
                  person={person}
                  leading={
                    <Checkbox
                      id={`${props.idPrefix}-${person.memberId}`}
                      checked={props.selected.includes(person.memberId)}
                      onChange={(event) => props.onToggle(person.memberId, event.currentTarget.checked)}
                    />
                  }
                />
              </label>
            )}
          </For>
          <Show when={filtered().length === 0}>
            <p class="channel-picker-empty">{props.noMatch ?? t("channel.group.create.noMatches")}</p>
          </Show>
        </div>
      </Show>
    </div>
  );
}

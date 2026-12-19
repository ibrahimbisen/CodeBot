import { Checkbox, Input, Search } from "@codebot/ui";
import { type GroupPerson, GroupPersonRow } from "@codebot/ui/features/channels/GroupChatParts";
import { useText } from "@codebot/ui/text";
import type { JSX } from "@solidjs/web";
import { createMemo, createStore, For, onSettled, Show } from "solid-js";
import { ContactsPrompt } from "../people/ContactsPrompt";
import { type KnownPerson, mergeContacts, personMatchRank, suggestPeople } from "../people/known-people";
import { useContacts } from "../people/local-people";

export function matchesPersonSearch(person: GroupPerson, search: string): boolean {
  return !search.trim() || personMatchRank(search, person.name, person.email ?? null) !== null;
}

export interface PickerEmails {
  known: readonly KnownPerson[];
  picked: readonly string[];
  taken: ReadonlySet<string>;
  onToggle: (email: string, checked: boolean) => void;
}

interface PickerRow {
  key: string;
  person: GroupPerson;
  email: string | null;
  description: string | undefined;
  note: string | undefined;
}

interface GroupPeoplePickerProps {
  people: readonly GroupPerson[];
  selected: readonly string[];
  onToggle: (memberId: string, checked: boolean) => void;
  idPrefix: string;
  focusSearch?: boolean;
  emails?: PickerEmails | undefined;
  empty?: JSX.Element;
  noMatch?: string | undefined;
}

export function GroupPeoplePicker(props: GroupPeoplePickerProps) {
  const { t } = useText();
  const [view, setView] = createStore({ search: "" });
  let input: HTMLInputElement | undefined;
  onSettled(() => {
    if (props.focusSearch) input?.focus();
  });
  const typed = () => view.search.trim();
  const contacts = useContacts(() => (props.emails ? view.search : ""));
  const searchLabel = () => (props.emails ? t("people.search.label") : t("channel.group.create.searchPeople"));
  const emailRow = (email: string, known: KnownPerson | undefined): PickerRow => ({
    key: `email:${email}`,
    person: { memberId: email, name: known?.name ?? email, avatarUrl: known?.avatarUrl },
    email,
    description: known?.name ? email : undefined,
    note: t("people.search.getsInvite"),
  });
  const rows = createMemo((): PickerRow[] => {
    const members = props.people
      .filter((person) => matchesPersonSearch(person, view.search))
      .map((person) => ({
        key: `member:${person.memberId}`,
        person,
        email: null,
        description: person.email ?? undefined,
        note: undefined,
      }));
    const emails = props.emails;
    if (!emails) return members;
    const find = (email: string) => emails.known.find((person) => person.email === email);
    if (!typed()) return [...emails.picked.map((email) => emailRow(email, find(email))), ...members];
    const taken = new Set([...emails.taken, ...props.people.flatMap((person) => person.email?.toLowerCase() ?? [])]);
    const found = suggestPeople({ query: view.search, known: mergeContacts(emails.known, contacts.matches()), taken });
    const invite = found.invite;
    return [
      ...members,
      ...found.known.map((person) => emailRow(person.email, person)),
      ...(invite
        ? [
            {
              ...emailRow(invite, undefined),
              person: { memberId: invite, name: t("people.search.invite", { email: invite }), avatarName: invite },
              note: undefined,
            },
          ]
        : []),
    ];
  });
  const isPicked = (row: PickerRow) =>
    row.email === null ? props.selected.includes(row.person.memberId) : props.emails?.picked.includes(row.email);
  const toggle = (row: PickerRow, checked: boolean) => {
    if (row.email === null) props.onToggle(row.person.memberId, checked);
    else props.emails?.onToggle(row.email, checked);
    if (!checked || !props.emails || !typed()) return;
    setView((state) => {
      state.search = "";
    });
    input?.focus();
  };
  const noMatch = () => {
    if (props.noMatch) return props.noMatch;
    if (!props.emails) return t("channel.group.create.noMatches");
    if (props.emails.taken.has(typed().toLowerCase())) return t("people.search.alreadyIn");
    return t("people.search.none");
  };
  return (
    <div class="group-people-picker">
      <Show when={props.people.length > 0 || props.emails} fallback={props.empty}>
        <Show when={props.people.length > 6 || props.emails}>
          <label class="search-field channel-member-search">
            <span class="sr-only">{searchLabel()}</span>
            <Search class="channel-search-icon" aria-hidden="true" />
            <Input
              ref={(element) => (input = element)}
              type="search"
              autocomplete="off"
              autocorrect="off"
              autocapitalize="off"
              spellcheck={false}
              aria-label={searchLabel()}
              placeholder={searchLabel()}
              value={view.search}
              onValueChange={(search) =>
                setView((state) => {
                  state.search = search;
                })
              }
              onKeyDown={(event) => {
                if (event.key !== "Enter" || event.isComposing || !props.emails) return;
                event.preventDefault();
                const first = typed() ? rows()[0] : undefined;
                if (first) toggle(first, true);
              }}
            />
          </label>
        </Show>
        <div class="group-people-list">
          <Show when={props.emails && !(typed() && rows().length === 0)}>
            <ContactsPrompt access={contacts.access()} onAsk={() => void contacts.ask()} />
          </Show>
          <For each={rows()} keyed={(row) => row.key}>
            {(row) => {
              const id = () => `${props.idPrefix}-${row().person.memberId}`;
              return (
                <label class="channel-picker-entry" for={id()}>
                  <GroupPersonRow
                    person={row().person}
                    description={row().description}
                    leading={
                      <Checkbox
                        id={id()}
                        checked={isPicked(row()) === true}
                        onChange={(event) => toggle(row(), event.currentTarget.checked)}
                      />
                    }
                    actions={<Show when={row().note}>{(note) => <span class="group-person-note">{note()}</span>}</Show>}
                  />
                </label>
              );
            }}
          </For>
          <Show when={rows().length === 0 && (typed() || !props.emails)}>
            <p class="channel-picker-empty" role="status">
              {noMatch()}
            </p>
            <Show when={props.emails}>
              <ContactsPrompt access={contacts.access()} onAsk={() => void contacts.ask()} />
            </Show>
          </Show>
          <Show when={rows().length === 0 && !typed() && props.emails}>
            <p class="channel-picker-empty">{t("people.search.start")}</p>
          </Show>
        </div>
      </Show>
    </div>
  );
}

import { Button, Check, Checkbox, CopyButton, Input, Search } from "@codebot/ui";
import { type GroupPerson, GroupPersonRow } from "@codebot/ui/features/channels/GroupChatParts";
import { useText } from "@codebot/ui/text";
import type { JSX } from "@solidjs/web";
import { createMemo, createStore, For, Match, onSettled, Show, Switch } from "solid-js";
import { ContactsPrompt } from "../people/ContactsPrompt";
import {
  buildInviteRows,
  enterTarget,
  type InvitablePerson,
  type InviteRow,
  sortRowsByOrder,
} from "../people/invitable-people";
import { useContacts } from "../people/local-people";
import { createShareLink, ShareLinkChoices, ShareLinkToggle } from "../people/ShareLinkButtons";

export interface RowState {
  phase: "idle" | "sending" | "invited" | "added";
  link: string | null;
  error: string | null;
  note: string | null;
}

export interface PickerInvite {
  chatName: () => string;
  stateOf: (row: InviteRow) => RowState;
  onInvite: (row: InviteRow) => void;
  onUndo: (row: InviteRow) => void;
  onCopyError: () => void;
}

interface GroupPeoplePickerProps {
  members: readonly GroupPerson[];
  selected: readonly string[];
  onToggle: (memberId: string, checked: boolean) => void;
  idPrefix: string;
  focusSearch?: boolean;
  people?: readonly InvitablePerson[] | undefined;
  taken?: ReadonlySet<string> | undefined;
  pickedEmails?: readonly string[] | undefined;
  onToggleEmail?: ((email: string, checked: boolean, linkOnly: boolean) => void) | undefined;
  invite?: PickerInvite | undefined;
  empty?: JSX.Element;
}

const IDLE: RowState = { phase: "idle", link: null, error: null, note: null };

export function GroupPeoplePicker(props: GroupPeoplePickerProps) {
  const { t } = useText();
  const [view, setView] = createStore({ search: "", hovering: false });
  let input: HTMLInputElement | undefined;
  let list: HTMLDivElement | undefined;
  let order: string[] = [];
  onSettled(() => {
    if (props.focusSearch) input?.focus();
    const onKeys = (event: KeyboardEvent) => {
      if (event.key !== "ArrowDown" && event.key !== "ArrowUp") return;
      if (!(event.target instanceof HTMLElement) || !event.target.hasAttribute("data-invite-action")) return;
      event.preventDefault();
      move(event.target, event.key === "ArrowDown" ? 1 : -1);
    };
    list?.addEventListener("keydown", onKeys);
    return () => list?.removeEventListener("keydown", onKeys);
  });
  const canInvitePeople = () => props.people !== undefined;
  const typed = () => view.search.trim();
  const contacts = useContacts(() => (canInvitePeople() ? view.search : ""));
  const taken = () => props.taken ?? new Set<string>();
  const everyone = createMemo((): InvitablePerson[] => {
    const people = props.people ?? [];
    const held = new Set(people.map((person) => person.email));
    const extra = contacts
      .matches()
      .filter((contact) => !held.has(contact.email) && !taken().has(contact.email))
      .map(
        (contact): InvitablePerson => ({
          key: `email:${contact.email}`,
          email: contact.email,
          name: contact.name,
          avatarUrl: contact.avatarUrl,
          userId: null,
          group: "known",
          unconfirmed: false,
        }),
      );
    return [...people, ...extra];
  });
  const built = createMemo(() =>
    buildInviteRows({ members: props.members, people: everyone(), search: view.search, taken: taken() }),
  );
  const rows = createMemo((): InviteRow[] => {
    const fresh = built().rows;
    if (view.hovering) return sortRowsByOrder(fresh, order);
    order = fresh.map((row) => row.key);
    return fresh;
  });
  const grouped = createMemo(() => {
    const groups = new Set(
      rows()
        .map((row) => row.group)
        .filter((group) => group !== "typed"),
    );
    return typed() === "" && groups.size > 1;
  });
  const stateOf = (row: InviteRow): RowState => props.invite?.stateOf(row) ?? IDLE;
  const isTicked = (row: InviteRow) =>
    row.kind === "member"
      ? props.selected.includes(row.memberId ?? "")
      : row.email !== null && props.pickedEmails?.includes(row.email) === true;
  const tick = (row: InviteRow, checked: boolean) => {
    if (row.kind === "member") props.onToggle(row.memberId ?? "", checked);
    else if (row.email) props.onToggleEmail?.(row.email, checked, row.unconfirmed && row.userId === null);
    if (!checked || !canInvitePeople() || !typed()) return;
    setView((state) => {
      state.search = "";
    });
    input?.focus();
  };
  const act = (row: InviteRow) => {
    if (props.invite) props.invite.onInvite(row);
    else tick(row, !isTicked(row));
  };
  const actions = (): HTMLElement[] =>
    list ? [...list.querySelectorAll<HTMLElement>("[data-invite-action]:not(:disabled)")] : [];
  const move = (from: HTMLElement | null, step: 1 | -1) => {
    const all = actions();
    const at = from ? all.indexOf(from) : -1;
    const next = at + step;
    if (next < 0) input?.focus();
    else all[Math.min(next, all.length - 1)]?.focus();
  };
  const noMatch = () => {
    if (!canInvitePeople()) return t("channel.group.create.noMatches");
    if (built().alreadyIn) return t("chat-invitations.add.alreadyIn");
    return t("chat-invitations.add.nobody");
  };
  const searchLabel = () =>
    canInvitePeople() ? t("chat-invitations.add.search") : t("channel.group.create.searchPeople");
  const description = (row: InviteRow, state: RowState): string | undefined => {
    if (state.error) return state.error;
    if (state.note) return state.note;
    if (row.kind === "typed") return undefined;
    const email = row.email && row.email !== row.name ? row.email : undefined;
    const marks = [
      email,
      row.unconfirmed ? t("chat-invitations.add.unconfirmed") : undefined,
      row.notAllowed ? t("chat-invitations.add.notAllowed") : undefined,
    ].filter(Boolean);
    return marks.length > 0 ? marks.join(" · ") : undefined;
  };
  const person = (row: InviteRow): GroupPerson => ({
    memberId: row.memberId ?? row.userId ?? row.email ?? row.key,
    name: row.kind === "typed" && !props.invite ? t("people.search.invite", { email: row.name }) : row.name,
    avatarName: row.name,
    avatarUrl: row.avatarUrl,
    email: row.email,
  });
  const renderRow = (row: InviteRow) => {
    const id = `${props.idPrefix}-${row.key}`;
    return (
      <Show
        when={props.invite}
        fallback={
          <label class="channel-picker-entry" for={id}>
            <GroupPersonRow
              person={person(row)}
              description={description(row, IDLE)}
              leading={
                <Checkbox
                  id={id}
                  checked={isTicked(row)}
                  onChange={(event) => tick(row, event.currentTarget.checked)}
                />
              }
            />
          </label>
        }
      >
        {(invite) => {
          const state = () => stateOf(row);
          const name = () => row.name;
          const share = createShareLink({
            link: () => state().link ?? "",
            chatName: invite().chatName,
            email: () => row.email,
          });
          return (
            <li class="invite-row" data-phase={state().phase} data-failed={state().error ? "" : undefined}>
              <GroupPersonRow
                person={person(row)}
                description={description(row, state())}
                actions={
                  <span class="invite-row-actions">
                    <Switch>
                      <Match when={state().phase === "invited" || state().phase === "added"}>
                        <Show
                          when={state().link}
                          fallback={
                            <span class="invite-row-done">
                              <Check aria-hidden="true" />
                              {state().phase === "added"
                                ? t("chat-invitations.add.added")
                                : t("chat-invitations.add.invited")}
                            </span>
                          }
                        >
                          {(link) => (
                            <>
                              <CopyButton
                                size="sm"
                                variant="secondary"
                                value={link()}
                                label={t("chat-invitations.people.copyLink")}
                                aria-label={t("chat-invitations.add.copyLinkName", { name: name() })}
                                onCopyError={invite().onCopyError}
                              />
                              <ShareLinkToggle share={share} />
                            </>
                          )}
                        </Show>
                        <Show when={state().phase === "invited"}>
                          <Button
                            type="button"
                            size="sm"
                            variant="ghost"
                            data-invite-action
                            aria-label={t("chat-invitations.people.cancel", { name: name() })}
                            onClick={() => invite().onUndo(row)}
                          >
                            {t("chat-invitations.add.undo")}
                          </Button>
                        </Show>
                      </Match>
                      <Match when={true}>
                        <Button
                          type="button"
                          size="sm"
                          variant="secondary"
                          data-invite-action
                          loading={state().phase === "sending"}
                          aria-label={
                            row.kind === "member"
                              ? t("chat-invitations.add.addName", { name: name() })
                              : t("chat-invitations.add.inviteName", { name: name() })
                          }
                          onClick={() => invite().onInvite(row)}
                        >
                          {row.kind === "member" ? t("chat-invitations.add.add") : t("chat-invitations.add.invite")}
                        </Button>
                      </Match>
                    </Switch>
                  </span>
                }
              />
              <ShareLinkChoices share={share} />
            </li>
          );
        }}
      </Show>
    );
  };
  const runs = createMemo(() => {
    const result: { group: InviteRow["group"]; rows: InviteRow[] }[] = [];
    for (const row of rows()) {
      const last = result[result.length - 1];
      if (last && last.group === row.group) last.rows.push(row);
      else result.push({ group: row.group, rows: [row] });
    }
    return result;
  });
  const groupTitle = (group: InviteRow["group"]) =>
    group === "codebot" ? t("chat-invitations.add.group.onCodebot") : t("chat-invitations.add.group.known");
  return (
    <div class="group-people-picker">
      <Show when={props.members.length > 0 || canInvitePeople()} fallback={props.empty}>
        <Show when={props.members.length > 6 || canInvitePeople()}>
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
                if (event.isComposing) return;
                if (event.key === "ArrowDown") {
                  event.preventDefault();
                  move(null, 1);
                  return;
                }
                if (event.key !== "Enter" || !canInvitePeople()) return;
                event.preventDefault();
                const target = enterTarget(built(), view.search);
                if (target) act(target);
              }}
            />
          </label>
        </Show>
        <div
          ref={(element) => (list = element)}
          class="group-people-list invite-list"
          onPointerEnter={() =>
            setView((state) => {
              state.hovering = true;
            })
          }
          onPointerLeave={() =>
            setView((state) => {
              state.hovering = false;
            })
          }
        >
          <For each={runs()} keyed={(run) => run.group}>
            {(run) => (
              <section class="invite-run" aria-label={props.invite ? groupTitle(run().group) : undefined}>
                <Show when={grouped()}>
                  <div class="invite-group" aria-hidden="true">
                    {groupTitle(run().group)}
                  </div>
                </Show>
                <ul class="invite-ul" role={props.invite ? "list" : "presentation"}>
                  <For each={run().rows} keyed={(row) => row.key}>
                    {(row) => renderRow(row())}
                  </For>
                </ul>
              </section>
            )}
          </For>
          <Show when={rows().length === 0 && typed()}>
            <p class="channel-picker-empty" role="status">
              {noMatch()}
            </p>
            <Show when={canInvitePeople()}>
              <ContactsPrompt access={contacts.access()} onAsk={() => void contacts.ask()} />
            </Show>
          </Show>
          <Show when={rows().length === 0 && !typed() && canInvitePeople()}>
            <p class="channel-picker-empty">{t("chat-invitations.add.empty")}</p>
          </Show>
        </div>
      </Show>
    </div>
  );
}

import { INPUT_LIMITS } from "@codebot/contracts/input-limits";
import {
  CHANNEL_AGENTS_ANSWER_MODES,
  type Channel,
  type ChannelAgentsAnswer,
  type ChannelBrowser,
  type ChannelDraft,
  type ChannelIcon,
} from "@codebot/contracts/ipc";
import {
  Brain,
  buttonVariants,
  Clock3,
  Crown,
  FileText,
  Folder,
  Globe2,
  IconButton,
  Input,
  ItemActions,
  Listbox,
  MessagesSquare,
  Plus,
  Popover,
  Search,
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
  SwitchField,
  Tooltip,
  UserPlus,
  X,
} from "@codebot/ui";
import { createScrollFades } from "@codebot/ui/components/createScrollFades";
import { ResizableTextarea } from "@codebot/ui/components/ResizableTextarea";
import { SettingsLinkGroup, SettingsLinkRow } from "@codebot/ui/components/SettingsPanel";
import { AgentAvatar } from "@codebot/ui/features/agents/AgentAvatar";
import { InstructionsLimit, instructionsTooLong } from "@codebot/ui/features/agents/InstructionsLimit";
import { ChannelContextActions } from "@codebot/ui/features/channels/ChannelContextActions";
import { type ChannelFolders, ChannelFoldersRow } from "@codebot/ui/features/channels/ChannelFolders";
import { ChannelMemberRow } from "@codebot/ui/features/channels/ChannelMemberRow";
import { ChannelPictureEditor } from "@codebot/ui/features/channels/ChannelPictureEditor";
import { ChatMuteQuickAction } from "@codebot/ui/features/sidebar/ChatMuteItems";
import { ContentExitMotion } from "@codebot/ui/menu-motion";
import { useText } from "@codebot/ui/text";
import { createEffect, createMemo, createSignal, createStore, For, onSettled, Show } from "solid-js";
import { ChannelPeopleDialog } from "./ChannelPeopleDialog";
import { useChannels } from "./channels-context";
import { matchesAgentSearch, toggleChannelMember } from "./channels-draft";
import { useChatMute } from "./chat-mute-context";
import { GroupPeopleBlock } from "./GroupPeopleBlock";
import { ClickToEdit, GroupHeading, QuickAction } from "./GroupSettingsParts";
import { createGroupChatView } from "./group-chat-view";

const AGENTS_ANSWER_LABELS = {
  auto: "channel.settings.agentsAnswer.auto",
  mention: "channel.settings.agentsAnswer.mention",
} as const satisfies Record<ChannelAgentsAnswer, string>;

interface ChannelEditorProps {
  memoryCount: number;
  routineCount: number;
  onOpenMemories: () => void;
  onOpenRoutines: () => void;
  folders?: ChannelFolders | undefined;
  onOpenFolders: () => void;
  /** Opens the search box of the chat. Left out when the chat has none. */
  onSearch?: (() => void) | undefined;
}

/** The member filter shows only above this number of members. */
const FILTER_AFTER = 8;

function textMatches(text: string, query: string): boolean {
  return text.toLocaleLowerCase().includes(query.trim().toLocaleLowerCase());
}

export function ChannelEditor(props: ChannelEditorProps) {
  const channels = useChannels();
  const chatMute = useChatMute();
  const { t } = useText();
  const agentList = channels.agents;
  const channel = () => channels.state.page?.channel;
  const [peopleOpen, setPeopleOpen] = createSignal(false);
  const groupView = createGroupChatView({
    channelId: channels.state.page?.channel.id ?? "",
    page: () => channels.state.page,
    hostOffline: () => false,
  });
  const chatPeople = () => channel()?.people ?? [];
  const canAddPeople = () => channels.canManagePeople() && channel()?.archived !== true;
  function deleteHistoryAction(channelId: string): (() => Promise<void>) | undefined {
    if (!channels.historyDeletionSupported()) return undefined;
    return () => channels.deleteHistory(channelId);
  }
  const [compactBlocked, setCompactBlocked] = createSignal<string | null>(null);
  let compactSignature = "";
  createEffect(
    () => {
      const current = channel();
      if (!current) return undefined;
      const providers = new Map(agentList().map((agent) => [agent.id, agent.provider]));
      const members = current.members.map((member) => `${member.agentId}:${providers.get(member.agentId) ?? ""}`);
      return { id: current.id, members: members.join(",") };
    },
    (next) => {
      const signature = next ? `${next.id}:${next.members}` : "";
      if (signature === compactSignature) return;
      compactSignature = signature;
      if (!next) return;
      void channels.compactAvailable(next.id).then(
        (available) => {
          if (compactSignature === signature) setCompactBlocked(available ? null : next.id);
        },
        () => {
          if (compactSignature !== signature) return;
          compactSignature = "";
          setCompactBlocked(null);
        },
      );
    },
  );
  const [fields, setFields] = createStore({ name: "", title: "", instructions: "" });
  const [dirty, setDirty] = createStore({ name: false, title: false, instructions: false });
  let lastSignature = "";
  let lastChannelId = "";

  createEffect(
    () => {
      const current = channel();
      return (
        current && {
          id: current.id,
          name: current.name,
          title: current.title,
          instructions: current.instructions,
          revision: current.revision,
        }
      );
    },
    (next) => {
      if (!next) return;
      const signature = JSON.stringify([next.id, next.revision, next.name, next.title, next.instructions]);
      if (signature === lastSignature) return;
      const changed = next.id !== lastChannelId;
      const keep = {
        name: !changed && dirty.name,
        title: !changed && dirty.title,
        instructions: !changed && dirty.instructions,
      };
      lastSignature = signature;
      lastChannelId = next.id;
      if (changed)
        setDirty((state) => {
          state.name = false;
          state.title = false;
          state.instructions = false;
        });
      setFields((state) => {
        if (!keep.name) state.name = next.name;
        if (!keep.title) state.title = next.title;
        if (!keep.instructions) state.instructions = next.instructions;
      });
    },
  );

  const members = () =>
    (channel()?.members ?? []).map((member) => ({
      agentId: member.agentId,
      agent: agentList().find((agent) => agent.id === member.agentId),
    }));
  const available = () =>
    agentList().filter((agent) => !channel()?.members.some((member) => member.agentId === agent.id));

  const [picker, setPicker] = createStore<{ open: boolean; search: string; placement: "bottom-start" | "top-start" }>({
    open: false,
    search: "",
    placement: "bottom-start",
  });
  const matching = () => available().filter((agent) => matchesAgentSearch(agent, picker.search));
  let pickerPanel: HTMLElement | undefined;
  const pickerFades = createScrollFades();
  onSettled(() => pickerFades.stop);
  createEffect(
    () => matching(),
    () => pickerFades.remeasure(),
  );
  let pickerSearch: HTMLInputElement | undefined;
  let pickerTrigger: HTMLButtonElement | undefined;
  function typeIntoSearch(event: KeyboardEvent) {
    const erase = event.key === "Backspace";
    if ((event.key.length !== 1 && !erase) || event.ctrlKey || event.metaKey || event.altKey) return;
    event.preventDefault();
    event.stopPropagation();
    setPicker((state) => {
      state.search = erase ? state.search.slice(0, -1) : state.search + event.key;
    });
    pickerSearch?.focus();
  }
  function focusFirstOption(): boolean {
    const option = pickerPanel?.querySelector<HTMLElement>(".channel-member-option");
    option?.focus();
    return option !== null && option !== undefined;
  }
  function addMember(agentId: string) {
    setPickerOpen(false);
    requestAnimationFrame(() => pickerTrigger?.focus());
    void commit((draft) => toggleChannelMember(draft, agentId, true));
  }
  function setPickerOpen(open: boolean) {
    const trigger = pickerTrigger?.getBoundingClientRect();
    setPicker((state) => {
      state.open = open;
      if (!open) state.search = "";
      if (open && trigger)
        state.placement = window.innerHeight - trigger.bottom >= trigger.top ? "bottom-start" : "top-start";
    });
    if (open) requestAnimationFrame(() => pickerSearch?.focus({ preventScroll: true }));
    else pickerFades.stop();
  }

  function draftFrom(current: Channel): ChannelDraft {
    return {
      name: fields.name.trim() || current.name,
      title: fields.title,
      instructions: instructionsTooLong(fields.instructions) ? current.instructions : fields.instructions,
      members: current.members.map((member) => ({ agentId: member.agentId })),
      leadAgentId: current.leadAgentId,
    };
  }

  let saving: Promise<unknown> = Promise.resolve();
  let sent: { channelId: string; draft: ChannelDraft } | null = null;
  function commit(patch?: (draft: ChannelDraft) => void): Promise<boolean> {
    const target = channel();
    if (!target) return Promise.resolve(false);
    const targetId = target.id;
    const captured = draftFrom(target);
    const next = saving
      .catch(() => undefined)
      .then(() => {
        const current = channel();
        const previous = sent?.channelId === targetId ? sent.draft : captured;
        const draft =
          current?.id === targetId
            ? draftFrom(current)
            : {
                ...captured,
                members: previous.members.map((member) => ({ ...member })),
                leadAgentId: previous.leadAgentId,
              };
        patch?.(draft);
        sent = { channelId: targetId, draft };
        return channels.command({
          type: "save",
          operationId: crypto.randomUUID(),
          channelId: targetId,
          draft,
          update: true,
        });
      });
    saving = next;
    return next;
  }

  function saveName(): void {
    const current = channel();
    if (!current) return;
    const value = fields.name.trim() || current.name;
    setFields((state) => {
      state.name = value;
    });
    void commit().then((saved) => {
      if (saved && channel()?.id === current.id && fields.name === value)
        setDirty((state) => {
          state.name = false;
        });
    });
  }

  function saveText(key: "title" | "instructions"): () => void {
    return () => {
      const current = channel();
      if (!current) return;
      const value = fields[key];
      if (key === "instructions" && instructionsTooLong(value)) return;
      void commit().then((saved) => {
        if (saved && channel()?.id === current.id && fields[key] === value)
          setDirty((state) => {
            state[key] = false;
          });
      });
    };
  }

  const browserOptions = createMemo(
    () => ["kind:members", ...(channel()?.members ?? []).map((member) => `agent:${member.agentId}`), "kind:none"],
    {
      equals: (before, after) => before.length === after.length && before.every((item, index) => item === after[index]),
    },
  );
  const browserValue = () => {
    const browser = channel()?.browser;
    if (browser?.kind === "member") return `agent:${browser.agentId}`;
    return `kind:${browser?.kind ?? "members"}`;
  };
  function browserLabel(value: string): string {
    if (value === "kind:members") return t("channel.settings.browserEveryone");
    if (value === "kind:none") return t("channel.settings.browserNone");
    const agentId = value.slice("agent:".length);
    return agentList().find((agent) => agent.id === agentId)?.name ?? t("channel.members.unavailable", { id: agentId });
  }
  function chooseBrowser(value: string | null): void {
    if (!value || value === browserValue()) return;
    const browser: ChannelBrowser =
      value === "kind:members" || value === "kind:none"
        ? { kind: value === "kind:members" ? "members" : "none" }
        : { kind: "member", agentId: value.slice("agent:".length) };
    void commit((draft) => {
      draft.browser = browser;
    });
  }

  const pictureChannel = () => (channels.pictureSupported() ? channel() : undefined);

  async function selectIcon(icon: ChannelIcon): Promise<void> {
    const current = channel();
    if (!current) return;
    const saved = await commit((draft) => {
      draft.icon = icon;
    });
    if (saved && current.imageUrl) await channels.setImage(current.id, null);
  }

  async function resetPicture(): Promise<void> {
    const current = channel();
    if (!current) return;
    const saved =
      !current.icon ||
      (await commit((draft) => {
        draft.icon = null;
      }));
    if (saved && current.imageUrl) await channels.setImage(current.id, null);
  }

  const [query, setQuery] = createSignal("");
  const peopleTotal = () => Math.max(chatPeople().length, 1);
  const total = () => peopleTotal() + members().length;
  const filtering = () => total() > FILTER_AFTER;
  const matches = (name: string) => !filtering() || query().trim() === "" || textMatches(name, query());
  const shownAgents = () => members().filter((entry) => matches(entry.agent?.name ?? entry.agentId));
  const counts = () =>
    members().length > 0
      ? t("channel.page.counts", {
          people: t("channel.page.peopleCount", { count: peopleTotal() }),
          agents: t("channel.page.agentCount", { count: members().length }),
        })
      : t("channel.page.peopleCount", { count: peopleTotal() });
  const canEditContext = () => channels.contextActionsSupported() && !channel()?.archived && channel();
  // The one entrance to the Add people window.
  const openAddPeople = () => setPeopleOpen(true);

  return (
    <div class="channel-editor group-settings">
      <header class="gs-hero">
        <Show when={pictureChannel()}>
          {(current) => (
            <ChannelPictureEditor
              members={current().members}
              people={current().people}
              profiles={channels.people()}
              channelId={current().id}
              name={current().name}
              agents={agentList()}
              icon={current().icon}
              imageUrl={current().imageUrl}
              onSetImage={(image) => channels.setImage(current().id, image)}
              onSelectIcon={selectIcon}
              onReset={resetPicture}
            />
          )}
        </Show>
        <ClickToEdit
          class="gs-name"
          value={fields.name}
          placeholder={t("channel.form.namePlaceholder")}
          buttonLabel={t("channel.page.nameEdit", { value: fields.name })}
          inputLabel={t("channel.form.name")}
          maxlength={INPUT_LIMITS.agentName}
          onInput={(name) => {
            setFields((state) => {
              state.name = name;
            });
            setDirty((state) => {
              state.name = true;
            });
          }}
          onCommit={saveName}
        />
        <p class="gs-counts">{counts()}</p>
        <ClickToEdit
          class="gs-description"
          value={fields.title}
          placeholder={t("channel.page.descriptionEmpty")}
          buttonLabel={t("channel.page.descriptionEdit", {
            value: fields.title.trim() || t("channel.page.descriptionEmpty"),
          })}
          inputLabel={t("channel.page.descriptionLabel")}
          maxlength={INPUT_LIMITS.agentTitle}
          onInput={(title) => {
            setFields((state) => {
              state.title = title;
            });
            setDirty((state) => {
              state.title = true;
            });
          }}
          onCommit={saveText("title")}
        />
      </header>

      <nav class="gs-quick" aria-label={t("channel.page.quick")}>
        <Show when={channels.groupChatSupported() && canAddPeople()}>
          <QuickAction
            icon={<UserPlus aria-hidden="true" />}
            label={t("channel.group.peopleAdd")}
            onClick={openAddPeople}
          />
        </Show>
        <Popover.Root
          open={picker.open}
          onOpenChange={setPickerOpen}
          placement={picker.placement}
          flip={false}
          modal={false}
        >
          <Popover.Trigger ref={pickerTrigger} class="gs-quick-action">
            <Plus aria-hidden="true" />
            <span>{t("channel.members.add")}</span>
          </Popover.Trigger>
          <Popover.Portal>
            <Popover.Content ref={(element) => (pickerPanel = element)} class="ui-action-menu channel-member-menu">
              <ContentExitMotion panel={() => pickerPanel} />
              <Popover.Title class="sr-only">{t("channel.members.add")}</Popover.Title>
              <label class="search-field channel-member-search">
                <Search class="channel-search-icon" aria-hidden="true" />
                <Input
                  ref={(element: HTMLInputElement) => (pickerSearch = element)}
                  type="search"
                  aria-label={t("channel.create.searchAgents")}
                  placeholder={t("channel.create.searchAgents")}
                  value={picker.search}
                  onValueChange={(search) =>
                    setPicker((state) => {
                      state.search = search;
                    })
                  }
                  onKeyDown={(event: KeyboardEvent) => {
                    if (event.key === "ArrowDown" && focusFirstOption()) event.preventDefault();
                  }}
                />
              </label>
              <Show
                when={matching().length}
                fallback={
                  <p class="channel-member-menu-empty" role="status">
                    {t("channel.create.noMatches")}
                  </p>
                }
              >
                <Listbox.Root
                  as="div"
                  ref={(element: HTMLElement) => {
                    pickerFades.bind(element);
                    element.addEventListener("keydown", typeIntoSearch, { capture: true });
                  }}
                  class={["channel-member-options", pickerFades.classes()]}
                  onScroll={pickerFades.measure}
                  aria-label={t("channel.members.add")}
                  options={matching()}
                  optionValue="id"
                  optionTextValue="name"
                  selectionMode="single"
                  shouldFocusWrap
                  shouldSelectOnPressUp
                  onChange={(keys) => {
                    const agentId = keys.values().next().value;
                    if (agentId) addMember(agentId);
                  }}
                  renderItem={(item) => (
                    <Listbox.Item item={item} class="channel-member-option">
                      <AgentAvatar agent={item.rawValue} />
                      {item.rawValue.name}
                    </Listbox.Item>
                  )}
                />
              </Show>
            </Popover.Content>
          </Popover.Portal>
        </Popover.Root>
        <Show when={props.onSearch}>
          {(search) => (
            <QuickAction icon={<Search aria-hidden="true" />} label={t("channel.page.search")} onClick={search()} />
          )}
        </Show>
        <Show when={chatMute?.supported() && channel() ? channel() : undefined}>
          {(current) => (
            <ChatMuteQuickAction
              muted={chatMute?.muted(current().id) ?? false}
              onSetMuted={(muted, until) => chatMute?.setMuted(current().id, muted, until)}
            />
          )}
        </Show>
      </nav>

      <section class="gs-section" aria-labelledby="gs-members-title">
        <h3 id="gs-members-title" class="sr-only">
          {t("channel.page.members")}
        </h3>
        <Show when={filtering()}>
          <label class="search-field gs-filter">
            <Search class="channel-search-icon" aria-hidden="true" />
            <Input
              type="search"
              aria-label={t("channel.page.filter")}
              placeholder={t("channel.page.filter")}
              value={query()}
              onValueChange={setQuery}
            />
          </label>
        </Show>
        <GroupHeading id="gs-people-title" title={t("channel.page.peopleTitle")} count={peopleTotal()} />
        <Show when={channel()}>
          {(current) => (
            <GroupPeopleBlock
              channelId={current().id}
              view={groupView}
              matches={matches}
              agentCount={members().length}
            />
          )}
        </Show>
        <GroupHeading id="gs-agents-title" title={t("channel.page.agentsTitle")} count={members().length} />
        <Show when={members().length > 0} fallback={<p class="gs-note">{t("channel.members.empty")}</p>}>
          <ul class="gs-card gs-list" aria-labelledby="gs-agents-title">
            <For each={shownAgents()}>
              {(entry) => (
                <li class="gs-person">
                  <ChannelMemberRow
                    agent={entry.agent}
                    fallbackName={t("channel.members.unavailable", { id: entry.agentId })}
                    actions={
                      <ItemActions>
                        <Show when={entry.agent}>
                          {(agent) => (
                            <Tooltip.Root openDelay={250} closeDelay={75} placement="top" gutter={8}>
                              <Tooltip.Trigger
                                type="button"
                                class={buttonVariants({
                                  variant: "ghost",
                                  size: "icon-xs",
                                  class: "ui-icon-button channel-lead-toggle",
                                })}
                                aria-pressed={channel()?.leadAgentId === entry.agentId ? "true" : "false"}
                                aria-label={
                                  channel()?.leadAgentId === entry.agentId
                                    ? t("channel.members.isLead", { name: agent().name })
                                    : t("channel.members.makeLeadLabel", { name: agent().name })
                                }
                                onClick={() =>
                                  void commit((draft) => {
                                    draft.leadAgentId = entry.agentId;
                                  })
                                }
                              >
                                <Crown aria-hidden="true" />
                              </Tooltip.Trigger>
                              <Tooltip.Portal>
                                <Tooltip.Content class="ui-tooltip">
                                  {channel()?.leadAgentId === entry.agentId
                                    ? t("channel.members.lead")
                                    : t("channel.members.makeLead")}
                                </Tooltip.Content>
                              </Tooltip.Portal>
                            </Tooltip.Root>
                          )}
                        </Show>
                        <IconButton
                          size="icon-xs"
                          variant="ghost"
                          class="channel-member-remove"
                          label={
                            entry.agent
                              ? t("channel.members.remove", { name: entry.agent.name })
                              : t("channel.members.removeUnavailable", { id: entry.agentId })
                          }
                          onClick={() => void commit((draft) => toggleChannelMember(draft, entry.agentId, false))}
                        >
                          <X aria-hidden="true" />
                        </IconButton>
                      </ItemActions>
                    }
                  />
                </li>
              )}
            </For>
            <Show when={shownAgents().length === 0}>
              <li class="gs-empty">{t("channel.page.filterNone")}</li>
            </Show>
          </ul>
        </Show>
        <p class="gs-note">{t("channel.page.peopleNote")}</p>
      </section>

      <section class="gs-section" aria-labelledby="gs-work-title">
        <GroupHeading id="gs-work-title" title={t("channel.page.work.title")} />
        <div class="gs-card gs-rules">
          <label class="gs-rules-label" for="gs-rules-input">
            <FileText aria-hidden="true" />
            <span>{t("channel.page.rules")}</span>
          </label>
          <ResizableTextarea
            id="gs-rules-input"
            class="settings-instructions-input"
            rows="3"
            aria-label={t("channel.form.instructionsLabel")}
            resizeLabel={t("channel.form.instructionsResize")}
            placeholder={t("channel.page.rulesPlaceholder")}
            invalid={instructionsTooLong(fields.instructions)}
            value={fields.instructions}
            onValueChange={(instructions) => {
              setFields((state) => {
                state.instructions = instructions;
              });
              setDirty((state) => {
                state.instructions = true;
              });
            }}
            onBlur={saveText("instructions")}
          />
          <InstructionsLimit text={fields.instructions} />
        </div>
        <Show when={channels.browserSupported()}>
          <div class="gs-card gs-browser">
            <span class="gs-browser-label" id="gs-browser-label">
              <Globe2 aria-hidden="true" />
              <span>{t("channel.settings.browser")}</span>
            </span>
            <Select<string>
              options={browserOptions()}
              value={browserValue()}
              onChange={chooseBrowser}
              disabled={channel()?.archived === true}
              itemComponent={(selectProps) => (
                <SelectItem item={selectProps.item}>{browserLabel(selectProps.item.rawValue)}</SelectItem>
              )}
            >
              <SelectTrigger aria-label={t("channel.settings.browser")} class="gs-browser-select">
                <SelectValue<string>>
                  {(state) => {
                    const value = state.selectedOption();
                    return value && browserLabel(value);
                  }}
                </SelectValue>
              </SelectTrigger>
              <SelectContent />
            </Select>
          </div>
        </Show>
        <SettingsLinkGroup class="gs-card gs-links">
          <SettingsLinkRow
            icon={<Brain aria-hidden="true" />}
            label={t("channel.settings.memories")}
            value={t("channel.settings.memoryCount", { count: props.memoryCount })}
            onClick={props.onOpenMemories}
          />
          <SettingsLinkRow
            icon={<Clock3 aria-hidden="true" />}
            label={t("channel.settings.routines")}
            value={t("channel.settings.routineCount", { count: props.routineCount })}
            onClick={props.onOpenRoutines}
          />
          <Show when={props.folders}>
            {(folders) => (
              <ChannelFoldersRow
                folders={folders()}
                onOpen={props.onOpenFolders}
                icon={<Folder aria-hidden="true" />}
              />
            )}
          </Show>
        </SettingsLinkGroup>
        <Show when={channel()?.agentsAnswer !== undefined && (channel()?.members.length ?? 0) > 0}>
          <div class="gs-card gs-browser">
            <span class="gs-browser-label" id="gs-answer-label">
              <MessagesSquare aria-hidden="true" />
              <span>{t("channel.settings.agentsAnswer")}</span>
            </span>
            <Select<ChannelAgentsAnswer>
              options={[...CHANNEL_AGENTS_ANSWER_MODES]}
              value={channel()?.agentsAnswer ?? "auto"}
              onChange={(agentsAnswer) => {
                if (agentsAnswer && agentsAnswer !== channel()?.agentsAnswer)
                  void commit((draft) => {
                    draft.agentsAnswer = agentsAnswer;
                  });
              }}
              disabled={channel()?.archived === true}
              itemComponent={(selectProps) => (
                <SelectItem item={selectProps.item}>{t(AGENTS_ANSWER_LABELS[selectProps.item.rawValue])}</SelectItem>
              )}
            >
              <SelectTrigger aria-label={t("channel.settings.agentsAnswer")} class="gs-browser-select">
                <SelectValue<ChannelAgentsAnswer>>
                  {(state) => {
                    const value = state.selectedOption();
                    return value && t(AGENTS_ANSWER_LABELS[value]);
                  }}
                </SelectValue>
              </SelectTrigger>
              <SelectContent />
            </Select>
          </div>
        </Show>
        <Show when={channels.isolationSupported()}>
          <SwitchField
            class="gs-card gs-switch"
            checked={channel()?.isolated === true}
            onChange={(isolated) =>
              void commit((draft) => {
                draft.isolated = isolated;
              })
            }
            label={t("channel.settings.isolated")}
            description={t("channel.settings.isolatedDescription")}
          />
        </Show>
        <p class="gs-note">{t("channel.page.work.note")}</p>
      </section>

      <Show when={canEditContext()}>
        {(current) => (
          <section class="gs-section" aria-labelledby="gs-history-title">
            <GroupHeading id="gs-history-title" title={t("channel.page.history.title")} />
            <ChannelContextActions
              part="history"
              channelName={current().name}
              startNewConversation={() => channels.clearContext(current().id)}
              compact={compactBlocked() === current().id ? undefined : () => channels.compactContext(current().id)}
            />
          </section>
        )}
      </Show>

      <Show when={canEditContext()}>
        {(current) => (
          <Show when={deleteHistoryAction(current().id)}>
            {(remove) => (
              <section class="gs-section gs-danger">
                <ChannelContextActions
                  part="delete"
                  channelName={current().name}
                  startNewConversation={() => channels.clearContext(current().id)}
                  deleteHistory={remove()}
                />
              </section>
            )}
          </Show>
        )}
      </Show>

      <Show when={peopleOpen() && channel()}>
        {(current) => (
          <ChannelPeopleDialog
            channelId={current().id}
            view={groupView}
            startInAdd
            onClose={() => setPeopleOpen(false)}
          />
        )}
      </Show>
    </div>
  );
}

import {
  VISITING_AGENT_BRIEF_LIMIT,
  VISITING_AGENT_DAILY_LIMIT,
  VISITING_AGENT_DAILY_LIMIT_MAX,
  VISITING_AGENTS_LIMIT,
  VISITING_AGENTS_OF_PERSON,
  type VisitingAgent,
} from "@codebot/contracts/visiting-agents";
import {
  Alert,
  AlertDescription,
  Badge,
  Bot,
  Button,
  Dialog,
  Field,
  IconButton,
  Input,
  Item,
  ItemContent,
  ItemDescription,
  ItemMedia,
  ItemTitle,
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
  Settings,
  SwitchField,
  Textarea,
  X,
} from "@codebot/ui";
import { AgentAvatar } from "@codebot/ui/features/agents/AgentAvatar";
import { useText } from "@codebot/ui/text";
import { createEffect, createMemo, createSignal, createStore, For, onSettled, Show, untrack } from "solid-js";
import { lookProfile } from "./agent-look-profile";
import { useChannels } from "./channels-context";
import type { OwnAgent } from "./group-chat-port";

function useVisitingAgents(channelId: () => string) {
  const channels = useChannels();
  createEffect(
    () => (channels.visiting.supported() ? channelId() : null),
    (id) => {
      if (id) void channels.visiting.load(id);
    },
  );
  onSettled(() => {
    const reload = () => untrack(() => void channels.visiting.load(channelId()));
    window.addEventListener("focus", reload);
    return () => window.removeEventListener("focus", reload);
  });
  return () => channels.visiting.of(channelId());
}

export function VisitingAgentLines(props: { channelId: string }) {
  const { t } = useText();
  const chat = useVisitingAgents(() => props.channelId);
  const line = (agent: VisitingAgent): string | null => {
    const { name, state } = agent;
    if (state === "working") return t("visiting-agents.line.working", { name });
    if (state === "failed") return t("visiting-agents.line.failed", { name });
    if (agent.waiting === 0) return null;
    const owner = agent.ownerName;
    if (state === "offline") return t("visiting-agents.line.offline", { name, owner });
    if (state === "limit") return t("visiting-agents.line.limit", { name });
    if (state === "paused") return t("visiting-agents.line.paused", { name, owner });
    return null;
  };
  const lines = () => chat().agents.flatMap((agent) => line(agent) ?? []);
  return (
    <For each={lines()}>
      {(text) => (
        <p class="channel-wait-note" role="status">
          {text}
        </p>
      )}
    </For>
  );
}

export function VisitingTrustSwitch(props: { channelId: string; memberId: string }) {
  const channels = useChannels();
  const { t } = useText();
  const [state, setState] = createStore<{ pending: boolean; error: string | null }>({ pending: false, error: null });
  const chat = () => channels.visiting.of(props.channelId);
  async function change(mayBring: boolean): Promise<void> {
    setState((draft) => {
      draft.pending = true;
      draft.error = null;
    });
    const { channelId, memberId } = props;
    const result = await channels.visiting.act({ channelId, action: "trust", memberId, mayBring });
    setState((draft) => {
      draft.pending = false;
      draft.error = result.ok ? null : result.message;
    });
  }
  return (
    <Show when={channels.visiting.supported() && chat().canTrust}>
      <SwitchField
        class="visiting-trust"
        size="default"
        checked={chat().trusted.includes(props.memberId)}
        disabled={state.pending}
        onChange={(value) => void change(value)}
        label={t("visiting-agents.trust")}
      />
      <Show when={state.error}>
        {(message) => (
          <p class="gs-note" role="alert">
            {message()}
          </p>
        )}
      </Show>
    </Show>
  );
}

export function VisitingAgentsBlock(props: {
  channelId: string;
  matches?: (name: string) => boolean;
  hideBring?: boolean | undefined;
}) {
  const channels = useChannels();
  const { t } = useText();
  const chat = useVisitingAgents(() => props.channelId);
  const [state, setState] = createStore<{
    confirming: string | null;
    pending: boolean;
    error: string | null;
    dialog: "bring" | string | null;
  }>({ confirming: null, pending: false, error: null, dialog: null });
  const shown = () => chat().agents.filter((agent) => props.matches?.(agent.name) !== false);
  const edited = () => chat().agents.find((agent) => agent.agentId === state.dialog && agent.mine);
  const own = (agent: VisitingAgent) =>
    agent.mine !== undefined || agent.ownerMemberId === (channels.selfMemberId() ?? "");
  const removable = (agent: VisitingAgent) => own(agent) || chat().canTrust;
  const byline = (agent: VisitingAgent) =>
    own(agent) ? t("visiting-agents.byline.mine") : t("visiting-agents.byline", { owner: agent.ownerName });
  const status = (agent: VisitingAgent): string => {
    const values = { byline: byline(agent) };
    if (agent.state === "working") return t("visiting-agents.state.working", values);
    if (agent.state === "offline") return t("visiting-agents.state.offline", values);
    if (agent.state === "limit") return t("visiting-agents.state.limit", values);
    if (agent.state === "paused") return t("visiting-agents.state.paused", values);
    if (agent.state === "failed") return t("visiting-agents.state.failed", values);
    return values.byline;
  };
  const open = (dialog: string | null) =>
    setState((draft) => {
      draft.dialog = dialog;
    });
  const ask = (agentId: string | null) =>
    setState((draft) => {
      draft.confirming = agentId;
      draft.error = null;
    });
  async function remove(agentId: string): Promise<void> {
    setState((draft) => {
      draft.pending = true;
    });
    const result = await channels.visiting.act({ channelId: props.channelId, action: "remove", agentId });
    setState((draft) => {
      draft.pending = false;
      draft.confirming = null;
      draft.error = result.ok ? null : result.message;
    });
  }
  return (
    <Show
      when={channels.visiting.supported() && (chat().agents.length > 0 || chat().mayBring || chat().canTrust)}
      fallback={
        <Show when={channels.visiting.tooOld()}>
          <p class="gs-note visiting-old">{t("visiting-agents.hostOld")}</p>
        </Show>
      }
    >
      <Show when={state.error}>
        {(message) => (
          <Alert tone="danger" role="alert" class="gs-alert">
            <AlertDescription>{message()}</AlertDescription>
          </Alert>
        )}
      </Show>
      <Show when={shown().length > 0}>
        <ul class="gs-card gs-list visiting-agents">
          <For each={shown()}>
            {(agent) => (
              <li class="gs-person">
                <Item size="compact" class="channel-member group-person-row">
                  <ItemMedia>
                    <AgentAvatar agent={channels.visiting.profile(props.channelId, agent.agentId)} />
                  </ItemMedia>
                  <ItemContent>
                    <ItemTitle>
                      <span dir="auto">{agent.name}</span>
                      <Badge variant="secondary">{t("visiting-agents.badge")}</Badge>
                    </ItemTitle>
                    <ItemDescription>{status(agent)}</ItemDescription>
                    <Show when={agent.mine}>
                      {(mine) => (
                        <ItemDescription>
                          {t("visiting-agents.used", {
                            used: String(mine().usedToday),
                            limit: String(mine().dailyLimit),
                          })}
                        </ItemDescription>
                      )}
                    </Show>
                  </ItemContent>
                  <Show
                    when={state.confirming === agent.agentId}
                    fallback={
                      <>
                        <Show when={agent.mine}>
                          <IconButton
                            label={t("visiting-agents.settings", { name: agent.name })}
                            variant="ghost"
                            onClick={() => open(agent.agentId)}
                          >
                            <Settings />
                          </IconButton>
                        </Show>
                        <Show when={removable(agent)}>
                          <IconButton
                            label={t("visiting-agents.remove", { name: agent.name })}
                            variant="ghost"
                            class="group-person-remove"
                            onClick={() => ask(agent.agentId)}
                          >
                            <X />
                          </IconButton>
                        </Show>
                      </>
                    }
                  >
                    <span class="group-person-confirm">
                      <Button
                        type="button"
                        size="sm"
                        variant="destructive"
                        disabled={state.pending}
                        aria-label={t("visiting-agents.remove", { name: agent.name })}
                        onClick={() => void remove(agent.agentId)}
                      >
                        {t("channel.group.remove.confirm")}
                      </Button>
                      <Button type="button" size="sm" variant="ghost" onClick={() => ask(null)}>
                        {t("channel.group.remove.cancel")}
                      </Button>
                    </span>
                  </Show>
                </Item>
              </li>
            )}
          </For>
        </ul>
      </Show>
      <Show when={chat().canTrust}>
        <p class="gs-note">{t("visiting-agents.trustNote")}</p>
      </Show>
      <Show when={chat().mayBring && !props.hideBring}>
        <Button type="button" variant="secondary" class="visiting-bring" onClick={() => open("bring")}>
          <Bot aria-hidden="true" />
          {t("visiting-agents.bring")}
        </Button>
      </Show>
      <Show when={state.dialog === "bring"}>
        <VisitingAgentDialog channelId={props.channelId} onClose={() => open(null)} />
      </Show>
      <Show when={edited()}>
        {(agent) => (
          <VisitingAgentDialog channelId={props.channelId} agent={untrack(agent)} onClose={() => open(null)} />
        )}
      </Show>
    </Show>
  );
}

type Choice = OwnAgent & { reason: string | null };

const NAME_SIGNS = /[\s@[\]()<>`\\]/gu;

export function VisitingAgentDialog(props: { channelId: string; agent?: VisitingAgent; onClose: () => void }) {
  const channels = useChannels();
  const { t } = useText();
  const agent = untrack(() => props.agent);
  const [own, setOwn] = createSignal<OwnAgent[] | "failed" | null>(null);
  const [layer, setLayer] = createSignal<HTMLElement>();
  const [state, setState] = createStore<{
    picked: Choice | null;
    brief: string;
    limit: string;
    paused: boolean;
    pending: boolean;
    error: string | null;
  }>({
    picked: null,
    brief: agent?.mine?.brief ?? "",
    limit: String(agent?.mine?.dailyLimit ?? VISITING_AGENT_DAILY_LIMIT),
    paused: agent?.mine?.paused ?? false,
    pending: false,
    error: null,
  });
  const loadOwn = () => {
    setOwn(null);
    void channels.visiting.ownAgents().then(setOwn, () => setOwn("failed"));
  };
  onSettled(() => {
    if (!agent) loadOwn();
  });
  const chat = () => channels.visiting.of(props.channelId);
  const full = (): string | null => {
    if (agent) return null;
    const self = channels.selfMemberId() ?? "";
    const mine = chat().agents.filter((entry) => entry.mine !== undefined || entry.ownerMemberId === self).length;
    if (mine >= VISITING_AGENTS_OF_PERSON)
      return t("visiting-agents.bring.full.mine", { count: String(VISITING_AGENTS_OF_PERSON) });
    if (chat().agents.length >= VISITING_AGENTS_LIMIT)
      return t("visiting-agents.bring.full.chat", { count: String(VISITING_AGENTS_LIMIT) });
    return null;
  };
  const choices = createMemo((): Choice[] => {
    const list = own();
    if (list === null || list === "failed") return [];
    const here = new Set(chat().agents.map((entry) => entry.mine?.localAgentId));
    const names = new Set(chat().agents.map((entry) => entry.name.trim().toLowerCase()));
    const reason = (entry: OwnAgent): string | null => {
      if (here.has(entry.id)) return t("visiting-agents.bring.reason.here");
      if (!entry.canVisit) return t("visiting-agents.bring.reason.provider");
      if (entry.name.replace(NAME_SIGNS, "") === "") return t("visiting-agents.bring.reason.name");
      const name = entry.name.trim().toLowerCase();
      return names.has(name) || name === "everyone" ? t("visiting-agents.bring.reason.nameTaken") : null;
    };
    const all = list.map((entry) => ({ ...entry, reason: reason(entry) }));
    return [...all.filter((entry) => entry.reason === null), ...all.filter((entry) => entry.reason !== null)];
  });
  const free = () => choices().some((entry) => entry.reason === null);
  const limit = () => {
    const value = Number(state.limit);
    return Number.isInteger(value) && value >= 1 && value <= VISITING_AGENT_DAILY_LIMIT_MAX ? value : null;
  };
  const missing = (): string | null => {
    if (state.pending) return null;
    if (!agent && state.picked === null)
      return free() && full() === null ? t("visiting-agents.bring.missing.agent") : null;
    return limit() === null
      ? t("visiting-agents.bring.missing.limit", { max: String(VISITING_AGENT_DAILY_LIMIT_MAX) })
      : null;
  };
  const ready = () =>
    limit() !== null && (agent !== undefined || (state.picked !== null && full() === null)) && !state.pending;
  async function save(): Promise<void> {
    const dailyLimit = limit();
    if (dailyLimit === null || !ready()) return;
    const { channelId } = props;
    const brief = state.brief.trim();
    const { paused, picked } = state;
    setState((draft) => {
      draft.pending = true;
      draft.error = null;
    });
    const result = agent
      ? await channels.visiting.act({ channelId, action: "set", agentId: agent.agentId, brief, dailyLimit, paused })
      : await channels.visiting.act({
          channelId,
          action: "bring",
          localAgentId: picked?.id ?? "",
          brief,
          dailyLimit,
        });
    setState((draft) => {
      draft.pending = false;
      if (!result.ok) draft.error = result.message;
    });
    if (result.ok) props.onClose();
  }
  return (
    <Dialog.Root open onOpenChange={(open) => !open && props.onClose()}>
      <Dialog.Portal>
        <Dialog.Overlay class="channel-dialog-backdrop" ref={setLayer}>
          <Dialog.Content class="channel-create-dialog group-chat-dialog visiting-dialog">
            <header class="channel-dialog-header">
              <Dialog.Title>
                {agent ? t("visiting-agents.edit.title", { name: agent.name }) : t("visiting-agents.bring.title")}
              </Dialog.Title>
              <IconButton label={t("visiting-agents.close")} variant="ghost" onClick={props.onClose}>
                <X />
              </IconButton>
            </header>
            <form
              class="visiting-form"
              onSubmit={(event) => {
                event.preventDefault();
                void save();
              }}
            >
              <div class="visiting-explain">
                <p>{t("visiting-agents.bring.body")}</p>
                <p>{t("visiting-agents.bring.cost")}</p>
              </div>
              <Show when={state.error}>
                {(message) => (
                  <Alert tone="danger" role="alert">
                    <AlertDescription>{message()}</AlertDescription>
                  </Alert>
                )}
              </Show>
              <Show when={!agent}>
                <Show when={own() === null}>
                  <p class="group-chat-hint visiting-loading" role="status">
                    {t("visiting-agents.bring.loading")}
                  </p>
                </Show>
                <Show when={own() === "failed"}>
                  <Alert tone="danger" role="alert" class="visiting-load-failed">
                    <AlertDescription>{t("visiting-agents.bring.loadFailed")}</AlertDescription>
                    <Button type="button" size="sm" variant="secondary" onClick={loadOwn}>
                      {t("visiting-agents.bring.retry")}
                    </Button>
                  </Alert>
                </Show>
                <Show when={Array.isArray(own())}>
                  <Show when={full()}>
                    {(message) => (
                      <Alert tone="warning" role="status">
                        <AlertDescription>{message()}</AlertDescription>
                      </Alert>
                    )}
                  </Show>
                  <Show
                    when={choices().length > 0}
                    fallback={<p class="group-chat-hint visiting-none">{t("visiting-agents.bring.none")}</p>}
                  >
                    <Select<Choice>
                      class="visiting-select"
                      options={choices()}
                      optionValue="id"
                      optionTextValue="name"
                      optionDisabled={(entry) => entry.reason !== null}
                      disabled={full() !== null || !free()}
                      value={state.picked}
                      placeholder={t("visiting-agents.bring.choose")}
                      onChange={(next) =>
                        setState((draft) => {
                          draft.picked = next;
                        })
                      }
                      itemComponent={(item) => (
                        <SelectItem item={item.item} class="visiting-choice">
                          <AgentAvatar agent={lookProfile(item.item.rawValue.id, "", item.item.rawValue.look)} />
                          <span class="visiting-choice-name" dir="auto">
                            {item.item.rawValue.name}
                          </span>
                          <Show when={item.item.rawValue.reason}>
                            {(reason) => <span class="visiting-choice-reason">{reason()}</span>}
                          </Show>
                        </SelectItem>
                      )}
                    >
                      <SelectTrigger aria-label={t("visiting-agents.bring.agent")}>
                        <SelectValue<Choice>>
                          {(value) => (
                            <Show when={value.selectedOption()} keyed>
                              {(chosen) => (
                                <span class="visiting-chosen">
                                  <AgentAvatar agent={lookProfile(chosen.id, "", chosen.look)} />
                                  <span dir="auto">{chosen.name}</span>
                                </span>
                              )}
                            </Show>
                          )}
                        </SelectValue>
                      </SelectTrigger>
                      <SelectContent mount={layer()} class="visiting-choices" />
                    </Select>
                    <Show when={!free()}>
                      <p class="group-chat-hint visiting-none">{t("visiting-agents.bring.noneFree")}</p>
                      <ul class="visiting-blocked">
                        <For each={choices()}>
                          {(entry) => (
                            <li class="visiting-blocked-row">
                              <span class="visiting-chosen">
                                <AgentAvatar agent={lookProfile(entry.id, "", entry.look)} />
                                <span dir="auto">{entry.name}</span>
                              </span>
                              <span>{entry.reason}</span>
                            </li>
                          )}
                        </For>
                      </ul>
                    </Show>
                  </Show>
                </Show>
              </Show>
              <Field label={t("visiting-agents.bring.brief")} description={t("visiting-agents.bring.briefNote")}>
                <Textarea
                  rows={3}
                  maxlength={VISITING_AGENT_BRIEF_LIMIT}
                  placeholder={t("visiting-agents.bring.briefPlaceholder")}
                  value={state.brief}
                  onValueChange={(value) =>
                    setState((draft) => {
                      draft.brief = value;
                    })
                  }
                />
              </Field>
              <Field label={t("visiting-agents.bring.limit")}>
                <Input
                  class="visiting-limit"
                  type="number"
                  inputmode="numeric"
                  min={1}
                  max={VISITING_AGENT_DAILY_LIMIT_MAX}
                  step={1}
                  invalid={limit() === null}
                  value={state.limit}
                  onValueChange={(value) =>
                    setState((draft) => {
                      draft.limit = value;
                    })
                  }
                />
              </Field>
              <Show when={agent}>
                <SwitchField
                  size="default"
                  checked={state.paused}
                  onChange={(value) =>
                    setState((draft) => {
                      draft.paused = value;
                    })
                  }
                  label={t("visiting-agents.edit.paused")}
                />
              </Show>
              <Show when={missing()}>
                {(text) => (
                  <p class="group-chat-hint visiting-missing" role="status">
                    {text()}
                  </p>
                )}
              </Show>
              <footer class="visiting-actions">
                <Button type="button" variant="ghost" onClick={props.onClose}>
                  {t("visiting-agents.cancel")}
                </Button>
                <Button type="submit" disabled={!ready()}>
                  {agent ? t("visiting-agents.edit.save") : t("visiting-agents.bring.confirm")}
                </Button>
              </footer>
            </form>
          </Dialog.Content>
        </Dialog.Overlay>
      </Dialog.Portal>
    </Dialog.Root>
  );
}

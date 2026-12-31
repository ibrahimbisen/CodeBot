import { removeAttachmentReferences } from "@codebot/contracts/attachment-references";
import { chatVisualReply } from "@codebot/contracts/chat-visual";
import type {
  AgentApproval,
  AgentDockBackupModel,
  AgentDockPrompt,
  AgentDockTakeover,
  AgentDockUsageLimit,
  BrowserTab,
  DraftAttachment,
  LocalBrowserSecretResponse,
} from "@codebot/contracts/ipc";
import {
  AppWindow,
  ArrowUp,
  Bubble,
  BubbleContent,
  Button,
  DropdownMenu,
  Ellipsis,
  IconButton,
  Maximize2,
  PanelRight,
  Pin,
  PinOff,
  Plus,
  X,
} from "@codebot/ui";
import { createMemo, createSignal, For, onCleanup, Show } from "solid-js";
import { createScrollFades } from "../../components/createScrollFades";
import { QuestionPromptBubble } from "../../components/QuestionPromptBubble";
import { TypingDots } from "../../components/TypingDots";
import type { AgentMessage, ComposerAgent } from "../../data";
import { useText } from "../../text";
import { AgentAvatar } from "../agents/AgentAvatar";
import { ChannelAvatar } from "../channels/ChannelAvatar";
import { chatBubbleColor } from "../conversation/BackdropBubbles";
import { UsageLimitAskCard } from "../conversation/BackupModels";
import { ComposerAttachmentRow, type ComposerPendingImage } from "../conversation/ComposerAttachmentRow";
import { ComposerEditor, type ComposerPasteResult, type ComposerSelection } from "../conversation/ComposerEditor";
import { ApprovalCard, BrowserTakeoverCard } from "../conversation/ConversationPrompts";
import { createClearScreen } from "../conversation/createClearScreen";
import { createComposerRowsResize } from "../conversation/createComposerRowsResize";
import { CrossServerMessage, isCrossServerMarker } from "../conversation/cross-server";
import { MarkdownMessageText } from "../conversation/MarkdownMessageText";
import { DRAFT_THREAD_ID } from "../conversation/threads/thread-types";
import { ComposerVoiceControls, type VoicePhase } from "../conversation/VoiceRecordingMorph";
import { SidebarWaitIcon } from "../sidebar/SidebarAgentIndicator";
import { SIDEBAR_WAIT_ACTION, SIDEBAR_WAIT_TITLE } from "../sidebar/sidebar-filtering";
import type { SidebarWaitReason } from "../sidebar/sidebar-types";
import type { AgentDockSeat } from "./AgentDock";
import { type AgentDockThreadChoices, AgentDockThreadMenu } from "./AgentDockThreadMenu";
import { type AgentDockPendingMessage, isOwnDockMessage, pendingMessageDelivered } from "./agent-dock-pending";

const VISIBLE_MESSAGES = 60;
const STICK_TO_END_PX = 80;
const THUMB_INSET_PX = 6;
const THUMB_MIN_PX = 24;
const THUMB_HIDE_MS = 900;
const SCROLL_INPUT_MS = 1000;

export interface AgentDockChatModel {
  thread?: { taskId: string; title: string } | null | undefined;
  threads?: AgentDockThreadChoices | null | undefined;
  messages: readonly AgentMessage[];
  loading?: boolean | undefined;
  notice?: string | null | undefined;
  working: boolean;
  wait: SidebarWaitReason | null;
  approval?: { approval: AgentApproval; attempt: number } | null | undefined;
  prompt?: AgentDockPrompt | null | undefined;
  takeover?: AgentDockTakeover | null | undefined;
  usageLimit?: AgentDockUsageLimit | null | undefined;
}

export interface AgentDockChatAnswers {
  approval: (approval: AgentApproval, decision: "accept" | "decline") => Promise<boolean>;
  prompt: (prompt: AgentDockPrompt, answers: Record<string, string[]>) => Promise<boolean>;
  takeover: (takeover: AgentDockTakeover, decision: "complete" | "cancel") => Promise<boolean>;
  takeoverDone?: ((takeover: AgentDockTakeover) => boolean) | undefined;
  openTakeover?: ((takeover: AgentDockTakeover) => void) | undefined;
  secret: (takeover: AgentDockTakeover, input: LocalBrowserSecretResponse) => Promise<void>;
  usageLimitSend: (limit: AgentDockUsageLimit, option: AgentDockBackupModel, remember: boolean) => Promise<void>;
  usageLimitWait: (limit: AgentDockUsageLimit) => void;
}

export interface AgentDockKeptRecording {
  onRetry: () => void;
  onDiscard: () => void;
}

export interface AgentDockChatVoice {
  phase: VoicePhase;
  levels: readonly number[];
  elapsedSeconds: number;
  liveText: string;
  modelProgress: number | null;
  blocked: boolean;
  onStart: () => void;
  onCancel: () => void;
  onFinish: () => void;
  onSend: () => void;
  kept: AgentDockKeptRecording | undefined;
}

/** The text of a message without the names of its pictures: a picture shows once, as its thumbnail. */
export function dockBody(body: string, attachments: readonly DraftAttachment[] | undefined): string {
  let shown = body;
  for (const attachment of attachments ?? [])
    if (attachment.kind === "image" && attachment.previewUrl) shown = removeAttachmentReferences(shown, attachment.id);
  return shown.trim();
}

export function isDockMessage(message: AgentMessage): boolean {
  if (message.author !== "you" && message.author !== "agent") return false;
  if (message.kind !== undefined && message.kind !== "text" && message.kind !== "error") return false;
  return message.body.trim().length > 0;
}

export function isDockDivider(message: AgentMessage): boolean {
  return message.kind === "action-marker" && message.actionMarker?.kind === "context-reset";
}

/** A message with an agent on another server: the floating chat shows its label. */
export function isDockPeerMessage(message: AgentMessage): boolean {
  return message.actionMarker?.kind === "agent-message" && isCrossServerMarker(message.actionMarker);
}

export function isDockRow(message: AgentMessage): boolean {
  return isDockMessage(message) || isDockDivider(message) || isDockPeerMessage(message);
}

export function isDockVisualReply(message: AgentMessage): boolean {
  return chatVisualReply(message) !== null;
}

export function AgentDockChat(props: {
  seat: AgentDockSeat;
  chat: AgentDockChatModel;
  draft: string;
  pending: readonly AgentDockPendingMessage[];
  /** The files of the draft, the ones of its row, and the pictures that load. */
  files?: readonly DraftAttachment[] | undefined;
  rowFiles?: readonly DraftAttachment[] | undefined;
  pendingImages?: readonly ComposerPendingImage[] | undefined;
  onPasteFiles?:
    | ((
        files: File[],
        selection: ComposerSelection,
        text?: string,
      ) => undefined | Promise<ComposerPasteResult | undefined>)
    | undefined;
  onRemoveFile?: ((file: DraftAttachment) => void) | undefined;
  error: string | null;
  notice?: string | undefined;
  sending: boolean;
  focusRequest: number;
  onDraftChange: (value: string) => void;
  onSend: () => void;
  onClose: () => void;
  pinned?: boolean | undefined;
  onPinChange?: ((pinned: boolean) => void) | undefined;
  onRemove: () => void;
  onAdd: () => void;
  onOpenInMain: () => void;
  onOpenTakeover: (takeover: AgentDockTakeover) => void;
  onOpenWindow?: (() => void) | undefined;
  onOpenThread?: ((id: string) => void) | undefined;
  onNewThread?: (() => void) | undefined;
  voice?: AgentDockChatVoice | undefined;
  agents: ComposerAgent[];
  onSelectAgent?: ((agentId: string) => void) | undefined;
  onOpenLink?: ((url: string) => void) | undefined;
  answers?: AgentDockChatAnswers | undefined;
}) {
  const { t } = useText();
  let log: HTMLDivElement | undefined;
  const fades = createScrollFades();
  onCleanup(() => fades.stop());
  const messages = createMemo(() => props.chat.messages.filter(isDockRow).slice(-VISIBLE_MESSAGES));
  const pending = createMemo(() =>
    props.pending.filter((message) => !pendingMessageDelivered(message, props.chat.messages)),
  );
  const clearScreen = createClearScreen({
    chat: () =>
      `dock:${props.seat.kind === "agent" ? props.seat.agent.id : props.seat.channel.id}:${props.chat.thread?.taskId ?? ""}`,
    rows: () => messages().map((message) => ({ id: message.id, reset: isDockDivider(message) })),
    loaded: () => !props.chat.loading,
    working: () => props.chat.working,
    rowElement: (_, id) => log?.querySelector(`[data-clear-row="${CSS.escape(id)}"]`),
    following: () => holdEnd,
    follow: () => keepAtEnd(),
    stick: () => {
      holdEnd = true;
    },
  });
  const agentSeat = () => (props.seat.kind === "agent" ? props.seat : undefined);
  const channel = () => (props.seat.kind === "channel" ? props.seat.channel : undefined);
  const name = () => (props.seat.kind === "agent" ? props.seat.agent.name : props.seat.channel.name);
  const subtitle = () => {
    if (props.chat.wait) return t(SIDEBAR_WAIT_TITLE[props.chat.wait]);
    if (props.chat.working) return t("agent.dock.working");
    if (props.chat.thread) return t("conversation.threads.current", { title: props.chat.thread.title });
    return props.seat.kind === "agent" ? props.seat.agent.title : props.seat.channel.title;
  };
  const threadSwitcher = () => {
    const choices = props.chat.threads;
    const onOpen = props.onOpenThread;
    const onNew = props.onNewThread;
    return choices && onOpen && onNew ? { choices, onOpen, onNew } : undefined;
  };
  const composerPlaceholder = () => {
    if (props.chat.threads?.activeId === DRAFT_THREAD_ID)
      return t("conversation.threads.view.newPlaceholder", { name: name() });
    if (props.chat.thread) return t("conversation.threads.view.placeholder", { name: name() });
    return t("composer.placeholder.message", { name: name() });
  };
  const peerAuthor = (message: AgentMessage): string | undefined => {
    const peers = message.exchange?.peers ?? [];
    const from = peers.find((peer) => peer.id === message.exchange?.senderAgentId);
    if (from) return t("chat.peer.agentOnServer", { agent: from.name, server: from.server });
    const to = peers[0];
    return to && t("chat.peer.toAgentOnServer", { agent: to.name, server: to.server });
  };
  const author = (message: AgentMessage): string | undefined => {
    if (message.exchange?.peers?.length) return peerAuthor(message);
    if (!channel() || isOwnDockMessage(message)) return undefined;
    if (message.senderMember) return message.senderMember.name;
    return props.agents.find((agent) => agent.id === message.senderAgentId)?.name;
  };
  const agentTint = (message: AgentMessage) => {
    if (message.author !== "agent" || message.kind === "error") return undefined;
    const seated = agentSeat()?.agent;
    const senderId = message.exchange?.senderAgentId ?? message.senderAgentId;
    const agent =
      senderId === undefined || senderId === seated?.id
        ? seated
        : props.agents.find((candidate) => candidate.id === senderId);
    return chatBubbleColor(null, { kind: "agent", agent });
  };
  const [openPeerMessages, setOpenPeerMessages] = createSignal<ReadonlySet<string>>(new Set());
  const togglePeerMessage = (id: string) =>
    setOpenPeerMessages((open) => {
      const next = new Set(open);
      if (!next.delete(id)) next.add(id);
      return next;
    });
  const peerMarker = (message: AgentMessage) => {
    const marker = message.actionMarker;
    if (marker?.kind !== "agent-message" || !isCrossServerMarker(marker)) return undefined;
    if (message.body.trim() === "" && !message.attachments?.length) return marker;
    return { ...marker, messageId: message.id, expanded: openPeerMessages().has(message.id) };
  };
  const approval = () => (props.answers ? (props.chat.approval ?? undefined) : undefined);
  const approvalKey = () => {
    const current = approval();
    return current ? `${current.approval.agentId}:${current.approval.requestId}:${current.attempt}` : undefined;
  };
  const prompt = () => (props.answers ? (props.chat.prompt ?? undefined) : undefined);
  const promptKey = () => {
    const current = prompt();
    return current ? `${current.agentId}:${current.requestId}:${current.attempt}` : undefined;
  };
  const takeover = () => (props.answers ? (props.chat.takeover ?? undefined) : undefined);
  const takeoverKey = () => {
    const current = takeover();
    return current ? `${current.request.agentId}:${current.request.requestId}:${current.attempt}` : undefined;
  };
  const usageLimit = () => (props.answers ? (props.chat.usageLimit ?? undefined) : undefined);
  const usageLimitKey = () => {
    const current = usageLimit();
    return current ? `${current.agentId}:${current.resetsAt ?? ""}:${current.attempt}` : undefined;
  };
  const answering = () => Boolean(approval() || prompt() || takeover() || usageLimit());
  const waitReason = () => (answering() ? null : props.chat.wait);
  const voicePhase = (): VoicePhase => props.voice?.phase ?? "idle";
  const recording = () => voicePhase() === "recording";
  const transcribing = () => voicePhase() === "transcribing";
  const respond = (current: AgentApproval, decision: "accept" | "decline") =>
    props.answers ? props.answers.approval(current, decision) : Promise.resolve(false);
  const answerPrompt = (current: AgentDockPrompt, answers: Record<string, string[]>) =>
    props.answers ? props.answers.prompt(current, answers) : Promise.resolve(false);
  const respondTakeover = (current: AgentDockTakeover, decision: "complete" | "cancel") =>
    props.answers ? props.answers.takeover(current, decision) : Promise.resolve(false);
  const takeoverTab = (current: AgentDockTakeover): BrowserTab | undefined => {
    const page = current.page;
    if (!page) return undefined;
    return {
      id: current.request.tabId,
      title: page.title,
      url: page.origin,
      loading: false,
      ownerThreadId: null,
      ownerAgentId: null,
    };
  };
  const takeoverSecret = (current: AgentDockTakeover) => ({
    vault: current.vault ?? undefined,
    onRespond: (input: LocalBrowserSecretResponse) =>
      props.answers ? props.answers.secret(current, input) : Promise.resolve(),
  });
  const sendOnBackup = (current: AgentDockUsageLimit, option: AgentDockBackupModel, remember: boolean) =>
    props.answers ? props.answers.usageLimitSend(current, option, remember) : Promise.resolve();
  const usageLimitModel = (current: AgentDockUsageLimit) => current.model ?? undefined;
  const usageLimitAgent = (current: AgentDockUsageLimit) => current.agentName ?? undefined;
  function submit(): void {
    if (recording()) props.voice?.onSend();
    else if (!transcribing()) props.onSend();
  }

  let thumb: HTMLDivElement | undefined;
  let holdEnd = true;
  let lastTop = 0;
  let inputAt = Number.NEGATIVE_INFINITY;
  let pointerIn = false;
  let hideTimer: ReturnType<typeof setTimeout> | undefined;

  function keepAtEnd(): void {
    if (!log || !holdEnd) return;
    const end = log.scrollHeight - log.clientHeight;
    if (Math.abs(log.scrollTop - end) < 1) return;
    log.scrollTop = end;
  }

  function placeThumb(): void {
    if (!log || !thumb) return;
    const range = log.scrollHeight - log.clientHeight;
    thumb.toggleAttribute("data-scrollable", range > 1);
    if (range <= 1) return;
    const track = log.clientHeight - 2 * THUMB_INSET_PX;
    const size = Math.max(THUMB_MIN_PX, (track * log.clientHeight) / log.scrollHeight);
    thumb.style.height = `${size}px`;
    thumb.style.transform = `translateY(${THUMB_INSET_PX + ((track - size) * log.scrollTop) / range}px)`;
  }

  function showThumb(): void {
    if (!thumb) return;
    clearTimeout(hideTimer);
    thumb.setAttribute("data-shown", "");
    if (!pointerIn) hideTimer = setTimeout(hideThumb, THUMB_HIDE_MS);
  }

  function hideThumb(): void {
    thumb?.removeAttribute("data-shown");
  }

  function markInput(): void {
    inputAt = performance.now();
  }

  function onLogScroll(): void {
    if (!log) return;
    const top = log.scrollTop;
    const atEnd = log.scrollHeight - top - log.clientHeight < STICK_TO_END_PX;
    if (atEnd) holdEnd = true;
    else if (top < lastTop) holdEnd = false;
    lastTop = top;
    fades.measure();
    placeThumb();
    if (performance.now() - inputAt < SCROLL_INPUT_MS) showThumb();
  }

  const hasImages = () => (props.rowFiles ?? []).some((file) => file.kind === "image");
  const hasRow = () => (props.rowFiles?.length ?? 0) > 0 || (props.pendingImages?.length ?? 0) > 0;

  function sendButton() {
    const label = () => (recording() ? t("composer.send.voice") : t("agent.dock.send"));
    return (
      <Button
        type="submit"
        variant="ghost"
        class="voice-button"
        aria-label={label()}
        title={label()}
        disabled={!recording() && (props.sending || transcribing() || !(props.draft.trim() || hasImages()))}
      >
        <ArrowUp aria-hidden="true" />
      </Button>
    );
  }

  const sizes = new ResizeObserver(() => {
    clearScreen.update();
    keepAtEnd();
    fades.measure();
    placeThumb();
  });
  const draftRows = createComposerRowsResize(() =>
    props.seat.kind === "agent" ? props.seat.agent.id : props.seat.channel.id,
  );
  onCleanup(() => {
    sizes.disconnect();
    clearTimeout(hideTimer);
  });

  return (
    <div class="agent-dock-chat">
      <header class="agent-dock-chat-header">
        <Show
          when={channel()}
          fallback={
            <Show when={agentSeat()}>
              {(seat) => (
                <AgentAvatar agent={seat().agent} motion="idle" mood={seat().mood} class="agent-dock-chat-avatar" />
              )}
            </Show>
          }
        >
          {(shown) => (
            <span class="agent-dock-chat-channel">
              <ChannelAvatar
                members={shown().members}
                agents={props.agents}
                layout="cluster"
                icon={shown().icon}
                imageUrl={shown().imageUrl}
                channelId={shown().id}
                name={shown().name}
              />
            </span>
          )}
        </Show>
        <div class="agent-dock-chat-title">
          <strong>{name()}</strong>
          <Show when={threadSwitcher()} fallback={<span>{subtitle()}</span>}>
            {(switcher) => (
              <AgentDockThreadMenu choices={switcher().choices} onOpen={switcher().onOpen} onNew={switcher().onNew} />
            )}
          </Show>
        </div>
        <Show when={props.onPinChange}>
          {(change) => (
            <IconButton
              label={props.pinned ? t("agent.dock.closeOnLeave") : t("agent.dock.keepOpen")}
              variant="ghost"
              class="agent-dock-icon"
              onClick={() => change()(!props.pinned)}
            >
              <Show when={props.pinned} fallback={<Pin aria-hidden="true" />}>
                <PinOff aria-hidden="true" />
              </Show>
            </IconButton>
          )}
        </Show>
        <DropdownMenu.Root placement="bottom-end" gutter={4}>
          <DropdownMenu.Trigger class="agent-dock-icon" aria-label={t("agent.dock.more")}>
            <Ellipsis aria-hidden="true" />
          </DropdownMenu.Trigger>
          <DropdownMenu.Portal>
            <DropdownMenu.Content>
              <DropdownMenu.Item onSelectAfterClose={() => props.onOpenInMain()}>
                <Maximize2 aria-hidden="true" />
                {t("agent.dock.openInMain")}
              </DropdownMenu.Item>
              <Show when={props.onOpenWindow}>
                {(open) => (
                  <DropdownMenu.Item onSelectAfterClose={() => open()()}>
                    <AppWindow aria-hidden="true" />
                    {t("agent.dock.openWindow")}
                  </DropdownMenu.Item>
                )}
              </Show>
              <DropdownMenu.Separator />
              <Show
                when={props.seat.temporary}
                fallback={
                  <DropdownMenu.Item onSelectAfterClose={() => props.onRemove()}>
                    <PanelRight aria-hidden="true" />
                    {t("agent.dock.remove")}
                  </DropdownMenu.Item>
                }
              >
                <DropdownMenu.Item onSelectAfterClose={() => props.onAdd()}>
                  <Plus aria-hidden="true" />
                  {t("agent.dock.add")}
                </DropdownMenu.Item>
              </Show>
            </DropdownMenu.Content>
          </DropdownMenu.Portal>
        </DropdownMenu.Root>
        <IconButton label={t("common.close")} variant="ghost" class="agent-dock-icon" onClick={() => props.onClose()}>
          <X aria-hidden="true" />
        </IconButton>
      </header>

      <div
        class="agent-dock-log"
        onPointerEnter={() => {
          pointerIn = true;
          showThumb();
        }}
        onPointerLeave={() => {
          pointerIn = false;
          showThumb();
        }}
      >
        <div
          ref={(element) => {
            log = element;
            clearScreen.scroller(element);
            fades.bind(element);
            sizes.observe(element);
          }}
          class={["agent-dock-messages", fades.classes()]}
          role="log"
          aria-live="polite"
          onScroll={onLogScroll}
          onWheel={markInput}
          onPointerDown={markInput}
          onTouchStart={markInput}
        >
          <div
            class="agent-dock-messages-content"
            ref={(element) => {
              sizes.observe(element);
              clearScreen.content(element);
            }}
          >
            <Show
              when={messages().length > 0 || pending().length > 0}
              fallback={
                <Show when={!props.chat.notice}>
                  <p class="agent-dock-empty">
                    {props.chat.loading ? t("agent.dock.loading") : t("agent.dock.empty", { name: name() })}
                  </p>
                </Show>
              }
            >
              <For each={messages()}>
                {(message) => {
                  if (isDockDivider(message))
                    return (
                      <p class="agent-dock-divider" data-clear-row={message.id}>
                        {t("chat.marker.contextReset")}
                      </p>
                    );
                  const peer = () => peerMarker(message);
                  if (isDockPeerMessage(message))
                    return (
                      <div class="agent-dock-peer" data-clear-row={message.id}>
                        <Show when={peer()}>
                          {(marker) => (
                            <CrossServerMessage
                              marker={marker()}
                              agents={props.agents}
                              onToggle={togglePeerMessage}
                              text={(_id, frame) =>
                                frame(
                                  <>
                                    <div class="agent-dock-markdown message-markdown">
                                      <MarkdownMessageText
                                        body={dockBody(message.body, message.attachments) ?? ""}
                                        agents={props.agents}
                                        attachments={message.attachments}
                                        onSelectAgent={(agentId) => props.onSelectAgent?.(agentId)}
                                        onOpenAttachment={() => props.onOpenInMain()}
                                        onOpenLink={(url) => props.onOpenLink?.(url)}
                                      />
                                    </div>
                                    <DockImages images={message.attachments} onOpen={() => props.onOpenInMain()} />
                                  </>,
                                )
                              }
                            />
                          )}
                        </Show>
                      </div>
                    );
                  const tint = createMemo(() => agentTint(message));
                  return (
                    <Bubble
                      align={isOwnDockMessage(message) ? "end" : "start"}
                      variant={isOwnDockMessage(message) ? "secondary" : "muted"}
                      class={["agent-dock-bubble", { "message-bubble-colored": tint() !== undefined }]}
                      style={tint() === undefined ? undefined : `--message-chat-color: ${tint()}`}
                      data-clear-row={message.id}
                      data-error={message.kind === "error" ? "" : undefined}
                    >
                      <BubbleContent>
                        <Show when={author(message)}>
                          {(shown) => <span class="agent-dock-author">{shown()}</span>}
                        </Show>
                        <Show
                          when={isDockVisualReply(message)}
                          fallback={
                            <Show when={dockBody(message.body, message.attachments)}>
                              {(body) => (
                                <div class="agent-dock-markdown message-markdown">
                                  <MarkdownMessageText
                                    body={body()}
                                    agents={props.agents}
                                    attachments={message.attachments}
                                    onSelectAgent={(agentId) => props.onSelectAgent?.(agentId)}
                                    onOpenAttachment={() => props.onOpenInMain()}
                                    onOpenLink={(url) => props.onOpenLink?.(url)}
                                  />
                                </div>
                              )}
                            </Show>
                          }
                        >
                          <div class="agent-dock-visual">
                            <p class="agent-dock-text">{message.body}</p>
                            <Button
                              variant="secondary"
                              size="sm"
                              aria-label={t("agent.dock.openPage", { title: message.body })}
                              onClick={() => props.onOpenInMain()}
                            >
                              {t("common.open")}
                            </Button>
                          </div>
                        </Show>
                        <DockImages images={message.attachments} onOpen={() => props.onOpenInMain()} />
                      </BubbleContent>
                    </Bubble>
                  );
                }}
              </For>
              <For each={pending()}>
                {(message) => (
                  <Bubble align="end" variant="secondary" class="agent-dock-bubble" data-pending="">
                    <BubbleContent>
                      <Show when={message.attachments?.length} fallback={<p class="agent-dock-text">{message.text}</p>}>
                        <Show when={dockBody(message.text, message.attachments)}>
                          {(body) => (
                            <div class="agent-dock-markdown message-markdown">
                              <MarkdownMessageText
                                body={body()}
                                agents={props.agents}
                                attachments={[...(message.attachments ?? [])]}
                                onSelectAgent={(agentId) => props.onSelectAgent?.(agentId)}
                                onOpenAttachment={() => props.onOpenInMain()}
                                onOpenLink={(url) => props.onOpenLink?.(url)}
                              />
                            </div>
                          )}
                        </Show>
                        <DockImages images={message.attachments} onOpen={() => props.onOpenInMain()} />
                      </Show>
                    </BubbleContent>
                  </Bubble>
                )}
              </For>
            </Show>
            <Show when={usageLimitKey()} keyed>
              {(_key) => (
                <Show when={usageLimit()}>
                  {(current) => (
                    <div class="agent-dock-card">
                      <UsageLimitAskCard
                        provider={current().provider}
                        model={usageLimitModel(current())}
                        agentName={usageLimitAgent(current())}
                        resetsAt={current().resetsAt}
                        options={current().options}
                        rememberable={current().rememberable}
                        onSend={(option, remember) => sendOnBackup(current(), option, remember)}
                        onWait={() => props.answers?.usageLimitWait(current())}
                      />
                    </div>
                  )}
                </Show>
              )}
            </Show>
            <Show when={takeoverKey()} keyed>
              {(_key) => (
                <Show when={takeover()}>
                  {(current) => (
                    <div class="agent-dock-card">
                      <BrowserTakeoverCard
                        request={current().request}
                        agentName={current().agentName}
                        tab={takeoverTab(current())}
                        preview={null}
                        previewStatus="idle"
                        onOpen={() => props.onOpenTakeover(current())}
                        onComplete={
                          props.answers?.takeoverDone?.(current()) === false
                            ? undefined
                            : () => respondTakeover(current(), "complete")
                        }
                        onCancel={() => respondTakeover(current(), "cancel")}
                        browserSecret={takeoverSecret(current())}
                      />
                    </div>
                  )}
                </Show>
              )}
            </Show>
            <Show when={promptKey()} keyed>
              {(_key) => (
                <Show when={prompt()}>
                  {(current) => (
                    <div class="agent-dock-card">
                      <QuestionPromptBubble
                        questions={current().questions}
                        onSubmit={(answers) => answerPrompt(current(), answers)}
                        onOpenLink={(url) => props.onOpenLink?.(url)}
                      />
                    </div>
                  )}
                </Show>
              )}
            </Show>
            <Show when={approvalKey()} keyed>
              {(_key) => (
                <Show when={approval()}>
                  {(current) => (
                    <div class="agent-dock-card">
                      <ApprovalCard
                        approval={current().approval}
                        onApprove={() => respond(current().approval, "accept")}
                        onReject={() => respond(current().approval, "decline")}
                      />
                    </div>
                  )}
                </Show>
              )}
            </Show>
            <Show when={props.chat.working && !props.chat.wait}>
              <Bubble align="start" variant="muted" class="agent-dock-bubble">
                <BubbleContent>
                  <span class="agent-dock-typing" role="status">
                    <TypingDots class="agent-dock-typing-dots" />
                    <span class="agent-dock-sr">
                      {channel() ? t("agent.dock.working") : t("agent.dock.writing", { name: name() })}
                    </span>
                  </span>
                </BubbleContent>
              </Bubble>
            </Show>
          </div>
          <div aria-hidden="true" ref={clearScreen.spacer} />
        </div>
        <div class="agent-dock-scroll-thumb" aria-hidden="true" ref={(element) => (thumb = element)} />
      </div>

      <Show when={waitReason()}>
        {(reason) => (
          <div class="agent-dock-wait" role="status">
            <span class="agent-dock-wait-icon">
              <SidebarWaitIcon reason={reason()} />
            </span>
            <span class="agent-dock-wait-title">{t(SIDEBAR_WAIT_TITLE[reason()])}</span>
            <Button variant="secondary" size="sm" onClick={() => props.onOpenInMain()}>
              {t(SIDEBAR_WAIT_ACTION[reason()])}
            </Button>
          </div>
        )}
      </Show>

      <Show when={props.error ? null : (props.notice ?? props.chat.notice)}>
        {(notice) => (
          <p class="agent-dock-notice-line" role="status">
            {notice()}
          </p>
        )}
      </Show>
      <Show when={props.error}>{(error) => <p class="agent-dock-error">{error()}</p>}</Show>
      <Show when={props.voice?.kept}>
        {(kept) => (
          <div class="agent-dock-wait" role="status">
            <span class="agent-dock-wait-title">{t("composer.voice.kept")}</span>
            <Button variant="ghost" size="sm" onClick={() => kept().onDiscard()}>
              {t("composer.voice.discard")}
            </Button>
            <Button variant="secondary" size="sm" disabled={voicePhase() !== "idle"} onClick={() => kept().onRetry()}>
              {t("common.tryAgain")}
            </Button>
          </div>
        )}
      </Show>

      <div class="composer-wrap agent-dock-composer-wrap">
        <form
          ref={draftRows.form}
          class="composer agent-dock-composer"
          data-compact=""
          data-small={hasRow() ? undefined : ""}
          data-has-attachments={hasRow() ? "" : undefined}
          onSubmit={(event: SubmitEvent) => {
            event.preventDefault();
            submit();
          }}
        >
          <ComposerAttachmentRow
            attachments={props.rowFiles ?? []}
            pending={props.pendingImages}
            removeDisabled={transcribing()}
            onRemove={(file) => props.onRemoveFile?.(file)}
          />
          <div class="composer-input-label" ref={draftRows.label}>
            <ComposerEditor
              agentId={undefined}
              agents={props.agents}
              value={props.draft}
              placeholder={composerPlaceholder()}
              ariaLabel={composerPlaceholder()}
              disabled={transcribing()}
              focusRequest={props.focusRequest}
              dictation={{ text: props.voice?.liveText ?? "", final: transcribing() }}
              onValueChange={(value) => props.onDraftChange(value)}
              onSubmit={submit}
              attachments={props.files ? [...props.files] : undefined}
              onPasteFiles={props.onPasteFiles}
            />
          </div>
          <div class="composer-primary-actions">
            <Show when={props.voice} fallback={sendButton()}>
              {(voice) => (
                <ComposerVoiceControls
                  phase={voice().phase}
                  levels={voice().levels}
                  elapsedSeconds={voice().elapsedSeconds}
                  modelProgress={voice().modelProgress}
                  blocked={voice().blocked}
                  onStart={() => voice().onStart()}
                  onCancel={() => voice().onCancel()}
                  onFinish={() => voice().onFinish()}
                  onSend={submit}
                  send={sendButton()}
                />
              )}
            </Show>
          </div>
        </form>
      </div>
    </div>
  );
}

/** The pictures of a message, as small thumbnails. A click opens the chat in the main window. */
function DockImages(props: { images: readonly DraftAttachment[] | undefined; onOpen: () => void }) {
  const { t } = useText();
  const shown = () =>
    (props.images ?? []).filter((image) => image.kind === "image" && image.previewKind === "image" && image.previewUrl);
  return (
    <Show when={shown().length > 0}>
      <div class="agent-dock-images">
        <For each={shown()}>
          {(image) => (
            <Button
              variant="ghost"
              type="button"
              class="agent-dock-image"
              aria-label={t("chat.image.preview", { name: image.name })}
              onClick={() => props.onOpen()}
            >
              <img src={image.previewUrl ?? ""} alt="" loading="lazy" />
            </Button>
          )}
        </For>
      </div>
    </Show>
  );
}

import { leadingAddress } from "@codebot/contracts/chat-tag-references";
import { chatVisualItemType } from "@codebot/contracts/chat-visual";
import type {
  AgentApproval,
  AgentDockAction,
  AgentDockApproval,
  AgentDockChannel,
  AgentDockExtent,
  AgentDockMessage,
  AgentDockPresentation,
  AgentDockSeatRef as AgentDockSeatContract,
  AgentRuntimeApproval,
} from "@codebot/contracts/ipc";
import { AGENT_DOCK_LIMITS, hostChatCommand, LOCAL_SERVER_ID } from "@codebot/contracts/ipc";
import type { AgentMessage } from "@codebot/ui/data";
import {
  AgentDock,
  type AgentDockChatAnswers,
  type AgentDockChatModel,
  type AgentDockDrafts,
  type AgentDockNotice,
  type AgentDockSeat,
  type AgentDockSeatRef,
  type AgentDockShapeRect,
  type AgentDockChannel as AgentDockUiChannel,
  agentDockBody,
  agentDockSeatKey,
} from "@codebot/ui/features/agent-dock/AgentDock";
import { CrossServerProvider, crossServerDirectory } from "@codebot/ui/features/conversation/cross-server";
import { DRAFT_THREAD_ID } from "@codebot/ui/features/conversation/threads/thread-types";
import { useText } from "@codebot/ui/text";
import { createEffect, createMemo, createSignal, onSettled, Show } from "solid-js";
import { currentDevicePlatform } from "../../send-shortcut-preference";
import { windowExtent, windowShape } from "../../window-shape";
import {
  AGENT_DOCK_STRIP_FEEL,
  AGENT_DOCK_STRIP_REST,
  AGENT_DOCK_STRIP_WIDTH,
  AgentDockEdgeStrip,
} from "./AgentDockEdgeStrip";
import { keptDockDrafts } from "./agent-dock-drafts";
import { createAgentDockFiles } from "./agent-dock-files";
import { createAgentDockOpenChat, dockMessages } from "./agent-dock-open-chat";
import { agentDockPort } from "./agent-dock-port";
import { createAgentDockVoice } from "./agent-dock-voice";

const TUCK_DELAY_MS = 900;
const EDGE_STRIP = 4;
const SHAPED_WINDOW = currentDevicePlatform() === "linux" || currentDevicePlatform() === "win32";
const FITTED_WINDOW = currentDevicePlatform() === "darwin";
const POINTER_ZONE_WHILE_MOVING = currentDevicePlatform() === "win32";
const WIDEN_WAIT_MS = 250;
const EXTENT_SETTLE_MS = 700;
const EXTENT_SLACK = 4;
const EXTENT_SIDES = ["inward", "above", "below"] as const;

function extentChange(
  current: AgentDockExtent | null | undefined,
  next: AgentDockExtent | null,
): "keep" | "grow" | "shrink" {
  if (current === undefined) return "grow";
  if (current === null) return next === null ? "keep" : "shrink";
  if (next === null || EXTENT_SIDES.some((side) => next[side] > current[side])) return "grow";
  return EXTENT_SIDES.every((side) => current[side] - next[side] <= EXTENT_SLACK) ? "keep" : "shrink";
}

function grownExtent(current: AgentDockExtent | null | undefined, next: AgentDockExtent | null) {
  if (!current || !next) return next;
  return {
    inward: Math.max(current.inward, next.inward),
    above: Math.max(current.above, next.above),
    below: Math.max(current.below, next.below),
  };
}

function nextGrowth(): Promise<void> {
  return new Promise((resolve) => {
    let width = window.innerWidth;
    let height = window.innerHeight;
    const done = () => {
      window.removeEventListener("resize", resized);
      clearTimeout(timer);
      resolve();
    };
    const resized = () => {
      const grew = window.innerWidth > width || window.innerHeight > height;
      width = window.innerWidth;
      height = window.innerHeight;
      if (grew) done();
    };
    const timer = setTimeout(done, WIDEN_WAIT_MS);
    window.addEventListener("resize", resized);
  });
}

export function AgentDockSurface() {
  const { t, errorMessage } = useText();
  const [presentation, setPresentation] = createSignal<AgentDockPresentation | null>(null);
  const [closeRequest, setCloseRequest] = createSignal(0);
  const [blurRequest, setBlurRequest] = createSignal(0);
  const [tucked, setTuckedSignal] = createSignal(false);
  let isTucked = false;
  const setTucked = (value: boolean) => {
    if (isTucked === value) return;
    isTucked = value;
    setTuckedSignal(value);
    syncShape();
  };
  let received = false;
  let chatOpen = false;
  let pointerIn = false;
  let menuWanted = false;
  let widening: Promise<void> | null = null;
  let dragging = false;
  let shelfShown = false;
  let autoHide = false;
  let edgeStrip = false;
  let near = false;
  let tuckTimer: ReturnType<typeof setTimeout> | undefined;
  let sent: { interactive: boolean; keyboard: boolean } | null = null;
  let dockShape: readonly AgentDockShapeRect[] | null = null;
  let sentShape = "";
  let sentExtent: AgentDockExtent | null | undefined;
  let shrinkTimer: ReturnType<typeof setTimeout> | undefined;
  let failed: { seatKey: string; taskId: string | undefined; text: string; clientMessageId: string } | null = null;

  const apply = (next: AgentDockPresentation | null) => {
    received = true;
    setPresentation(next);
  };

  const perform = (action: AgentDockAction) => agentDockPort().agentDock.performAction(action);
  const openChat = createAgentDockOpenChat(presentation);
  const [notice, setNotice] = createSignal<AgentDockNotice | null>(null);
  const act = (action: AgentDockAction) =>
    void perform(action).catch((error: unknown) =>
      setNotice((shown) => ({
        id: (shown?.id ?? 0) + 1,
        text: errorMessage(error, t("agent.dock.actionFailed")),
      })),
    );

  const menuOpen = () => document.querySelector(".ui-action-menu") !== null;
  const inUse = () => pointerIn || near || chatOpen || dragging || shelfShown || menuOpen();
  const stopTuckTimer = () => {
    clearTimeout(tuckTimer);
    tuckTimer = undefined;
  };

  const updateTuck = () => {
    if (!autoHide || inUse()) {
      stopTuckTimer();
      setTucked(false);
      return;
    }
    if (isTucked || tuckTimer !== undefined) return;
    tuckTimer = setTimeout(() => {
      tuckTimer = undefined;
      if (autoHide && !inUse()) setTucked(true);
    }, TUCK_DELAY_MS);
  };
  createEffect(
    () => presentation()?.autoHide ?? false,
    (value) => {
      autoHide = value;
      updateTuck();
    },
  );
  createEffect(
    () => presentation()?.edgeStrip ?? false,
    (value) => {
      edgeStrip = value;
      syncShape();
    },
  );
  const stripOn = () => (presentation()?.autoHide ?? false) && (presentation()?.edgeStrip ?? false);
  const asks = createMemo(() => (presentation()?.seats ?? []).some((seat) => seat.state?.kind === "waiting"));

  function tuckedStrip(body: DOMRect | undefined, reach: number): AgentDockShapeRect {
    const width = body ? AGENT_DOCK_STRIP_WIDTH + reach : EDGE_STRIP;
    const x = presentation()?.edge === "left" ? 0 : window.innerWidth - width;
    if (!body) {
      return {
        x,
        y: window.innerHeight / 2 - AGENT_DOCK_LIMITS.inputExtent,
        width,
        height: AGENT_DOCK_LIMITS.inputExtent * 2,
      };
    }
    return {
      x,
      y: Math.round(body.top + (body.height * (1 - AGENT_DOCK_STRIP_REST)) / 2) - reach,
      width,
      height: Math.round(body.height * AGENT_DOCK_STRIP_REST) + reach * 2,
    };
  }

  const fitted = () => sentExtent !== undefined && sentExtent !== null;
  const stopShrink = () => {
    clearTimeout(shrinkTimer);
    shrinkTimer = undefined;
  };

  function syncExtent(settled = false) {
    const body = isTucked && edgeStrip ? agentDockBody()?.getBoundingClientRect() : undefined;
    if (menuOpen()) menuWanted = false;
    const extent =
      dockShape === null || chatOpen || menuWanted || menuOpen() || (pointerIn && !fitted())
        ? null
        : windowExtent(
            isTucked ? [...dockShape, tuckedStrip(body, AGENT_DOCK_STRIP_FEEL)] : dockShape,
            presentation()?.edge ?? "right",
          );
    const change = extentChange(sentExtent, extent);
    if (change === "keep") return stopShrink();
    if (change === "shrink" && !settled) {
      shrinkTimer ??= setTimeout(() => {
        shrinkTimer = undefined;
        syncExtent(true);
      }, EXTENT_SETTLE_MS);
      return;
    }
    stopShrink();
    const next = change === "grow" ? grownExtent(sentExtent, extent) : extent;
    if (next === null && fitted()) {
      const resized = nextGrowth();
      widening = resized;
      void resized.then(() => {
        if (widening === resized) widening = null;
      });
    }
    sentExtent = next;
    void agentDockPort()
      .agentDock.setExtent(next)
      .catch(() => undefined);
  }

  function syncShape() {
    if (FITTED_WINDOW) syncExtent();
    if (!SHAPED_WINDOW) return;
    const whole = { x: 0, y: 0, width: window.innerWidth, height: window.innerHeight };
    const parts = dockShape === null || menuOpen() ? [whole] : [...dockShape];
    if (isTucked) {
      const body = edgeStrip ? agentDockBody()?.getBoundingClientRect() : undefined;
      parts.push(tuckedStrip(body, 0));
    }
    const shape = POINTER_ZONE_WHILE_MOVING && dockShape === null && !menuOpen() ? [] : windowShape(parts);
    const key = JSON.stringify(shape);
    if (key === sentShape) return;
    sentShape = key;
    void agentDockPort()
      .agentDock.setInputRegion(shape)
      .catch(() => undefined);
  }

  const sync = () => {
    updateTuck();
    if (FITTED_WINDOW) syncExtent();
    const next = { interactive: pointerIn, keyboard: chatOpen || menuOpen() };
    if (next.interactive === sent?.interactive && next.keyboard === sent.keyboard) return;
    sent = next;
    void agentDockPort()
      .agentDock.setInteractive(next)
      .catch(() => undefined);
  };

  onSettled(() => {
    const unsubscribe = agentDockPort().agentDock.onPresentation(apply);
    const stopCloseChat = agentDockPort().agentDock.onCloseChat(() => setCloseRequest((value) => value + 1));
    const stopChatChanged = agentDockPort().agentDock.onChatChanged(openChat.refresh);
    void agentDockPort()
      .agentDock.getPresentation()
      .then((value) => {
        if (!received) apply(value);
      })
      .catch(() => undefined);

    const onPointer = (event: MouseEvent) => {
      if (isTucked && !edgeStrip && atEdge(event)) {
        stopTuckTimer();
        setTucked(false);
      }
      const target = event.target;
      pointerIn =
        target instanceof Element &&
        target !== document.documentElement &&
        target !== document.body &&
        target.id !== "root";
      if (event.type === "mousemove" && !pointerIn) menuWanted = false;
      sync();
    };
    const onLeave = () => {
      pointerIn = false;
      menuWanted = false;
      sync();
    };
    const onContextMenu = (event: MouseEvent) => {
      const target = event.target;
      if (!FITTED_WINDOW || !event.isTrusted || !(target instanceof Element)) return;
      if (fitted()) {
        menuWanted = true;
        syncExtent();
      }
      const resized = widening;
      if (!resized) return;
      event.preventDefault();
      event.stopImmediatePropagation();
      const before = agentDockBody()?.getBoundingClientRect();
      void resized.then(() => {
        if (!target.isConnected) return;
        const after = agentDockBody()?.getBoundingClientRect();
        target.dispatchEvent(
          new MouseEvent("contextmenu", {
            bubbles: true,
            cancelable: true,
            composed: true,
            view: window,
            button: event.button,
            buttons: event.buttons,
            screenX: event.screenX,
            screenY: event.screenY,
            clientX: event.clientX + (before && after ? after.left - before.left : 0),
            clientY: event.clientY + (before && after ? after.top - before.top : 0),
            ctrlKey: event.ctrlKey,
            shiftKey: event.shiftKey,
            altKey: event.altKey,
            metaKey: event.metaKey,
          }),
        );
      });
    };
    const onBlur = () => setBlurRequest((value) => value + 1);
    const menus = new MutationObserver(() => {
      sync();
      syncShape();
    });
    menus.observe(document.body, { childList: true, subtree: true, attributes: true, attributeFilter: ["role"] });
    document.addEventListener("mouseover", onPointer);
    document.addEventListener("mousemove", onPointer);
    document.documentElement.addEventListener("mouseleave", onLeave);
    window.addEventListener("contextmenu", onContextMenu, true);
    window.addEventListener("blur", onBlur);
    return () => {
      unsubscribe();
      stopCloseChat();
      stopChatChanged();
      menus.disconnect();
      document.removeEventListener("mouseover", onPointer);
      document.removeEventListener("mousemove", onPointer);
      document.documentElement.removeEventListener("mouseleave", onLeave);
      window.removeEventListener("contextmenu", onContextMenu, true);
      window.removeEventListener("blur", onBlur);
      stopTuckTimer();
      stopShrink();
    };
  });

  const atEdge = (event: MouseEvent) =>
    presentation()?.edge === "left" ? event.clientX < EDGE_STRIP : event.clientX >= window.innerWidth - EDGE_STRIP;

  const seats = createMemo((): AgentDockSeat[] =>
    (presentation()?.seats ?? []).map(
      (seat): AgentDockSeat =>
        seat.kind === "agent"
          ? {
              kind: "agent",
              agent: seat.agent,
              mood: seat.mood,
              state: seat.state ?? undefined,
              temporary: seat.temporary,
            }
          : {
              kind: "channel",
              channel: uiChannel(seat.channel),
              state: seat.state ?? undefined,
              temporary: seat.temporary,
            },
    ),
  );
  const availableChannels = createMemo(() => (presentation()?.availableChannels ?? []).map(uiChannel));
  const chats = createMemo(() => {
    const bySeat = new Map<string, AgentDockChatModel>();
    for (const chat of presentation()?.chats ?? []) {
      bySeat.set(agentDockSeatKey(chat.seat), {
        thread: chat.thread ?? null,
        threads: chat.threads
          ? {
              activeId: chat.threads.activeId,
              threads: chat.threads.threads.map((thread) => ({ ...thread, kind: "side" as const })),
            }
          : null,
        messages: chat.messages.map(shownMessage),
        working: chat.working,
        wait: chat.wait,
        approval: chat.approval ? { approval: shownApproval(chat.approval), attempt: chat.approval.attempt } : null,
        prompt: chat.prompt,
        takeover: chat.takeover,
        usageLimit: chat.usageLimit,
      });
    }
    return bySeat;
  });
  const agents = createMemo(() => [...(presentation()?.agents ?? [])]);
  const results = createMemo(() => [...(presentation()?.results ?? [])]);
  const publishedMessages = (seat: AgentDockSeatRef) =>
    presentation()?.chats.find((chat) => agentDockSeatKey(chat.seat) === agentDockSeatKey(seat))?.messages ?? [];
  const openMessages = createMemo(() => {
    const read = openChat.history();
    const seat = openChat.seat();
    if (!read || !seat) return null;
    const { messages, behind } = dockMessages(publishedMessages(seat), read.messages);
    return { messages: messages.map(shownMessage), working: behind ? read.working : null };
  });
  const chat = (seat: AgentDockSeatRef): AgentDockChatModel => {
    const published = chats().get(agentDockSeatKey(seat));
    const model = published ?? NO_CHAT;
    if (!openChat.covers(seat)) return model;
    const merged = openMessages();
    return {
      ...model,
      ...(merged ? { messages: merged.messages, working: merged.working ?? model.working } : {}),
      loading: merged === null && model.messages.length === 0 && openChat.problem() === null,
      notice: openChat.problem(),
    };
  };
  function agentsToConfirm(seat: AgentDockSeatRef, text: string): string[] {
    const value = presentation();
    if (!value) return [];
    const channel = [
      ...value.availableChannels,
      ...value.seats.flatMap((entry) => (entry.kind === "channel" ? [entry.channel] : [])),
    ].find((entry) => seat.kind === "channel" && entry.id === seat.id);
    const mention = leadingAddress(text).mentions[0]?.id;
    const receives = (id: string) =>
      seat.kind === "agent" ? id === seat.id : mention ? id === mention : channel?.members.includes(id) === true;
    return value.agents
      .filter((agent) => agent.confirmModel !== undefined && receives(agent.id))
      .map((agent) => agent.id);
  }
  const answersFor = (server: string): AgentDockChatAnswers => ({
    approval: async (approval, decision) => {
      await perform({
        type: "respond-approval",
        serverId: server,
        agentId: approval.agentId,
        requestId: approval.requestId,
        decision,
      });
      return true;
    },
    prompt: async (prompt, answers) => {
      await perform({
        type: "answer-prompt",
        serverId: server,
        agentId: prompt.agentId,
        threadId: prompt.threadId,
        requestId: prompt.requestId,
        answers,
      });
      return true;
    },
    takeover: async ({ request }, decision) => {
      await perform({
        type: "respond-takeover",
        serverId: server,
        agentId: request.agentId,
        threadId: request.threadId,
        requestId: request.requestId,
        decision,
      });
      return true;
    },
    takeoverDone: ({ request }) => server === LOCAL_SERVER_ID || request.reason !== "sign-in-blocked",
    openTakeover: ({ request }) =>
      void perform({
        type: "open-browser-takeover",
        serverId: server,
        agentId: request.agentId,
        tabId: request.tabId,
      }).catch(() => undefined),
    secret: (_takeover, input) => agentDockPort().agent.respondToBrowserSecret(input, server),
    usageLimitSend: async (limit, option, remember) => {
      await perform({
        type: "usage-limit-send",
        serverId: server,
        agentId: limit.agentId,
        optionKey: option.key,
        remember,
      });
      await new Promise<never>(() => undefined);
    },
    usageLimitWait: (limit) =>
      void perform({ type: "usage-limit-wait", serverId: server, agentId: limit.agentId }).catch(() => undefined),
  });

  const serverId = createMemo(() => presentation()?.serverId ?? null);
  const voice = createAgentDockVoice(() => serverId() ?? "local");
  const keptDrafts = new Map<string, AgentDockDrafts>();
  const files = createAgentDockFiles(() => serverId() ?? LOCAL_SERVER_ID, agentDockPort().agent);
  createEffect(serverId, () => {
    chatOpen = false;
    shelfShown = false;
    dragging = false;
    sync();
  });

  const directory = createMemo(() =>
    crossServerDirectory(presentation()?.peerServers ?? [], serverId() === LOCAL_SERVER_ID),
  );

  return (
    <Show when={serverId()} keyed>
      {(server) => (
        <CrossServerProvider directory={(id) => directory()(id)}>
          <AgentDock
            seats={seats()}
            available={presentation()?.available ?? []}
            availableChannels={availableChannels()}
            chat={chat}
            closeRequest={closeRequest()}
            blurRequest={blurRequest()}
            voice={voice}
            drafts={keptDockDrafts(keptDrafts, server)}
            side={presentation()?.edge ?? "right"}
            tucked={tucked()}
            onShapeChange={
              SHAPED_WINDOW || FITTED_WINDOW
                ? (parts) => {
                    dockShape = parts;
                    syncShape();
                  }
                : undefined
            }
            onDrag={(phase) => {
              dragging = phase !== "end";
              updateTuck();
              void agentDockPort()
                .agentDock.drag(phase)
                .catch(() => undefined);
            }}
            onOpenChange={(seat) => {
              chatOpen = seat !== null;
              openChat.setSeat(seat);
              sync();
              void perform({ type: "open-chat", serverId: server, seat: seat && contractSeat(seat) }).catch(
                () => undefined,
              );
            }}
            onAdd={(seat) => act({ type: "add", serverId: server, seat: contractSeat(seat) })}
            onRemove={(seat) => act({ type: "remove", serverId: server, seat: contractSeat(seat) })}
            notice={notice()}
            onNoticeClose={() => setNotice(null)}
            onMove={async (seat, before) => {
              const move = perform({
                type: "move",
                serverId: server,
                seat: contractSeat(seat),
                before: before ? contractSeat(before) : null,
              });
              await move.catch((error: unknown) => {
                setNotice({ id: (notice()?.id ?? 0) + 1, text: errorMessage(error, t("agent.dock.actionFailed")) });
                throw error;
              });
            }}
            onSend={async (seat, text, attachmentDraftIds) => {
              const seatKey = agentDockSeatKey(seat);
              const asked = agentsToConfirm(seat, text);
              if (asked.length > 0) {
                void perform(
                  seat.kind === "channel"
                    ? { type: "open-channel", serverId: server, channelId: seat.id, confirmAgentIds: asked }
                    : { type: "open-agent", serverId: server, agentId: seat.id, confirmModel: true },
                ).catch(() => undefined);
                return { error: t("agent.modelConfirm.inMainWindow") };
              }
              const shown = presentation()?.chats.find((chat) => agentDockSeatKey(chat.seat) === seatKey);
              const draft = seat.kind === "agent" && shown?.threads?.activeId === DRAFT_THREAD_ID;
              const taskId = draft ? DRAFT_THREAD_ID : shown?.thread?.taskId;
              const command = seat.kind === "agent" && attachmentDraftIds.length === 0 ? hostChatCommand(text) : null;
              // A thread that does not exist yet has nothing to compact.
              if (draft && command === "compact") return { error: t("slash.compact.noChat") };
              const clientMessageId =
                failed && failed.seatKey === seatKey && failed.taskId === taskId && failed.text === text
                  ? failed.clientMessageId
                  : crypto.randomUUID();
              try {
                await perform(
                  draft
                    ? {
                        type: "start-thread",
                        serverId: server,
                        agentId: seat.id,
                        text,
                        ...(attachmentDraftIds.length ? { attachmentDraftIds } : {}),
                        clientMessageId,
                      }
                    : {
                        type: "send",
                        serverId: server,
                        seat: contractSeat(seat),
                        ...(taskId ? { taskId } : {}),
                        text,
                        ...(attachmentDraftIds.length ? { attachmentDraftIds } : {}),
                        clientMessageId,
                      },
                );
                failed = null;
                openChat.refresh();
                return !draft && command !== null ? { done: true } : { messageId: clientMessageId };
              } catch (error) {
                failed = { seatKey, taskId, text, clientMessageId };
                return {
                  error: errorMessage(error, t(draft ? "conversation.threads.error.start" : "chat.errorStatus.send")),
                };
              }
            }}
            onOpenInMain={(seat) =>
              act(
                seat.kind === "channel"
                  ? { type: "open-channel", serverId: server, channelId: seat.id }
                  : { type: "open-agent", serverId: server, agentId: seat.id },
              )
            }
            onOpenWindow={(agentId) => act({ type: "open-window", serverId: server, agentId })}
            onOpenThread={(seat, threadId) =>
              act({ type: "open-thread", serverId: server, agentId: seat.id, threadId })
            }
            onNewThread={(seat) => act({ type: "new-thread", serverId: server, agentId: seat.id })}
            answers={answersFor(server)}
            files={files}
            agents={agents()}
            onSelectAgent={(agentId) => act({ type: "open-agent", serverId: server, agentId })}
            onOpenLink={(url) => act({ type: "open-link", url })}
            onOpenSettings={() => act({ type: "open-settings" })}
            onHide={() => act({ type: "hide" })}
            results={results()}
            loadChatExtras={loadChatStyles}
            onShelfChange={(shown) => {
              shelfShown = shown;
              sync();
            }}
          />
          <Show when={stripOn()}>
            <AgentDockEdgeStrip
              side={presentation()?.edge ?? "right"}
              shown={tucked()}
              asks={asks()}
              onNearChange={(value) => {
                near = value;
                sync();
              }}
              onShow={() => {
                stopTuckTimer();
                setTucked(false);
              }}
            />
          </Show>
        </CrossServerProvider>
      )}
    </Show>
  );
}

async function loadChatStyles(): Promise<void> {
  await import("./agent-dock-chat.css");
}

const NO_CHAT: AgentDockChatModel = {
  messages: [],
  working: false,
  wait: null,
  approval: null,
  prompt: null,
  takeover: null,
  usageLimit: null,
};

function shownMessage(message: AgentDockMessage): AgentMessage {
  if (message.kind === "context-reset")
    return {
      id: message.id,
      author: "agent",
      kind: "action-marker",
      actionMarker: { kind: "context-reset", timestamp: "" },
      body: "",
      time: "",
    };
  const { exchange } = message;
  return {
    id: message.id,
    author: message.author,
    ...(exchange
      ? {
          actionMarker: {
            ...exchange,
            kind: "agent-message" as const,
            messageId: message.id,
            status: "completed" as const,
            replyToMessageId: null,
            expectsReply: true,
          },
        }
      : {}),
    ...(message.senderAgentId ? { senderAgentId: message.senderAgentId } : {}),
    ...(message.senderMember ? { senderMember: message.senderMember } : {}),
    kind: exchange ? "action-marker" : message.kind,
    body: message.body,
    time: "",
    attachments: message.attachments,
    ...(message.visual ? { itemType: chatVisualItemType() } : {}),
  };
}

function uiChannel(channel: AgentDockChannel): AgentDockUiChannel {
  return { ...channel, members: channel.members.map((agentId) => ({ agentId })) };
}

function contractSeat(seat: AgentDockSeatRef): AgentDockSeatContract {
  return seat.kind === "channel" ? { kind: "channel", id: seat.id } : { kind: "agent", id: seat.id };
}

function shownApproval(current: AgentDockApproval): AgentApproval {
  if (!current.cut) return current.approval;
  const cut: AgentRuntimeApproval = { ...current.approval, truncated: true };
  return cut;
}

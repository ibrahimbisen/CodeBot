import {
  CHANNEL_CHATS_CAPABILITY,
  type ChannelSummary,
  type GuestAgentLook,
  type ServerSummary,
  type TeamPerson,
  type TeamPresenceSnapshot,
} from "@codebot/contracts/ipc";
import { GROUP_CHAT_CAPABILITY } from "@codebot/contracts/team-protocol/group-chat-v1";
import { MESSAGE_DELETE_CAPABILITY } from "@codebot/contracts/team-protocol/message-delete-v1";
import { VISITING_AGENTS_CAPABILITY } from "@codebot/contracts/team-protocol/visiting-agents-v1";
import { isVisitingAgentId } from "@codebot/contracts/visiting-agents";
import type { SidebarGuestChat } from "@codebot/ui/features/sidebar/SidebarGuestChat";
import { createEffect, createMemo, createSignal, flush, mapArray, onSettled, untrack } from "solid-js";
import { EMPTY_TEAM_PRESENCE } from "../../app-defaults";
import { usePlatform } from "../../platform";
import { createSimpleContext } from "../../simple-context";
import { useAuth } from "../account/account-context";
import { useAgents } from "../agents/agents-context";
import { useDirectMessages } from "../conversation/direct-messages-context";
import {
  guestChatName,
  isGuestChatServer,
  serverLacksCapability,
  serverSupportsCapability,
} from "../servers/server-capabilities";
import { useServers } from "../servers/servers-context";
import { useWindowPage } from "../window/window-page-context";
import { lookProfile } from "./agent-look-profile";
import { createChannelsController } from "./channels-controller";
import { type GuestChatCalls, guestChatCalls } from "./guest-chat-calls";
import { createGuestChatLoad, GUEST_STALL_MS } from "./guest-chat-load";
import {
  forgetGuestHostName,
  type GuestChatPhase,
  guestChatId,
  guestChatPhase,
  rememberedGuestHostName,
  rememberedOpenGuestChat,
  rememberGuestHostName,
  rememberOpenGuestChat,
  unknownGuestHostId,
} from "./guest-chat-state";

const GUEST_LOGO_FACES = 2;
export const GUEST_RECONNECT_MS = 30_000;

export interface GuestChatScopeEnvironment {
  server: () => ServerSummary;
  calls: GuestChatCalls;
  account: () => string;
  isOpen: () => boolean;
  readable: () => boolean;
  reconnect: () => Promise<void>;
  onChannelsChanged: (
    listener: (channelId: string, change: "channels-changed" | "channel-people-changed") => void,
  ) => () => void;
  presence: {
    read: () => Promise<TeamPresenceSnapshot>;
    subscribe: (listener: (snapshot: TeamPresenceSnapshot) => void) => () => void;
  };
}

export function createGuestChatScope(env: GuestChatScopeEnvironment) {
  const serverId = untrack(() => env.server().id);
  const online = () => env.server().state === "online";
  const connection = () => (online() ? `${serverId}:${env.server().connectionSequence ?? 0}` : null);
  const [looks, setLooks] = createSignal<ReadonlyMap<string, GuestAgentLook>>(new Map());
  const load = createGuestChatLoad({
    read: env.calls.readView,
    key: connection,
    focused: env.isOpen,
    onView: (view, late) => {
      rememberGuestHostName(serverId, view.hostName);
      if (view.looks?.length)
        setLooks((known) => new Map([...known, ...(view.looks ?? []).map((look) => [look.id, look] as const)]));
      if (late) void controller.resync();
    },
  });
  const controller = createChannelsController({
    port: () => env.calls.port,
    agents: () => [],
    scopeKey: env.account,
    readSelection: () => null,
    writeSelection: () => undefined,
    supported: () => serverSupportsCapability(env.server(), CHANNEL_CHATS_CAPABILITY),
    deletionSupported: () => false,
    messageDeletionSupported: () => serverSupportsCapability(env.server(), MESSAGE_DELETE_CAPABILITY),
    deletesAnyMessage: () => false,
    taskCancelSupported: () => false,
    isolationSupported: () => false,
    browserSupported: () => false,
    pictureSupported: () => false,
    contextActionsSupported: () => false,
    foldersMode: () => null,
    groupChatSupported: () => serverSupportsCapability(env.server(), GROUP_CHAT_CAPABILITY),
    guestsReady: () => false,
    visitingReady: () => serverSupportsCapability(env.server(), VISITING_AGENTS_CAPABILITY),
    visitingTooOld: () => serverLacksCapability(env.server(), VISITING_AGENTS_CAPABILITY),
    hostName: () => hostName() ?? "",
    selfMemberId: () => load.state.view?.memberId ?? null,
    canManagePeople: () => false,
    beforeOpen: () => undefined,
    canMarkRead: () => env.isOpen() && env.readable(),
    refreshOnFocus: env.isOpen,
  });
  const hostName = (): string | null => load.state.view?.hostName.trim() || rememberedGuestHostName(serverId);
  const channel = createMemo((): ChannelSummary | undefined => {
    const id = load.state.view?.channelId;
    return id === undefined ? controller.state.channels[0] : controller.state.channels.find((entry) => entry.id === id);
  });
  const deleted = () =>
    controller.state.removed !== null ||
    (load.state.view !== null && controller.state.listed && controller.state.channels.length === 0);
  const [unreachable, setUnreachable] = createSignal(false);
  createEffect(
    () => env.server().state,
    (state) => {
      if (state === "online") {
        setUnreachable(false);
        return;
      }
      if (state !== "connecting") {
        setUnreachable(true);
        return;
      }
      const timer = setTimeout(() => setUnreachable(true), GUEST_STALL_MS);
      return () => clearTimeout(timer);
    },
  );
  const phase = createMemo(
    (): GuestChatPhase =>
      guestChatPhase({
        state: env.server().state,
        issue: env.server().issue?.code ?? null,
        view: load.state.view,
        viewFailure: load.state.failure,
        removedFromList: deleted(),
        unreachable: unreachable(),
        stalled: load.state.stalled,
      }),
  );
  const host = createMemo((): TeamPerson => {
    const name = hostName();
    const listed = name ? controller.people().find((person) => person.name === name) : undefined;
    return listed ?? { memberId: unknownGuestHostId(serverId), name: name ?? "" };
  });
  const sidebarChannel = createMemo((): ChannelSummary => {
    const listed = channel();
    const id = guestChatId(serverId);
    if (listed) return { ...listed, id, title: "", members: [], archived: false };
    return {
      id,
      name: load.state.view?.chatName ?? guestChatName(env.server().name),
      title: "",
      instructions: "",
      members: [],
      leadAgentId: null,
      archived: false,
      revision: 0,
      createdAt: "",
      unreadCount: 0,
      activeTasks: 0,
      lastMessage: null,
    };
  });
  const otherPeople = createMemo(() => {
    const self = load.state.view?.memberId;
    return (channel()?.people ?? [])
      .filter((person) => person.memberId !== self && person.memberId !== host().memberId)
      .slice(0, GUEST_LOGO_FACES);
  });
  const faceAgents = createMemo(() =>
    (channel()?.members ?? []).map((member) => lookProfile(member.agentId, "", looks().get(member.agentId))),
  );
  const sidebarChat = createMemo(
    (): SidebarGuestChat => ({
      members: channel()?.members ?? [],
      agents: faceAgents(),
      server: env.server(),
      host: host(),
      logoId: channel()?.id ?? load.state.view?.channelId ?? serverId,
      people: otherPeople(),
      profiles: controller.people(),
      listed: channel() !== undefined,
      offline: phase() === "offline" || phase() === "silent",
    }),
  );
  const [presence, setPresence] = createSignal<TeamPresenceSnapshot>(EMPTY_TEAM_PRESENCE);

  let connected: string | null = null;
  createEffect(connection, (key) => {
    if (key === null) return;
    if (connected !== key) {
      const again = connected !== null;
      untrack(() => {
        if (again) void controller.resync();
        if (again || controller.state.peopleState !== "ready") void controller.loadPeople();
      });
    }
    connected = key;
  });
  let peopleRetried: string | null = null;
  createEffect(
    () =>
      controller.state.peopleState === "failed" && load.state.view !== null && channel() !== undefined
        ? `${connection()}:${channel()?.revision ?? 0}`
        : null,
    (key) => {
      if (key === null || key === peopleRetried) return;
      peopleRetried = key;
      untrack(() => void controller.loadPeople());
    },
  );
  createEffect(
    () => (env.isOpen() ? (load.state.view?.channelId ?? null) : null),
    (channelId) => {
      untrack(() => {
        if (channelId === null) {
          if (controller.state.selectedId !== null) controller.close();
        } else if (controller.state.selectedId !== channelId) void controller.open(channelId);
      });
    },
  );
  createEffect(
    () => env.isOpen() && env.readable(),
    (readable) => {
      if (readable && untrack(() => controller.state.selectedId) !== null) void controller.refresh();
    },
  );
  createEffect(
    () => env.isOpen() && connection() !== null,
    (shown) => {
      if (!shown) return;
      let current = true;
      void env.presence
        .read()
        .then((snapshot) => {
          if (current) setPresence(snapshot);
        })
        .catch(() => undefined);
      const stop = env.presence.subscribe((snapshot) => flush(() => setPresence(snapshot)));
      return () => {
        current = false;
        stop();
      };
    },
  );
  // The host shows its agents only when its owner allows it. When the agents of the chat change, the view (the
  // names for the @ list) is old: read it again.
  createEffect(
    () =>
      channel()
        ?.members.map((member) => member.agentId)
        .join(" "),
    (agents, before) => {
      if (before !== undefined && agents !== undefined && load.state.view !== null && online()) void load.reload();
    },
  );
  let askedLooks = "";
  createEffect(
    () => {
      if (!load.state.view?.looks || !online()) return "";
      const page = controller.state.page;
      const agents = [
        ...(page?.messages ?? []).flatMap((entry) => (entry.author.kind === "agent" ? [entry.author.id] : [])),
        ...(page?.agentStates ?? []).map((state) => state.agentId),
      ];
      return [...new Set(agents)]
        .filter((id) => !isVisitingAgentId(id) && !looks().has(id))
        .sort()
        .join(" ");
    },
    (unknown) => {
      if (unknown === "" || unknown === askedLooks) return;
      askedLooks = unknown;
      untrack(() => void load.reload());
    },
  );
  onSettled(() =>
    env.onChannelsChanged((channelId, change) => {
      if (online() && (load.state.view === null || change === "channel-people-changed")) void load.reload();
      void controller.changed(channelId);
    }),
  );

  async function retry(): Promise<void> {
    if (online()) await load.reload();
    else await env.reconnect();
  }

  createEffect(
    () => env.isOpen() && phase() === "offline",
    (waiting) => {
      if (!waiting) return;
      let asking = false;
      const timer = setInterval(() => {
        if (asking || untrack(() => env.server().state) === "connecting") return;
        asking = true;
        void env
          .reconnect()
          .catch(() => undefined)
          .finally(() => {
            asking = false;
          });
      }, GUEST_RECONNECT_MS);
      return () => clearInterval(timer);
    },
  );

  return {
    serverId,
    chatId: guestChatId(serverId),
    server: env.server,
    calls: env.calls,
    controller,
    view: () => load.state.view,
    looks,
    retry,
    channel,
    phase,
    hostName,
    host,
    presence,
    otherPeople,
    sidebarChannel,
    sidebarChat,
    name: () => channel()?.name ?? load.state.view?.chatName ?? guestChatName(env.server().name),
    ready: () => online() && load.state.view !== null && load.state.failure === "none",
    hostOffline: () => phase() === "offline",
  };
}

export type GuestChatScope = ReturnType<typeof createGuestChatScope>;

const GuestChats = createSimpleContext({
  name: "Guest chats",
  init: () => {
    const platform = usePlatform();
    const { servers, activeServerId } = useServers();
    const { setAgentSetupOpen } = useAgents();
    const { clearDirectSelection, setDirectTyping } = useDirectMessages();
    const windowPage = useWindowPage();
    const { centralAuth } = useAuth();
    const account = () => {
      const auth = centralAuth();
      return auth.status === "signed_in" ? auth.user.id : auth.status;
    };
    const ownServerId = untrack(activeServerId);
    const guestServers = createMemo(() =>
      platform.chatWindow ? [] : servers().filter((server) => isGuestChatServer(server)),
    );
    const [wantedServerId, setWantedServerId] = createSignal<string | null>(
      platform.chatWindow ? null : rememberedOpenGuestChat(ownServerId),
    );
    const scopes = createMemo(
      mapArray(
        guestServers,
        (server) => {
          const serverId = untrack(() => server().id);
          const api = window.codebot;
          return createGuestChatScope({
            server,
            calls: guestChatCalls(api, serverId),
            account,
            isOpen: () => wantedServerId() === serverId,
            readable: () => document.hasFocus() && !windowPage.conversationCovered(),
            reconnect: async () => {
              await api.servers.retryConnection(serverId);
            },
            onChannelsChanged: (listener) =>
              api.agent.onScopedEvent(({ serverId: source, event }) => {
                if (source !== serverId) return;
                if (event.type === "channels-changed" || event.type === "channel-people-changed")
                  listener(event.channelId, event.type);
              }),
            presence: {
              read: () => api.servers.getPresenceFor(serverId),
              subscribe: (listener) => api.servers.onPresence(listener, serverId),
            },
          });
        },
        { keyed: (server) => server.id },
      ),
    );
    const openScope = createMemo(() => scopes().find((scope) => scope.serverId === wantedServerId()) ?? null);

    function close(): void {
      if (untrack(wantedServerId) === null) return;
      rememberOpenGuestChat(ownServerId, null);
      setWantedServerId(null);
    }

    function openInvitedChat(serverId: string): void {
      setAgentSetupOpen(false);
      setDirectTyping(false);
      clearDirectSelection();
      windowPage.showAgents();
      rememberOpenGuestChat(ownServerId, serverId);
      flush(() => setWantedServerId(serverId));
    }

    let listed: ReadonlySet<string> = new Set();
    const leftListeners = new Set<(serverIds: readonly string[]) => void>();
    createEffect(
      () => ({ ids: guestServers().map((server) => server.id), account: account() }),
      (current, previous) => {
        const left = [...listed].filter((id) => !current.ids.includes(id));
        listed = new Set(current.ids);
        if (left.length === 0 || current.account !== previous?.account) return;
        untrack(() => {
          const open = wantedServerId();
          if (open !== null && left.includes(open)) close();
          for (const id of left) forgetGuestHostName(id);
          for (const listener of leftListeners) listener(left);
        });
      },
    );

    return {
      scopes,
      listedScopes: () => scopes().filter((scope) => scope.phase() !== "removed"),
      openScope,
      openChatId: () => openScope()?.chatId ?? null,
      openInvitedChat,
      close,
      onLeft: (listener: (serverIds: readonly string[]) => void) => {
        leftListeners.add(listener);
        return () => leftListeners.delete(listener);
      },
    };
  },
});

export const GuestChatsProvider = GuestChats.provider;
export const useGuestChats = GuestChats.use;

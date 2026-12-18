import type { ChannelSummary } from "@codebot/contracts/ipc";
import { isNewerRelease } from "@codebot/contracts/release-version";
import { AGENT_NOTIFICATION_LEVELS_CAPABILITY } from "@codebot/contracts/team-protocol/agent-notification-levels-v1";
import { AGENT_HIDDEN_CAPABILITY } from "@codebot/contracts/team-protocol/current";
import { SIDEBAR_PINS_CAPABILITY } from "@codebot/contracts/team-protocol/sidebar-pins-v1";
import {
  createRemoteConnectionRecovery,
  isRemoteTimeoutFailure,
  isUnreachableServerFailure,
  type RemoteRecoveryStatus,
} from "@codebot/team-client/remote-recovery";
import { markRemoteSync } from "@codebot/team-client/sync-profile";
import { currentText } from "@codebot/ui/text";
import type { UserErrorDetails } from "@codebot/user-errors";
import {
  createEffect,
  createMemo,
  createSignal,
  createStore,
  flush,
  getOwner,
  isDisposed,
  onSettled,
  untrack,
} from "solid-js";
import { matchesShortcut } from "../../keyboard-shortcut-preference";
import { useNavigation } from "../../navigation";
import { createSimpleContext } from "../../simple-context";
import { useAuth } from "../account/account-context";
import { useAgentThreads } from "../agent-threads/agent-threads-context";
import { useAgents } from "../agents/agents-context";
import { useBrowserTabs } from "../browser/browser-context";
import { useChannels } from "../channels/channels-context";
import { useConversation } from "../conversation/conversation-context";
import { useDirectMessages } from "../conversation/direct-messages-context";
import { clearStorageUsageCache } from "../files/storage-usage";
import { useSetup } from "../onboarding/onboarding-context";
import { useSidebar } from "../sidebar/sidebar-context";
import { usePresence } from "../team/team-context";
import { deleteCachedWorkflows, keepCachedWorkflows } from "../workflows/workflow-cache";
import {
  deleteRemoteWorkspaceFrame,
  deleteRemoteWorkspaceFrames,
  readRemoteWorkspaceFrame,
  saveRemoteWorkspaceFrame,
} from "./remote-workspace-frame";
import { isGuestChatServer, serverSupportsCapability } from "./server-capabilities";
import { useServerSwitch } from "./server-switch";
import { useServers } from "./servers-context";
import { serversPort } from "./servers-port";

/** How often a background workspace read of another computer is tried again, and the first wait (doubled each time). */
const LATER_READ_RETRIES = 3;
const LATER_READ_RETRY_MS = 3_000;

const ServerScope = createSimpleContext({
  name: "Server scope",
  init: () => {
    const { centralAuth } = useAuth();
    const { setupState } = useSetup();
    const { servers, activeServerId, initialServersReady, serverLoadRequest, serversLoaded } = useServers();
    const {
      pendingAgentSelection,
      setPendingAgentSelection,
      pendingChannelSelection,
      setPendingChannelSelection,
      pendingThreadSelection,
      setPendingThreadSelection,
    } = useServerSwitch();
    const agentThreads = useAgentThreads();
    const channels = useChannels();
    const { setTeamPresence } = usePresence();
    const {
      activeDirectMemberId,
      directConversations,
      refreshDirectThreads,
      refreshDirectConversation,
      markDirectMessagesRead,
      conversationVisible,
    } = useDirectMessages();
    const {
      setModelOptions,
      activeAgent,
      setAgentStatus,
      applyStoredAgents,
      applyFrameAgents,
      applyUserHiddenAgents,
      applyOwnAgentLevels,
      ownAgentLevelsApplied,
      userHiddenAgents,
    } = useAgents();
    const {
      setBrowserControlState,
      supportsBrowser,
      loadDisplayState: loadBrowserDisplayState,
      loadControlState: loadBrowserControlState,
      beginBrowserLoad,
    } = useBrowserTabs();
    const {
      sidebarLayout,
      setSidebarLayout,
      loadLayout: loadSidebarLayout,
      reconcileActiveServerPins,
      syncActiveServerPins,
    } = useSidebar();
    const { globalSearchOpen, setGlobalSearchVisibility, selectAgent } = useNavigation();
    const { conversations, clearRecentReplies, requestConversationRead, applyConversationReads, isAgentChatOpen } =
      useConversation();

    const [bootstrapReady, setBootstrapReady] = createSignal(false);
    const [frameChannels, setFrameChannels] = createSignal<ChannelSummary[]>([]);
    const [connection, setConnection] = createStore<{
      hasContent: boolean;
      synced: boolean;
      loading: boolean;
      sequence: number | undefined;
      failed: boolean;
      /** The last failure was a refusal that a retry cannot fix (`isUnreachableServerFailure`). */
      unreachable: boolean;
      failure: UserErrorDetails | null;
      /** A clearer title for the failure card than the phase title (a host that does not answer). */
      failureTitle: string | null;
      panelsFailed: boolean;
      panelsLoading: boolean;
      recovery: RemoteRecoveryStatus;
    }>({
      hasContent: false,
      synced: false,
      loading: true,
      sequence: undefined,
      failed: false,
      unreachable: false,
      failure: null,
      failureTitle: null,
      panelsFailed: false,
      panelsLoading: false,
      recovery: { phase: "connecting", attempt: 0, remainingSeconds: 0 },
    });
    const selectedServer = () => servers().find((candidate) => candidate.id === activeServerId());
    const transportReady = () => {
      const server = selectedServer();
      if (server?.kind !== "remote") return true;
      return server.state === "online" && centralAuth().status !== "loading" && !server.capabilitiesPending;
    };
    const loaded = () =>
      connection.hasContent &&
      !connection.loading &&
      connection.sequence === selectedServer()?.connectionSequence &&
      connection.recovery.phase === "online" &&
      transportReady();
    createEffect(loaded, (ready) => {
      if (ready)
        setConnection((draft) => {
          draft.synced = true;
        });
    });
    const recovery = createRemoteConnectionRecovery(
      loadWorkspace,
      (error) => {
        if (!scopeIsCurrent()) return;
        const text = currentText();
        const server = selectedServer();
        const name = server?.name ?? "";
        const remote = server?.kind === "remote";
        const unreachable = remote && isUnreachableServerFailure(error);
        // The host is connected but does not answer the workspace reads in time. An older CodeBot there is the
        // likely reason when it is older than this app; else it is busy (or its agents are still starting).
        const timedOut = remote && !unreachable && isRemoteTimeoutFailure(error);
        const hostVersion = server?.compatibility?.hostAppVersion ?? null;
        const localVersion = server?.compatibility?.localAppVersion ?? null;
        const hostOlder = Boolean(hostVersion && localVersion && isNewerRelease(localVersion, hostVersion));
        const details = text.errorDetails(error, text.t("server.connection.failedDescription"));
        const failure = unreachable
          ? { ...details, message: text.t("server.connection.cannotOpenDetail", { name }) }
          : timedOut
            ? {
                ...details,
                message: hostOlder
                  ? text.t("server.connection.notAnsweringUpdate", {
                      name,
                      hostVersion: hostVersion ?? "",
                      version: localVersion ?? "",
                    })
                  : text.t("server.connection.notAnsweringDetail", { name }),
              }
            : details;
        const failureTitle = timedOut
          ? hostOlder
            ? text.t("server.compatibility.updateHostTitle", { name })
            : text.t("server.connection.notAnswering", { name })
          : null;
        setConnection((draft) => {
          draft.failed = true;
          draft.unreachable = unreachable;
          draft.failure = failure;
          draft.failureTitle = failureTitle;
          draft.loading = false;
        });
        // This app refuses the server before a request is sent: another attempt gives the same refusal. Stop the
        // automatic retries; Retry (`refresh`) or a new connection of the server starts again.
        if (unreachable) recovery.suspend();
      },
      (status) => {
        if (scopeIsCurrent())
          setConnection((draft) => {
            draft.recovery = status;
          });
      },
    );
    const owner = getOwner();
    const scopeIsCurrent = (): boolean => !(owner && isDisposed(owner));

    const signedInAccount = () => {
      const auth = centralAuth();
      return auth.status === "signed_in" ? auth.user.id : null;
    };
    let loadedAccount: string | null | undefined;

    let loadGeneration = 0;
    let loadingSequence: number | undefined;
    async function loadWorkspace(): Promise<void> {
      loadingSequence = undefined;
      try {
        await readWorkspace((sequence) => {
          loadingSequence = sequence;
        });
      } finally {
        loadingSequence = undefined;
      }
    }

    async function readWorkspace(started: (sequence: number | undefined) => void): Promise<void> {
      const generation = ++loadGeneration;
      const serverId = activeServerId();
      const server = selectedServer();
      const sequence = server?.connectionSequence;
      const isCurrent = () =>
        scopeIsCurrent() && generation === loadGeneration && sequence === selectedServer()?.connectionSequence;
      if (!isCurrent() || !transportReady()) return;
      if (server?.kind === "remote" && server.compatibility?.hostAppVersion) started(sequence);
      if (server?.kind === "remote") markRemoteSync("workspace-load");
      loadedAccount = untrack(signedInAccount);
      const remote = server?.kind === "remote";
      setConnection((draft) => {
        // Another computer keeps its failure card during the next attempt (no flash back to the loading scene);
        // the card goes when the attempt succeeds.
        if (!remote) {
          draft.failed = false;
          draft.unreachable = false;
          draft.failure = null;
          draft.failureTitle = null;
        }
        draft.loading = true;
      });
      void loadPanels();
      if (remote) {
        // Another computer: the agent list first, so the workspace opens as soon as it comes. The status, the models
        // and the read marks come after it and are read again if they fail; they do not hold the workspace.
        const account = loadedAccount;
        const guestChat = isGuestChatServer(server);
        if (!guestChat) {
          loadLater(
            () => serversPort().agent.getStatus(serverId),
            (status) => setAgentStatus(status),
            isCurrent,
          );
          loadLater(
            () => serversPort().agent.listModels(serverId),
            (models) => {
              setModelOptions(models);
              if (account) saveRemoteWorkspaceFrame(account, serverId, { models });
            },
            isCurrent,
          );
          loadLater(
            () => serversPort().agent.listConversationReads(serverId),
            (reads) => applyConversationReads(reads),
            isCurrent,
          );
        }
        const agents = await serversPort().agent.listAgents(serverId);
        if (!isCurrent()) return;
        applyStoredAgents(agents);
        reconcileActiveServerPins(agents.map((agent) => agent.id));
        setConnection((draft) => {
          draft.hasContent = true;
          draft.loading = false;
          draft.sequence = sequence;
          draft.failed = false;
          draft.unreachable = false;
          draft.failure = null;
          draft.failureTitle = null;
        });
        if (account && !guestChat) saveRemoteWorkspaceFrame(account, serverId, { agents });
        afterWorkspaceLoad(serverId, isCurrent);
        return;
      }
      const [status, models, agents, reads] = await Promise.all([
        serversPort().agent.getStatus(serverId),
        serversPort().agent.listModels(serverId),
        serversPort().agent.listAgents(serverId),
        serversPort()
          .agent.listConversationReads(serverId)
          .catch(() => null),
      ]);
      if (!isCurrent()) return;
      setAgentStatus(status);
      setModelOptions(models);
      if (reads) applyConversationReads(reads);
      applyStoredAgents(agents);
      reconcileActiveServerPins(agents.map((agent) => agent.id));
      setConnection((draft) => {
        draft.hasContent = true;
        draft.loading = false;
        draft.sequence = sequence;
      });
      afterWorkspaceLoad(serverId, isCurrent);
    }

    function afterWorkspaceLoad(serverId: string, isCurrent: () => boolean): void {
      void serversPort()
        .servers.getPresenceFor(serverId)
        .then((value) => {
          if (isCurrent()) setTeamPresence(value);
        })
        .catch(() => undefined);
      void refreshDirectThreads();
      void refreshDirectConversation();
    }

    /** Reads `read` in the background and applies it while the load is current; a failure is read again later. */
    function loadLater<T>(read: () => Promise<T>, apply: (value: T) => void, isCurrent: () => boolean): void {
      const attempt = (left: number, delayMs: number) => {
        read()
          .then((value) => {
            if (isCurrent()) apply(value);
          })
          .catch(() => {
            if (left <= 0 || !isCurrent()) return;
            setTimeout(() => {
              if (isCurrent()) attempt(left - 1, delayMs * 2);
            }, delayMs);
          });
      };
      attempt(LATER_READ_RETRIES, LATER_READ_RETRY_MS);
    }

    async function loadPanels() {
      const generation = loadGeneration;
      const server = selectedServer();
      const sequence = server?.connectionSequence;
      const isCurrent = () =>
        scopeIsCurrent() && generation === loadGeneration && sequence === selectedServer()?.connectionSequence;
      setConnection((draft) => {
        draft.panelsFailed = false;
        draft.panelsLoading = true;
      });
      const failed = () => {
        if (isCurrent())
          setConnection((draft) => {
            draft.panelsFailed = true;
          });
      };
      const account = server?.kind === "remote" ? untrack(signedInAccount) : null;
      if (isGuestChatServer(server)) {
        if (server && serverSupportsCapability(server, AGENT_NOTIFICATION_LEVELS_CAPABILITY)) {
          const appliedBefore = ownAgentLevelsApplied();
          void serversPort()
            .agent.listAgentNotificationLevels(server.id)
            .then((value) => {
              if (isCurrent() && ownAgentLevelsApplied() === appliedBefore) applyOwnAgentLevels(value);
            })
            .catch(() => undefined);
        }
        setConnection((draft) => {
          draft.panelsLoading = false;
        });
        return;
      }
      const reads = [
        loadSidebarLayout(server)
          .then((value) => {
            if (value && isCurrent()) {
              setSidebarLayout((current) => (value.revision >= current.revision ? value : current));
              if (account && server) saveRemoteWorkspaceFrame(account, server.id, { sidebarLayout: value });
            }
          })
          .catch(failed),
      ];
      if (server && serverSupportsCapability(server, SIDEBAR_PINS_CAPABILITY))
        void syncActiveServerPins().catch(() => undefined);
      if (server && serverSupportsCapability(server, AGENT_HIDDEN_CAPABILITY)) {
        reads.push(
          serversPort()
            .agent.listHiddenAgents(server.id)
            .then((value) => {
              if (!isCurrent()) return;
              applyUserHiddenAgents(value.agents);
              if (account) saveRemoteWorkspaceFrame(account, server.id, { hiddenAgents: value.agents });
            })
            .catch(failed),
        );
      }
      if (server && serverSupportsCapability(server, AGENT_NOTIFICATION_LEVELS_CAPABILITY)) {
        const appliedBefore = ownAgentLevelsApplied();
        void serversPort()
          .agent.listAgentNotificationLevels(server.id)
          .then((value) => {
            if (isCurrent() && ownAgentLevelsApplied() === appliedBefore) applyOwnAgentLevels(value);
          })
          .catch(() => undefined);
      }
      if (supportsBrowser(server)) {
        const applyDisplayState = beginBrowserLoad();
        reads.push(
          loadBrowserDisplayState(server)
            .then((value) => {
              if (isCurrent()) applyDisplayState(value);
            })
            .catch(failed),
        );
        reads.push(
          loadBrowserControlState(server)
            .then((value) => {
              if (isCurrent()) setBrowserControlState(value);
            })
            .catch(failed),
        );
      }
      await Promise.all(reads);
      if (isCurrent())
        setConnection((draft) => {
          draft.panelsLoading = false;
        });
    }

    onSettled(() => {
      const handleGlobalSearchShortcut = (event: KeyboardEvent) => {
        if (
          !matchesShortcut(event, "globalSearch") ||
          centralAuth().status !== "signed_in" ||
          setupState()?.completed !== true
        ) {
          return;
        }
        event.preventDefault();
        event.stopImmediatePropagation();
        setGlobalSearchVisibility(!globalSearchOpen());
      };
      window.addEventListener("keydown", handleGlobalSearchShortcut);
      const handleWindowFocus = () => {
        flush(() => {
          clearRecentReplies();
          const agentId = activeAgent()?.id;
          if (agentId && isAgentChatOpen(agentId) && (conversations[agentId]?.read?.unreadCount ?? 0) > 0) {
            requestConversationRead(agentId);
          }
          const memberId = activeDirectMemberId();
          if (memberId && conversationVisible() && (directConversations()[memberId]?.readState?.unreadCount ?? 0) > 0) {
            void markDirectMessagesRead(memberId).catch(() => undefined);
          }
        });
      };
      window.addEventListener("focus", handleWindowFocus);

      void initialServersReady.then(() => {
        if (scopeIsCurrent()) setBootstrapReady(true);
      });

      return () => {
        loadGeneration += 1;
        recovery.dispose();
        window.removeEventListener("keydown", handleGlobalSearchShortcut);
        window.removeEventListener("focus", handleWindowFocus);
      };
    });

    createEffect(
      createMemo(() => {
        const server = selectedServer();
        const account = signedInAccount();
        return server?.kind === "remote" && account && serversLoaded() && setupState()?.completed === true
          ? `${account}\0${server.id}`
          : null;
      }),
      (key) =>
        untrack(() => {
          if (!key || connection.hasContent) return;
          const [account = "", serverId = ""] = key.split("\0");
          const frame = readRemoteWorkspaceFrame(account, serverId);
          if (!frame?.agents.length) return;
          setModelOptions(frame.models);
          applyFrameAgents(frame.agents);
          applyUserHiddenAgents(frame.hiddenAgents);
          setFrameChannels(frame.channels);
          const layout = frame.sidebarLayout;
          if (layout) setSidebarLayout((current) => (layout.revision >= current.revision ? layout : current));
          setConnection((draft) => {
            draft.hasContent = true;
          });
          markRemoteSync("workspace-frame");
        }),
    );

    createEffect(
      () => {
        const server = selectedServer();
        const account = signedInAccount();
        return server?.kind === "remote" && account && loaded() && !connection.panelsLoading && !connection.panelsFailed
          ? { account, serverId: server.id, sidebarLayout: sidebarLayout(), hiddenAgents: userHiddenAgents() }
          : null;
      },
      (frame) => {
        if (frame)
          saveRemoteWorkspaceFrame(frame.account, frame.serverId, {
            sidebarLayout: frame.sidebarLayout,
            hiddenAgents: frame.hiddenAgents,
          });
      },
    );

    createEffect(
      () => centralAuth().status === "signed_out",
      (signedOut) => {
        if (!signedOut) return;
        deleteRemoteWorkspaceFrames(null);
        keepCachedWorkflows(null);
        clearStorageUsageCache();
      },
    );
    createEffect(
      createMemo(() => {
        const account = signedInAccount();
        if (!account || !serversLoaded()) return null;
        return [account, ...servers().flatMap((server) => (server.kind === "remote" ? [server.id] : []))].join("\0");
      }),
      (key) => {
        if (!key) return;
        const [account = "", ...serverIds] = key.split("\0");
        deleteRemoteWorkspaceFrames(account, serverIds);
        keepCachedWorkflows(account, serverIds);
      },
    );
    createEffect(
      createMemo(() => {
        const server = selectedServer();
        const account = signedInAccount();
        return account && server?.kind === "remote" && server.issue?.code === "authentication_required"
          ? `${account}\0${server.id}`
          : null;
      }),
      (key) => {
        if (!key) return;
        const [account = "", serverId = ""] = key.split("\0");
        deleteRemoteWorkspaceFrame(account, serverId);
        deleteCachedWorkflows(serverId);
      },
    );

    createEffect(
      () => serverLoadRequest(),
      (request) =>
        untrack(() => {
          if (request?.serverId !== activeServerId()) return;
          if (request.connectionSequence !== undefined && request.connectionSequence === loadingSequence) return;
          recovery.refresh();
        }),
    );

    createEffect(signedInAccount, (account) =>
      untrack(() => {
        if (account && loadedAccount !== undefined && account !== loadedAccount) recovery.refresh();
      }),
    );

    createEffect(
      () => ({ ready: bootstrapReady() && serversLoaded() && transportReady(), id: activeServerId() }),
      ({ ready }) => {
        if (!ready) loadGeneration += 1;
        recovery.setActive(ready);
      },
    );

    createEffect(
      () => pendingAgentSelection(),
      (agentId) => {
        if (!agentId) return;
        setPendingAgentSelection(null);
        selectAgent(agentId);
      },
    );
    createEffect(
      () => pendingThreadSelection(),
      (selection) => {
        if (!selection) return;
        setPendingThreadSelection(null);
        void agentThreads.openConversation(selection.agentId, selection.threadId);
      },
    );
    createEffect(
      () => pendingChannelSelection(),
      (channelId) => {
        if (!channelId) return;
        setPendingChannelSelection(null);
        void channels.open(channelId);
      },
    );

    return { loaded, connection, frameChannels, retryPanels: loadPanels, retry: () => recovery.refresh() };
  },
});

export const ServerScopeProvider = ServerScope.provider;
export const useServerScope = ServerScope.use;

import { foreignProvider, isKnownAgentProvider } from "@codebot/contracts/agent-providers";
import {
  type AgentModelId,
  type AgentProviderRef,
  type AgentReasoningEffort,
  agentNextProviderAccountId,
  DEFAULT_PROVIDER_ACCOUNT_ID,
  type DevServer,
  providerDisplayName,
  workspaceAccessEnforced,
} from "@codebot/contracts/ipc";
import { reasoningLabel } from "@codebot/ui/components/ProviderModelPicker";
import { findModelOption, providerAccountName } from "@codebot/ui/components/provider-accounts";
import { ConversationHeader as SharedConversationHeader } from "@codebot/ui/features/conversation/ConversationHeader";
import { ThreadHeader } from "@codebot/ui/features/conversation/threads/ThreadHeader";
import { DRAFT_THREAD_ID, MAIN_THREAD_ID } from "@codebot/ui/features/conversation/threads/thread-types";
import { Show } from "solid-js";
import { actionToast } from "../../action-toast";
import { DevServersChip } from "../dev-servers/DevServersChip";
import { openRemoteDevServer, usesDevServers } from "../dev-servers/dev-servers-store";
import { useConversationTerminal, useTerminalToggle } from "../terminal/terminal-scope";
import { useConversationViewScope } from "./conversation-scope";
import { memberBelowManage } from "./project-scope";

const loadAgentSettingsPanel = () => import("./AgentSettingsPanel");

interface BadgeRuntime {
  provider: AgentProviderRef;
  model: AgentModelId;
  reasoningEffort: AgentReasoningEffort;
  providerAccountId?: string | undefined;
}

import { useText } from "@codebot/ui/text";

export function ConversationHeader() {
  const { t } = useText();
  const {
    agentActivity,
    channel,
    fastMode,
    ultrafast,
    fastModeChange,
    props,
    runningTurnRuntime,
    selectAndConfirmModel,
    selectAndConfirmReasoning,
    setActiveRightPanel,
    settingsModel,
    settingsProvider,
    settingsReasoning,
    sideThreadOpen,
    messagePins,
    replyJump,
    moveThreadToPanel,
    startNewThread,
  } = useConversationViewScope();
  const terminalTarget = useConversationTerminal();
  const terminal = useTerminalToggle(terminalTarget);
  const devServersTarget = () => {
    const target = terminalTarget();
    return usesDevServers(props.server) && target?.cwd ? { scope: target.scope, folder: target.cwd } : null;
  };
  const openServerPage = async (server: DevServer, port: number): Promise<void> => {
    const { server: host, agent } = props;
    if (!host || !agent) return;
    await openRemoteDevServer(host.id, server.id, port, agent);
    setActiveRightPanel("browser");
  };
  const settingsHidden = () => memberBelowManage(props.agent?.id);
  const runningThreads = () => props.threads?.running ?? 0;
  const openMainChat = () => {
    const header = props.threads?.header;
    return header && sideThreadOpen() ? () => header.onOpen(MAIN_THREAD_ID) : undefined;
  };
  const titleSelected = () => (props.threads ? !sideThreadOpen() : undefined);
  const viewTaskId = () => (sideThreadOpen() ? (props.threads?.open?.id ?? DRAFT_THREAD_ID) : undefined);
  let pinOpens = 0;
  async function openPin(key: string): Promise<void> {
    const pin = messagePins.pin(key);
    if (!pin) return;
    const open = ++pinOpens;
    const opened =
      pin.taskId === null && !sideThreadOpen()
        ? await replyJump.jumpTo(pin.messageId)
        : ((await props.threads?.onOpenMessage(pin.taskId, pin.messageId)) ?? false);
    if (opened || open !== pinOpens) return;
    actionToast.error(t("chat.pins.missing"));
    messagePins.load();
  }
  const pinnedMessages = () => {
    if (!messagePins.available()) return undefined;
    return {
      pins: messagePins.items(viewTaskId()),
      agents: props.agents,
      onOpenChange: (open: boolean) => {
        if (open) messagePins.load();
      },
      onJump: (key: string) => void openPin(key),
      onUnpin: (key: string) => {
        const pin = messagePins.pin(key);
        if (pin) messagePins.set(pin.taskId ?? undefined, pin.messageId, false);
      },
    };
  };
  const mainBackgroundActivity = () => {
    const render = props.backgroundActivity;
    return render ? () => render(null) : undefined;
  };
  const working = () => agentActivity() === "Working";
  const providerName = (provider: AgentProviderRef) =>
    isKnownAgentProvider(provider) ? providerDisplayName(provider) : String(provider);
  const accountId = (runtime: BadgeRuntime) => runtime.providerAccountId ?? DEFAULT_PROVIDER_ACCOUNT_ID;
  const accountName = (runtime: BadgeRuntime) =>
    providerAccountName(
      t,
      props.agentStatus?.providers?.find((status) => status.id === runtime.provider)?.accounts ?? [],
      accountId(runtime),
    );
  const runtimeLabel = (runtime: BadgeRuntime, other: BadgeRuntime) => {
    const parts = [
      findModelOption(props.modelOptions, props.agentStatus?.providers, runtime.provider, runtime.model)?.name ??
        runtime.model,
    ];
    if (runtime.provider !== other.provider) parts.unshift(providerName(runtime.provider));
    else if (accountId(runtime) !== accountId(other)) parts.unshift(accountName(runtime));
    if (runtime.reasoningEffort !== other.reasoningEffort)
      parts.push(reasoningLabel(runtime.reasoningEffort, t, runtime.provider));
    return parts.join(" · ");
  };
  const pendingModel = () => {
    const agent = props.agent;
    if (!agent || !(working() || runningThreads() > 0)) return undefined;
    const running: BadgeRuntime = (working() ? runningTurnRuntime() : null) ?? agent;
    const next: BadgeRuntime = agent.pendingRuntime ?? {
      provider: settingsProvider(),
      model: settingsModel(),
      reasoningEffort: settingsReasoning(),
      providerAccountId: agent.providerAccountId,
    };
    if (
      running.provider === next.provider &&
      running.model === next.model &&
      running.reasoningEffort === next.reasoningEffort &&
      accountId(running) === accountId(next)
    )
      return undefined;
    return { running: runtimeLabel(running, next), next: runtimeLabel(next, running) };
  };
  return (
    <SharedConversationHeader
      agent={props.agent}
      title={channel ? <channel.HeaderTitle onOpenSettings={() => setActiveRightPanel("settings")} /> : undefined}
      onSettingsIntent={settingsHidden() ? undefined : () => void loadAgentSettingsPanel()}
      onOpenSettings={settingsHidden() ? undefined : () => setActiveRightPanel("settings")}
      onOpenChat={openMainChat()}
      titleSelected={titleSelected()}
      pendingModel={pendingModel()}
      modelPicker={{
        provider: settingsProvider(),
        foreignProvider: props.agent ? foreignProvider(props.agent.provider) : undefined,
        value: settingsModel(),
        reasoningEffort: settingsReasoning(),
        modelOptions: props.modelOptions,
        agentStatus: props.agentStatus,
        runtimeStatuses: props.providerRuntimeStatuses,
        customProviders: props.customProviders,
        customAgents: props.customAgents,
        onDownloadProvider: props.onDownloadProvider,
        onCancelProviderDownload: props.onCancelProviderDownload,
        onConnectProvider: props.onConnectProvider,
        canConnectProvider: props.canConnectProvider,
        onManageProviders: props.onManageProviders,
        disabledReason: t("conversation.header.modelsUnavailable"),
        accountChoice: true,
        providerAccountId: props.agent ? agentNextProviderAccountId(props.agent) : undefined,
        workspaceOnly: props.agent ? workspaceAccessEnforced(props.agent) : false,
        accountUsage: props.accountUsage,
        onChange: (model, provider, accountId, effort) =>
          void selectAndConfirmModel(model, provider, accountId, effort),
        onReasoningEffortChange: (effort) => void selectAndConfirmReasoning(effort),
        fastMode: fastMode(),
        ultrafast: ultrafast(),
        onFastModeChange: fastModeChange(),
      }}
      remoteControl={
        props.remoteDesktopEnabled !== false && props.server?.kind === "remote"
          ? {
              enabled: Boolean(props.remoteDesktopSessionActive || props.server.state === "online"),
              active: Boolean(props.remoteDesktopSessionActive),
              visible: Boolean(props.remoteDesktopVisible),
              onOpen: (trigger) => {
                if (props.server) void props.onOpenRemoteDesktop(props.server.id, trigger);
              },
            }
          : undefined
      }
      threads={
        <Show when={props.threads}>
          {(threads) => (
            <ThreadHeader
              {...threads().header}
              onNew={startNewThread}
              onMoveToSide={moveThreadToPanel}
              renderSubagents={props.backgroundActivity}
            />
          )}
        </Show>
      }
      pinnedMessages={pinnedMessages()}
      terminal={terminal()}
      devServers={
        <Show when={devServersTarget()} keyed>
          {(target) => (
            <DevServersChip
              scope={target.scope}
              folder={target.folder}
              agentId={props.agent?.id}
              onOpenPage={props.server?.kind === "remote" ? openServerPage : undefined}
            />
          )}
        </Show>
      }
      subagents={props.runningSubagents}
      processes={props.runningProcesses}
      backgroundActivity={mainBackgroundActivity()}
    />
  );
}

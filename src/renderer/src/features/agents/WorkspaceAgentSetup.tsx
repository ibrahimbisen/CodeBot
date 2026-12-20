import { LOCAL_SERVER_ID, type ProjectRuntime } from "@codebot/contracts/ipc";
import { TEAM_AGENT_CREATE_MODEL_CAPABILITY } from "@codebot/contracts/team-protocol/current";
import { PROJECTS_V1_CAPABILITY } from "@codebot/contracts/team-protocol/projects-v1";
import { PROVIDER_ACCOUNTS_CAPABILITY } from "@codebot/contracts/team-protocol/provider-accounts-v1";
import { findModelOption } from "@codebot/ui/components/provider-accounts";
import { resolveCreationModel } from "@codebot/ui/features/agents/agent-creation-model";
import {
  FIRST_AGENT_SUGGESTIONS,
  type FirstAgentDraft,
  FirstAgentSetup,
} from "@codebot/ui/features/agents/FirstAgentSetup";
import { useText } from "@codebot/ui/text";
import { createEffect, createMemo, createSignal, Show } from "solid-js";
import { useNavigation } from "../../navigation";
import { usePlatform } from "../../platform";
import { useProviders } from "../../providers";
import { useAuth } from "../account/account-context";
import { useCustomAgents } from "../custom-agents/custom-agents-context";
import { confirmModelChoice, withOpusRuntime } from "../model-confirm/model-confirm-state";
import { rememberModelConfirmed } from "../model-confirm/model-confirm-storage";
import { useSetup } from "../onboarding/onboarding-context";
import { useProjects } from "../projects/projects-context";
import { joinedServer, ServerWelcome } from "../servers/ServerWelcome";
import { serverCanAdminister } from "../servers/server-capabilities";
import { useServerSettings } from "../servers/server-settings";
import { useServers } from "../servers/servers-context";
import { usePresence } from "../team/team-context";
import { useAgentActions } from "./agent-actions";
import { createAgentComputer } from "./agent-computer";
import { useAgents } from "./agents-context";
import { withHostAccountUsage } from "./host-provider-accounts";

export function WorkspaceAgentSetup() {
  const {
    agentList,
    agentSetupDraft,
    setAgentSetupDraft,
    agentSetupModelTouched,
    setAgentSetupModelTouched,
    agentSetupError,
    creatingAgent,
    cancelAgentSetup,
    modelOptions,
    agentStatus,
    serverSetupChoice,
    hostAccountLimits,
    developmentCreation,
    setCreatingAgent,
    setAgentSetupError,
    updateAgent,
  } = useAgents();
  const { createAgent } = useAgentActions();
  const { t, errorMessage } = useText();
  const projects = usePlatform().chatWindow ? undefined : useProjects();
  const { openCreatedAgent } = useNavigation();
  const [chosenProjectId, setChosenProjectId] = createSignal<string | null>(null);
  const { setupState } = useSetup();
  const { customAgents } = useCustomAgents();
  const { activeServer, activeServerSupportsCapability } = useServers();
  const { teamPresence } = usePresence();
  const {
    providerRuntimeStatuses,
    providerRuntimeDownloadsAvailable,
    downloadProviderRuntime,
    cancelProviderRuntimeDownload,
    connectProvider,
    providerAdminServerId,
    activeCustomProviders,
  } = useProviders();
  const { openServerSettings } = useServerSettings();
  const auth = useAuth();
  const accountChoice = createMemo(() => serverCanAdminister(activeServer(), PROVIDER_ACCOUNTS_CAPABILITY));
  const localProviderDownloads = createMemo(
    () => activeServer()?.kind === "local" && providerRuntimeDownloadsAvailable(),
  );
  const manageProviders = createMemo(() => activeServer()?.kind === "local" || providerAdminServerId() !== undefined);
  const openProviderSettings = (trigger: HTMLElement) => {
    const server = activeServer();
    if (server) openServerSettings(server.id, trigger, "providers");
  };
  const createModelSupported = createMemo(
    () => activeServer()?.kind !== "remote" || activeServerSupportsCapability(TEAM_AGENT_CREATE_MODEL_CAPABILITY),
  );
  const projectChoices = createMemo(() =>
    projects && (activeServer()?.kind !== "remote" || activeServerSupportsCapability(PROJECTS_V1_CAPABILITY))
      ? projects.visibleProjects().map((project) => ({ id: project.id, name: project.name }))
      : [],
  );
  const projectId = () => {
    const chosen = chosenProjectId();
    return chosen && projectChoices().some((project) => project.id === chosen) ? chosen : null;
  };
  const projectRuntime = (draft: FirstAgentDraft): ProjectRuntime | null => {
    if (!createModelSupported()) return null;
    const reasoningEffort =
      draft.reasoningEffort ??
      modelOptions()?.find((option) => option.provider === draft.provider && option.id === draft.model)
        ?.defaultReasoningEffort;
    if (!reasoningEffort) return null;
    return {
      provider: draft.provider,
      model: draft.model,
      reasoningEffort,
      ...(draft.providerAccountId ? { providerAccountId: draft.providerAccountId } : {}),
    };
  };
  async function submit(draft: FirstAgentDraft): Promise<void> {
    if (!createModelSupported()) {
      await create(draft);
      return;
    }
    const serverId = activeServer()?.id ?? LOCAL_SERVER_ID;
    const choice = await confirmModelChoice({
      kind: "create",
      serverId,
      agentName: draft.name.trim() || t("agent.setup.nameFallback"),
      next: draft,
      nextName: findModelOption(modelOptions(), agentStatus().providers, draft.provider, draft.model)?.name,
    });
    if (!choice || serverId !== (activeServer()?.id ?? LOCAL_SERVER_ID)) return;
    if (choice.kind === "keep") {
      const agentId = await create(draft);
      if (agentId) rememberModelConfirmed(serverId, agentId, draft);
      return;
    }
    const next = withOpusRuntime(draft, choice.opus);
    if (next.provider !== draft.provider) next.providerAccountId = undefined;
    setAgentSetupModelTouched(true);
    setAgentSetupDraft(next);
    await create(next);
  }
  const computer = createAgentComputer({
    draft: agentSetupDraft,
    projectChosen: () => projectId() !== null,
    status: agentStatus,
    models: modelOptions,
  });
  function create(draft: FirstAgentDraft): Promise<string | undefined> {
    const targetId = projectId();
    return targetId ? createInProject(draft, targetId) : computer.create(draft, createAgent);
  }
  async function createInProject(draft: FirstAgentDraft, targetId: string): Promise<string | undefined> {
    if (!projects || creatingAgent()) return;
    setCreatingAgent(true);
    setAgentSetupError(null);
    try {
      const before = new Set(projects.project(targetId)?.agentIds ?? []);
      const detail = await projects.createAgent(targetId, {
        name: draft.name.trim(),
        role: t("project.agent.roleDefault"),
        instructions: draft.purpose.trim(),
        runtime: projectRuntime(draft),
      });
      const agentId = detail.project.agentIds.find((id) => !before.has(id));
      if (!agentId) return;
      await updateAgent(agentId, {
        avatarSeed: draft.avatarSeed,
        avatarHue: draft.avatarHue,
        avatarColor: draft.avatarColor ?? null,
      });
      setChosenProjectId(null);
      openCreatedAgent(agentId);
      return agentId;
    } catch (error) {
      setAgentSetupError(errorMessage(error, t("agent.error.createFailed")));
    } finally {
      setCreatingAgent(false);
    }
  }
  createEffect(
    () => ({
      touched: agentSetupModelTouched(),
      setup: serverSetupChoice() ?? setupState(),
      options: modelOptions(),
      status: agentStatus(),
      development: developmentCreation(),
      draft: agentSetupDraft(),
    }),
    ({ touched, setup, options, status, development, draft }) => {
      if (touched) return;
      const resolved = resolveCreationModel(setup, options, status, development);
      if (!resolved) return;
      if (
        draft.provider === resolved.provider &&
        draft.model === resolved.model &&
        draft.reasoningEffort === resolved.reasoningEffort
      )
        return;
      setAgentSetupDraft({
        ...draft,
        provider: resolved.provider,
        model: resolved.model,
        reasoningEffort: resolved.reasoningEffort,
      });
    },
  );

  return (
    <FirstAgentSetup
      value={agentSetupDraft()}
      intro={
        <Show when={agentList().length === 0 && joinedServer(activeServer()) ? activeServer() : undefined}>
          {(server) => (
            <ServerWelcome server={server()} presence={teamPresence()} nothingShared={projectChoices().length === 0} />
          )}
        </Show>
      }
      suggestions={FIRST_AGENT_SUGGESTIONS}
      mode={agentList().length === 0 ? "first" : "additional"}
      submitting={creatingAgent()}
      error={agentSetupError()}
      modelOptions={createModelSupported() ? modelOptions() : undefined}
      agentStatus={agentStatus()}
      accountChoice={accountChoice()}
      accountUsage={accountChoice() ? withHostAccountUsage(auth.accountUsage(), hostAccountLimits()) : undefined}
      runtimeStatuses={localProviderDownloads() ? providerRuntimeStatuses() : undefined}
      customProviders={activeCustomProviders()}
      customAgents={activeServer()?.kind === "local" ? customAgents() : undefined}
      onDownloadProvider={localProviderDownloads() ? downloadProviderRuntime : undefined}
      onCancelProviderDownload={localProviderDownloads() ? cancelProviderRuntimeDownload : undefined}
      onConnectProvider={localProviderDownloads() ? connectProvider : undefined}
      onAddCustomProvider={manageProviders() ? openProviderSettings : undefined}
      onManageProviders={manageProviders() ? openProviderSettings : undefined}
      onChange={(next) => {
        const current = agentSetupDraft();
        if (
          next.provider !== current.provider ||
          next.model !== current.model ||
          next.reasoningEffort !== current.reasoningEffort ||
          next.providerAccountId !== current.providerAccountId
        )
          setAgentSetupModelTouched(true);
        setAgentSetupDraft(next);
      }}
      projects={projectChoices()}
      projectId={projectId()}
      onProjectChange={setChosenProjectId}
      computer={computer.field()}
      onSubmit={submit}
      onCancel={agentList().length > 0 ? cancelAgentSetup : undefined}
    />
  );
}

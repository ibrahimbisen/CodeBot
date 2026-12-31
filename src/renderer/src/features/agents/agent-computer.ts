import {
  type AgentStatus,
  type ClientAgentModelOption,
  type CodeBotDesktopApi,
  LOCAL_SERVER_ID,
  type ServerSummary,
} from "@codebot/contracts/ipc";
import { AGENT_WELCOME_CAPABILITY, TEAM_AGENT_CREATE_MODEL_CAPABILITY } from "@codebot/contracts/team-protocol/current";
import { HOST_BORROW_CAPABILITY } from "@codebot/contracts/team-protocol/host-borrow-v1";
import { preferredLanguageName } from "@codebot/i18n/languages";
import { toast } from "@codebot/ui";
import { type AgentComputerFieldProps, AUTO_AGENT_COMPUTER } from "@codebot/ui/features/agents/AgentComputerField";
import type { FirstAgentDraft } from "@codebot/ui/features/agents/FirstAgentSetup";
import {
  type MachinePickPort,
  type MachinePickResult,
  type MachineRequest,
  machinePickText,
  pickMachine,
  readMachineFacts,
} from "@codebot/ui/features/servers/machine-pick";
import { useText } from "@codebot/ui/text";
import { createEffect, createMemo, createSignal, flush, untrack } from "solid-js";
import { useI18n } from "../../i18n-context";
import { pollWhileVisible } from "../../poll-while-visible";
import { machinePreference, newAgentComputerChoice, setNewAgentComputerChoice } from "../servers/machine-preferences";
import { isGuestChatServer, serverSupportsCapability } from "../servers/server-capabilities";
import { useServerSelection } from "../servers/server-selection";
import { useServers } from "../servers/servers-context";
import { createWithOperationId, newAgentInput } from "./agent-create-input";
import { useAgents } from "./agents-context";

const PREVIEW_REFRESH_MS = 10_000;

type AgentComputerPort = MachinePickPort & Pick<CodeBotDesktopApi["agent"], "createAgent">;

function agentComputerPort(): AgentComputerPort {
  const api = window.codebot;
  return {
    getStatus: (serverId) => api.agent.getStatus(serverId),
    listModels: (serverId) => api.agent.listModels(serverId),
    getMachineLoad: (serverId) => api.storage.getMachineLoad(serverId),
    borrowable: async (server) =>
      server.kind === "remote" && server.role === "member" && serverSupportsCapability(server, HOST_BORROW_CAPABILITY)
        ? (await api.hostBorrow.getStatus(server.id)).borrowable
        : null,
    createAgent: (input, serverId) => api.agent.createAgent(input, serverId),
  };
}

function machineRequest(draft: FirstAgentDraft): MachineRequest {
  return { provider: draft.provider, model: draft.model, providerAccountId: draft.providerAccountId };
}

export function createAgentComputer(deps: {
  draft: () => FirstAgentDraft;
  projectChosen: () => boolean;
  status: () => AgentStatus;
  models: () => ClientAgentModelOption[];
}) {
  const { servers, activeServer } = useServers();
  const { openInstalledMarketplaceAgent } = useServerSelection();
  const { creatingAgent, setCreatingAgent, setAgentSetupError } = useAgents();
  const { t, errorMessage } = useText();
  const i18n = useI18n();
  const [manual, setManual] = createSignal<string | null>(null);
  const [note, setNote] = createSignal<string | null>(null);
  const computers = createMemo(() => servers().filter((server) => !server.hidden && !isGuestChatServer(server)));
  const activeId = () => activeServer()?.id ?? LOCAL_SERVER_ID;
  const shown = () => computers().length > 1 && !deps.projectChosen();
  const value = () => {
    if (newAgentComputerChoice() === AUTO_AGENT_COMPUTER) return AUTO_AGENT_COMPUTER;
    const chosen = manual();
    return chosen && computers().some((server) => server.id === chosen) ? chosen : activeId();
  };

  async function pick(draft: FirstAgentDraft): Promise<MachinePickResult> {
    const currentId = untrack(activeId);
    const known = new Map([[currentId, { status: untrack(deps.status), models: untrack(deps.models) }]]);
    const facts = await readMachineFacts(untrack(computers), machinePreference, agentComputerPort(), known);
    return pickMachine(facts, machineRequest(draft), currentId, Date.now());
  }

  createEffect(
    () => {
      if (!shown() || value() !== AUTO_AGENT_COMPUTER) return "";
      return JSON.stringify([
        computers().map((server) => [server.id, server.state, machinePreference(server.id)]),
        machineRequest(deps.draft()),
      ]);
    },
    (previewKey) => {
      if (!previewKey) {
        setNote(null);
        return;
      }
      let current = true;
      setNote(t("agent.setup.computerChecking"));
      const refresh = () =>
        void pick(untrack(deps.draft)).then(
          (result) => {
            if (current) setNote(machinePickText(t, result));
          },
          () => undefined,
        );
      refresh();
      const stop = pollWhileVisible(refresh, PREVIEW_REFRESH_MS);
      return () => {
        current = false;
        stop();
      };
    },
  );

  const field = (): AgentComputerFieldProps | undefined =>
    shown()
      ? {
          choices: computers().map((server) => ({ id: server.id, name: server.name })),
          value: value(),
          note: note(),
          onChange: (computerId) => {
            if (computerId === AUTO_AGENT_COMPUTER) {
              setNewAgentComputerChoice(AUTO_AGENT_COMPUTER);
              return;
            }
            setNewAgentComputerChoice("manual");
            setManual(computerId);
          },
        }
      : undefined;

  async function createOn(
    target: ServerSummary,
    draft: FirstAgentDraft,
    reason: string | null,
  ): Promise<string | undefined> {
    const local = target.kind !== "remote";
    const input = newAgentInput(
      draft,
      local || serverSupportsCapability(target, TEAM_AGENT_CREATE_MODEL_CAPABILITY),
      local || serverSupportsCapability(target, AGENT_WELCOME_CAPABILITY),
      preferredLanguageName(i18n.language(), navigator.language),
    );
    const created = await createWithOperationId(
      (withId) => agentComputerPort().createAgent(withId, target.id),
      input,
      target.id,
      local === false,
    );
    toast.success(t("agent.setup.computerCreated", { name: target.name }), {
      ...(reason ? { description: reason } : {}),
    });
    setCreatingAgent(false);
    flush();
    await openInstalledMarketplaceAgent({ id: created.id, name: created.name }, target.id);
    return created.id;
  }

  async function create(
    draft: FirstAgentDraft,
    createHere: (draft: FirstAgentDraft) => Promise<string | undefined>,
  ): Promise<string | undefined> {
    const choice = untrack(value);
    const currentId = untrack(activeId);
    if (!untrack(shown) || choice === currentId) return createHere(draft);
    if (untrack(creatingAgent)) return;
    setCreatingAgent(true);
    setAgentSetupError(null);
    try {
      let reason: string | null = null;
      let targetId = choice;
      if (choice === AUTO_AGENT_COMPUTER) {
        const result = await pick(draft);
        reason = machinePickText(t, result);
        setNote(reason);
        if (!result.pick) {
          setAgentSetupError(reason);
          return;
        }
        targetId = result.pick.serverId;
      }
      const target = untrack(computers).find((server) => server.id === targetId);
      if (target?.state !== "online") {
        setAgentSetupError(t("agent.setup.computerOffline", { name: target?.name ?? targetId }));
        return;
      }
      if (target.id === currentId) {
        setCreatingAgent(false);
        flush();
        const agentId = await createHere(draft);
        if (agentId && reason)
          toast.success(t("agent.setup.computerCreated", { name: target.name }), { description: reason });
        return agentId;
      }
      return await createOn(target, draft, reason);
    } catch (error) {
      setAgentSetupError(errorMessage(error, t("agent.error.createFailed")));
    } finally {
      setCreatingAgent(false);
    }
  }

  return { field, create };
}

import {
  LOCAL_SERVER_ID,
  type ProjectSummary,
  projectAgentWorkspace,
  projectFolders,
  type ServerSummary,
} from "@codebot/contracts/ipc";
import { toast } from "@codebot/ui";
import { useText } from "@codebot/ui/text";
import { createEffect, createMemo, createSignal, onCleanup, untrack } from "solid-js";
import { usePlatform } from "../../platform";
import { useAgents } from "../agents/agents-context";
import { useConversationViewScope } from "../conversation/conversation-scope";
import { devServersPort, runSetupScript, stopDevServersIn } from "../dev-servers/dev-servers-store";
import { onNewChat } from "../dev-servers/new-chats";
import { useProjects } from "../projects/projects-context";
import { remoteToolsPort, usesRemoteTerminals } from "../servers/remote-tools-access";
import { useServers } from "../servers/servers-context";
import {
  closeTerminalScope,
  projectScopeKey,
  terminalPort,
  terminalScope,
  terminalScopesOfServer,
  toggleTerminalPanel,
} from "./terminal-sessions";

interface TerminalTarget {
  scope: string;
  cwd: string | null;
}

const [currentTarget, setCurrentTarget] = createSignal<TerminalTarget | null>(null);

function agentScopeKey(serverId: string, agentId: string): string {
  return `${serverId}\u0000agent\u0000${agentId}`;
}

function agentTerminalTarget(
  serverId: string,
  agent: { id: string; workspacePath?: string | undefined },
  projects: readonly ProjectSummary[],
): TerminalTarget {
  const project = projects.find((entry) => entry.archivedAt === null && entry.agentIds.includes(agent.id));
  return project
    ? { scope: projectScopeKey(serverId, project.id), cwd: projectAgentWorkspace(project, agent.id) }
    : { scope: agentScopeKey(serverId, agent.id), cwd: agent.workspacePath || null };
}

export function toggleCurrentTerminal(): boolean {
  const target = currentTarget();
  if (!target) return false;
  toggleTerminalPanel(target.scope, target.cwd);
  return true;
}

export function useConversationTerminal(): () => TerminalTarget | null {
  if (!terminalPort() && !remoteToolsPort()) return () => null;
  const platform = usePlatform();
  const { props, channel } = useConversationViewScope();
  const projects = platform.chatWindow ? undefined : useProjects();
  return createMemo((): TerminalTarget | null => {
    const server = props.server;
    const agent = props.agent;
    if (!projects || channel || !server || !agent) return null;
    if (server.kind === "local" ? !terminalPort() : !usesRemoteTerminals(server)) return null;
    return agentTerminalTarget(server.id, agent, projects.state.projects);
  });
}

export function useTerminalToggle(target: () => TerminalTarget | null) {
  return createMemo(() => {
    const value = target();
    if (!value) return undefined;
    return {
      open: terminalScope(value.scope)?.open === true,
      onToggle: () => toggleTerminalPanel(value.scope, value.cwd),
    };
  });
}

export function trackCurrentTerminal(target: () => TerminalTarget | null): void {
  createEffect(target, (value) => {
    setCurrentTarget(value);
    return () => {
      if (currentTarget() === value) setCurrentTarget(null);
    };
  });
}

function serverAnswers(server: ServerSummary | undefined, serverId: string): boolean {
  return server?.id === serverId && (server.kind === "local" || server.state === "online");
}

export function closeTerminalsOfRemovedOwners(): void {
  if (!terminalPort() && !remoteToolsPort()) return;
  const { activeServerId, activeServer } = useServers();
  const serverId = untrack(activeServerId);
  const agents = useAgents();
  const projects = useProjects();
  createEffect(
    () => ({
      server: serverId,
      ready: projects.state.loaded && agents.agentListSettled() && serverAnswers(activeServer(), serverId),
      projectIds: projects.visibleProjects().map((project) => project.id),
      agentIds: agents.agentList().map((agent) => agent.id),
    }),
    ({ server, ready, projectIds, agentIds }) => {
      if (!ready) return;
      const live = new Set([
        ...projectIds.map((id) => projectScopeKey(server, id)),
        ...agentIds.map((id) => agentScopeKey(server, id)),
      ]);
      for (const scope of terminalScopesOfServer(server)) if (!live.has(scope)) closeTerminalScope(scope);
    },
  );
}

/** Starts the setup script of the folder when the user starts a new thread or a new chat of an agent there. */
export function runSetupScriptsOfNewChats(): void {
  if (!devServersPort() || !terminalPort()) return;
  const { t, errorMessage } = useText();
  const agents = useAgents();
  const projects = useProjects();
  onCleanup(
    onNewChat(({ serverId, agentId }) => {
      if (serverId !== LOCAL_SERVER_ID) return;
      const target = untrack(() => {
        const agent = agents.agentList().find((entry) => entry.id === agentId);
        return agent && agentTerminalTarget(serverId, agent, projects.state.projects);
      });
      if (!target?.cwd) return;
      runSetupScript(target.scope, target.cwd).catch((error) =>
        toast.error(errorMessage(error, t("panel.devServers.failed"))),
      );
    }),
  );
}

const knownProjectFolders = new Set<string>();

export function stopDevServersOfRemovedProjects(): void {
  if (!devServersPort()) return;
  const { activeServerId } = useServers();
  const serverId = untrack(activeServerId);
  if (serverId !== LOCAL_SERVER_ID) return;
  const projects = useProjects();
  createEffect(
    () => ({
      ready: projects.state.loaded,
      folders: projects.visibleProjects().flatMap((project) => projectFolders(project)),
    }),
    ({ ready, folders }) => {
      if (!ready) return;
      const live = new Set(folders);
      for (const folder of [...knownProjectFolders]) {
        if (live.has(folder)) continue;
        knownProjectFolders.delete(folder);
        stopDevServersIn(folder);
      }
      for (const folder of live) knownProjectFolders.add(folder);
    },
  );
}

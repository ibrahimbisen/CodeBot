import { projectAgentWorkspace } from "@codebot/contracts/ipc";
import { createEffect, createMemo, createSignal, untrack } from "solid-js";
import { usePlatform } from "../../platform";
import { useAgents } from "../agents/agents-context";
import { useConversationViewScope } from "../conversation/conversation-scope";
import { useProjects } from "../projects/projects-context";
import { useServers } from "../servers/servers-context";
import {
  closeTerminalScope,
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

function projectScopeKey(serverId: string, projectId: string): string {
  return `${serverId}\u0000project\u0000${projectId}`;
}

function agentScopeKey(serverId: string, agentId: string): string {
  return `${serverId}\u0000agent\u0000${agentId}`;
}

export function toggleCurrentTerminal(): boolean {
  const target = currentTarget();
  if (!target) return false;
  toggleTerminalPanel(target.scope, target.cwd);
  return true;
}

export function useConversationTerminal(): () => TerminalTarget | null {
  if (!terminalPort()) return () => null;
  const platform = usePlatform();
  const { props, channel } = useConversationViewScope();
  const projects = platform.chatWindow ? undefined : useProjects();
  return createMemo((): TerminalTarget | null => {
    const server = props.server;
    const agent = props.agent;
    if (!projects || channel || !server || server.kind !== "local" || !agent) return null;
    const project = projects.state.projects.find(
      (entry) => entry.archivedAt === null && entry.agentIds.includes(agent.id),
    );
    if (project)
      return { scope: projectScopeKey(server.id, project.id), cwd: projectAgentWorkspace(project, agent.id) };
    return { scope: agentScopeKey(server.id, agent.id), cwd: agent.workspacePath || null };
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

export function closeTerminalsOfRemovedOwners(): void {
  if (!terminalPort()) return;
  const { activeServerId } = useServers();
  const serverId = untrack(activeServerId);
  const agents = useAgents();
  const projects = useProjects();
  createEffect(
    () => ({
      server: serverId,
      ready: projects.state.loaded && agents.agentListSettled(),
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

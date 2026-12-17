import type { ProjectSummary } from "@codebot/contracts/ipc";
import { createEffect, untrack } from "solid-js";
import { useProjects } from "../projects/projects-context";
import { useServers } from "../servers/servers-context";
import { useDynamicIsland } from "./dynamic-island-context";

export function IslandProjectNames() {
  const { activeServerId } = useServers();
  const { state, visibleProjects } = useProjects();
  const { dynamicIslandCoordinator, publishDynamicIslandPresentation } = useDynamicIsland();
  const serverId = untrack(activeServerId);

  createEffect(
    () => (state.loaded ? projectNamesByAgent(visibleProjects()) : null),
    (names) => {
      if (!names) return;
      dynamicIslandCoordinator.replaceProjectNames(serverId, names);
      publishDynamicIslandPresentation();
    },
  );

  return null;
}

function projectNamesByAgent(projects: readonly ProjectSummary[]): Record<string, string> {
  const names = new Map<string, string>();
  const shared = new Set<string>();
  for (const project of projects) {
    for (const agentId of project.agentIds) {
      if (names.has(agentId)) shared.add(agentId);
      names.set(agentId, project.name);
    }
  }
  return Object.fromEntries([...names].filter(([agentId]) => !shared.has(agentId)));
}

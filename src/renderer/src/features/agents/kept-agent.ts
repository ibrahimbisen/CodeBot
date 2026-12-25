import type { AgentProfile } from "@codebot/ui/data";
import { type Accessor, createProjection } from "solid-js";

export function createKeptAgent(agent: Accessor<AgentProfile | undefined>): Accessor<AgentProfile | undefined> {
  const kept = createProjection<{ agent?: AgentProfile | undefined }>(() => ({ agent: agent() }), {}, { key: "id" });
  return () => kept.agent;
}

import type { AgentLook } from "@codebot/contracts/ipc";
import type { AgentProfile } from "@codebot/ui/data";

export function lookProfile(id: string, name: string, look?: AgentLook | undefined): AgentProfile {
  return {
    id,
    name,
    title: "",
    description: "",
    notifications: true,
    provider: "claude",
    model: "",
    reasoningEffort: "medium",
    threadId: null,
    avatarSeed: look?.avatarSeed ?? id,
    avatarHue: look?.avatarHue ?? null,
    avatarColor: look?.avatarColor,
    avatarUrl: look?.avatarUrl ?? null,
    time: "",
    preview: "",
  };
}

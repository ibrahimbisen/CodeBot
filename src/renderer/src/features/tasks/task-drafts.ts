import type { DraftAttachment } from "@codebot/contracts/ipc";
import { createStore } from "solid-js";

export const START_DRAFT = "start";

interface ServerTaskDrafts {
  texts: Record<string, string>;
  files: Record<string, DraftAttachment[]>;
  agentId: string;
}

export type TaskDrafts = ReturnType<typeof createTaskDrafts>;

export function createTaskDrafts() {
  const [servers, setServers] = createStore<Record<string, ServerTaskDrafts>>({});

  function change(serverId: string, update: (drafts: ServerTaskDrafts) => void): void {
    setServers((current) => {
      current[serverId] ??= { texts: {}, files: {}, agentId: "" };
      update(current[serverId]);
    });
  }

  return {
    text: (serverId: string, key: string): string => servers[serverId]?.texts[key] ?? "",
    files: (serverId: string, key: string): DraftAttachment[] => servers[serverId]?.files[key] ?? [],
    agentId: (serverId: string): string => servers[serverId]?.agentId ?? "",
    setText(serverId: string, key: string, text: string): void {
      change(serverId, (drafts) => {
        drafts.texts[key] = text;
      });
    },
    setAgentId(serverId: string, agentId: string): void {
      change(serverId, (drafts) => {
        drafts.agentId = agentId;
      });
    },
    addFiles(serverId: string, key: string, files: readonly DraftAttachment[]): void {
      change(serverId, (drafts) => {
        drafts.files[key] = [...(drafts.files[key] ?? []), ...files];
      });
    },
    removeFiles(serverId: string, key: string, ids: ReadonlySet<string>): void {
      change(serverId, (drafts) => {
        const rest = (drafts.files[key] ?? []).filter((file) => !ids.has(file.id));
        if (rest.length) drafts.files[key] = rest;
        else delete drafts.files[key];
      });
    },
    putBack(serverId: string, key: string, text: string, files: readonly DraftAttachment[]): void {
      change(serverId, (drafts) => {
        const typed = drafts.texts[key] ?? "";
        drafts.texts[key] = typed.trim() ? `${text}\n${typed}` : text;
        if (files.length) drafts.files[key] = [...files, ...(drafts.files[key] ?? [])];
      });
    },
  };
}

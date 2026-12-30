import type { AttachmentImportEvent, DraftAttachment } from "@codebot/contracts/ipc";
import { createRoot, flush } from "solid-js";
import { beforeEach, describe, expect, it, vi } from "vitest";
import type { ConversationTarget } from "../conversation-types";
import { openAttachmentImportView } from "./attachment-import-view";
import { createAttachmentUploadStore } from "./attachment-upload-store";

const serverId = "studio";
const file: DraftAttachment = {
  id: "d1",
  name: "plan.pdf",
  size: 3,
  kind: "file",
  mimeType: "application/pdf",
  previewKind: "none",
  previewUrl: null,
};

let listeners: Set<(event: AttachmentImportEvent) => void>;
let resources: { importTargetAgents: Map<string, ConversationTarget>; importOwners: Map<string, object> };
let uploads: ReturnType<typeof createAttachmentUploadStore>;
let threadImports: Map<string, string>;
const discardDraftAttachment = vi.fn(async () => undefined);

function openView(agentId: string, thread?: string) {
  const added: Array<{ agentId: string; ids: string[] }> = [];
  const threadFiles: Array<{ key: string; ids: string[] }> = [];
  const close = openAttachmentImportView({
    agent: {
      onAttachmentImport: (listener) => {
        listeners.add(listener);
        return () => listeners.delete(listener);
      },
      discardAttachmentImport: vi.fn(),
      discardDraftAttachment,
    },
    resources,
    uploads,
    thread: {
      openDraftKey: () => thread,
      claimImport: (requestId) => {
        if (thread) threadImports.set(requestId, thread);
        return thread !== undefined;
      },
      releaseImport: (requestId) => {
        const key = threadImports.get(requestId);
        threadImports.delete(requestId);
        return key;
      },
      addFiles: (key, _serverId, files) => {
        threadFiles.push({ key, ids: files.map((item) => item.id) });
        return undefined;
      },
    },
    currentTarget: () => ({ agentId, serverId }),
    clearConversationError: () => undefined,
    setConversationErrors: () => undefined,
    setComposerError: () => undefined,
    syncAttachmentImports: () => undefined,
    addAttachments: async (attachments, target) => {
      added.push({ agentId: target.agentId, ids: attachments.map((item) => item.id) });
    },
  });
  return { added, threadFiles, close };
}

async function emit(event: AttachmentImportEvent): Promise<void> {
  for (const listener of [...listeners]) listener(event);
  for (let turn = 0; turn < 5; turn += 1) await Promise.resolve();
  flush();
}

const started = () => emit({ type: "started", requestId: "r1", serverId, files: [{ name: "plan.pdf", size: 3 }] });
const completed = () => emit({ type: "completed", requestId: "r1", serverId, attachments: [file] });

describe("an upload that ends after its chat closed", () => {
  beforeEach(() => {
    listeners = new Set();
    resources = { importTargetAgents: new Map(), importOwners: new Map() };
    threadImports = new Map();
    discardDraftAttachment.mockClear();
    createRoot(() => {
      uploads = createAttachmentUploadStore();
    });
  });

  it("goes to its own chat when another chat is open", async () => {
    const ada = openView("ada");
    await started();
    ada.close();
    const trip = openView("trip");
    await completed();
    expect(ada.added).toEqual([{ agentId: "ada", ids: ["d1"] }]);
    expect(trip.added).toEqual([]);
    expect(discardDraftAttachment).not.toHaveBeenCalled();
    expect(resources.importTargetAgents.size).toBe(0);
    expect(uploads.active()).toBe(false);
    expect(listeners.size).toBe(1);
  });

  it("goes to its own chat when no chat is open", async () => {
    const ada = openView("ada");
    await started();
    ada.close();
    expect(resources.importTargetAgents.size).toBe(1);
    await completed();
    expect(ada.added).toEqual([{ agentId: "ada", ids: ["d1"] }]);
    expect(uploads.active()).toBe(false);
    expect(listeners.size).toBe(0);
  });

  it("goes to its own thread", async () => {
    const ada = openView("ada", "thread-1");
    await started();
    ada.close();
    const again = openView("ada", "thread-2");
    await completed();
    expect(ada.threadFiles).toEqual([{ key: "thread-1", ids: ["d1"] }]);
    expect(again.threadFiles).toEqual([]);
  });

  it("shows the error at its own chat", async () => {
    const ada = openView("ada");
    await started();
    ada.close();
    await emit({ type: "error", requestId: "r1", serverId, message: "The disk is full." });
    expect(uploads.get("r1")?.error).toBeTruthy();
    expect(resources.importTargetAgents.size).toBe(0);
    expect(listeners.size).toBe(0);
  });

  it("does not take a new upload after it closed", async () => {
    const ada = openView("ada");
    await started();
    ada.close();
    const trip = openView("trip");
    await emit({ type: "started", requestId: "r2", serverId, files: [] });
    await emit({ type: "completed", requestId: "r2", serverId, attachments: [file] });
    expect(ada.added).toEqual([]);
    expect(trip.added).toEqual([{ agentId: "trip", ids: ["d1"] }]);
  });
});

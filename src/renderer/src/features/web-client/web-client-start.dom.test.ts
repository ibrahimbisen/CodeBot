import type { ClientAgentSummary } from "@codebot/contracts/ipc";
import { createRoot, flush } from "solid-js";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { mockAccountCatalogFetch } from "../../preview/mock-account-catalog";
import { createMockWebRuntime } from "../../preview/mock-web-runtime";
import { readRemoteWorkspaceFrame, saveRemoteWorkspaceFrame } from "../servers/remote-workspace-frame";
import { createWebWorkspace } from "./web-client-context";
import type { WebWorkspaceRuntime } from "./web-runtime";

const ACCOUNT = "preview-account";
const HOST = "preview-host";

let end: (() => void) | null = null;

function openWorkspace(change: Partial<WebWorkspaceRuntime> = {}) {
  return createRoot((dispose) => {
    end = dispose;
    return createWebWorkspace({
      accountId: ACCOUNT,
      accountFetch: mockAccountCatalogFetch(),
      onSessionCheck: async () => undefined,
      createRuntime: (...args) => ({ ...createMockWebRuntime(...args), ...change }),
    });
  });
}

async function online(workspace: ReturnType<typeof openWorkspace>): Promise<ClientAgentSummary[]> {
  await vi.waitFor(() => {
    flush();
    expect(workspace.state.synced).toBe(true);
    expect(workspace.state.panelsLoading).toBe(false);
  });
  return [...workspace.state.agents];
}

describe("the chat that the web app opens at its start", () => {
  beforeEach(() => localStorage.clear());
  afterEach(() => end?.());

  it("knows a copied agent at the next start", async () => {
    const workspace = openWorkspace();
    const [first] = await online(workspace);
    const copyId = await workspace.duplicateAgent(first?.id ?? "");
    expect(copyId).not.toBeNull();
    await workspace.select(copyId ?? "");
    const frame = readRemoteWorkspaceFrame(ACCOUNT, HOST);
    expect(frame?.selectedAgentId).toBe(copyId);
    expect(frame?.agents.some((agent) => agent.id === copyId)).toBe(true);
  });

  it("skips a hidden agent when the last chat is gone", async () => {
    const agents = await online(openWorkspace());
    end?.();
    const [hidden, shown] = agents;
    saveRemoteWorkspaceFrame(ACCOUNT, HOST, {
      agents,
      selectedAgentId: "agent-gone",
      hiddenAgents: [{ agentId: hidden?.id ?? "", hiddenAt: "2026-12-24T12:00:00.000Z" }],
    });
    const workspace = openWorkspace();
    await online(workspace);
    expect(workspace.state.selectedId).toBe(shown?.id);
  });

  it("forgets the last chat when the server shows no agents", async () => {
    await online(openWorkspace());
    end?.();
    expect(readRemoteWorkspaceFrame(ACCOUNT, HOST)?.selectedAgentId).not.toBeNull();
    const workspace = openWorkspace({ listAgents: async () => [] });
    expect(await online(workspace)).toEqual([]);
    expect(workspace.state.selectedId).toBeNull();
  });
});

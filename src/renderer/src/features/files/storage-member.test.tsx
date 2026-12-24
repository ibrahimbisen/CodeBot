import type { AgentStorageRow } from "@codebot/contracts/ipc";
import { agentFilesLinkValue } from "@codebot/ui/features/files/AgentFilesView";
import { StorageOverview } from "@codebot/ui/features/files/StorageOverview";
import { render, screen } from "@solidjs/testing-library";
import { describe, expect, it } from "vitest";

const rows: AgentStorageRow[] = [
  { agentId: "writer", bytes: 3_072, fileCount: 2, conversationCount: 1 },
  { agentId: "coder", bytes: 1_024, fileCount: 1, conversationCount: 1 },
];

describe("the storage of a server for a member", () => {
  it("counts the agents that the member can use when the server gives no total", () => {
    render(() => (
      <StorageOverview
        hostName="Studio"
        state="ready"
        breakdown={[]}
        agents={[]}
        agentUsage={rows}
        conversations={[]}
        files={[]}
        canManage={false}
        onRescan={() => undefined}
        onOpenAgent={() => undefined}
        onOpenConversation={() => undefined}
        onClear={() => undefined}
        onPreviewFile={() => undefined}
        onFileAction={() => undefined}
      />
    ));
    expect(screen.getByRole("heading", { name: "Agents that you can use on Studio" })).toBeTruthy();
    expect(screen.getByText("4 KB")).toBeTruthy();
    expect(screen.queryByText("Nothing stored yet")).toBeNull();
  });

  it("shows no size for an agent before the server gives one", () => {
    expect(agentFilesLinkValue(null)).toBeUndefined();
    expect(agentFilesLinkValue({ breakdown: [], agents: [] })).toBeUndefined();
    expect(agentFilesLinkValue({ breakdown: [], agents: rows.slice(1) })).toBe("1 KB");
  });
});

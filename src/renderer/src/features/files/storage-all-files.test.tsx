import type { StoredFileRow } from "@codebot/contracts/ipc";
import { StorageOverview } from "@codebot/ui/features/files/StorageOverview";
import type { SettingsCrumb } from "@codebot/ui/features/settings/SettingsDialogShell";
import { fireEvent, render, screen } from "@solidjs/testing-library";
import { flush } from "solid-js";
import { describe, expect, it } from "vitest";

const file: StoredFileRow = {
  id: "file-1",
  name: "notes.txt",
  mimeType: "text/plain",
  size: 2_048,
  kind: "file",
  previewKind: "text",
  previewUrl: null,
  source: "attachment",
  agentId: null,
  conversation: null,
  messageId: null,
  createdAt: "2026-12-24T10:00:00.000Z",
  status: "available",
  deletable: false,
};

describe("the list of all files on the storage page", () => {
  it("gives the settings window a way back to the overview", () => {
    const details: Array<SettingsCrumb | null> = [];
    render(() => (
      <StorageOverview
        hostName="This computer"
        state="ready"
        breakdown={[{ category: "workspaces", bytes: 2_048, removable: false }]}
        agents={[]}
        agentUsage={[]}
        conversations={[]}
        files={[file]}
        onRescan={() => undefined}
        onOpenAgent={() => undefined}
        onOpenConversation={() => undefined}
        onClear={() => undefined}
        onPreviewFile={() => undefined}
        onFileAction={() => undefined}
        onDetailChange={(detail) => details.push(detail)}
      />
    ));
    fireEvent.click(screen.getByRole("button", { name: /All files/ }));
    flush();
    expect(details.at(-1)?.title).toBe("All files");
    details.at(-1)?.back();
    flush();
    expect(details.at(-1)).toBeNull();
    expect(screen.getByRole("button", { name: /All files/ })).toBeTruthy();
  });
});

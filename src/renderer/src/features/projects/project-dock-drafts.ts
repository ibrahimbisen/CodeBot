import { explorerDrafts } from "../explorer/explorer-drafts";

export function filePanelDraftKey(panelId: string): string {
  return `project-panel\n${panelId}`;
}

export function hasFilePanelDraft(panelId: string): boolean {
  return explorerDrafts.has(filePanelDraftKey(panelId));
}

export function discardFilePanelDraft(panelId: string): void {
  explorerDrafts.delete(filePanelDraftKey(panelId));
}

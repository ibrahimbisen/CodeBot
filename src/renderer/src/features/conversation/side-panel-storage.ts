import { isAttachmentSummary } from "@codebot/contracts/ipc";
import { isDynamicRecord, isString } from "@codebot/contracts/runtime-values";
import { createEffect, type Store } from "solid-js";
import { readRestoreLastWorkspace } from "../../restore-workspace-preference";
import type { RightPanelMode } from "./conversation-types";
import { filePreviewKey, type SidePanelFile, type SidePanelState, type SidePanelsState } from "./stores/panels-store";

const SIDE_PANEL_FILES_STORAGE_KEY = "codebot:side-panel-files";
const LOCAL_ATTACHMENT_URL = /^codebot-attachment:/u;

interface StoredSidePanels {
  shown: boolean;
  side: Record<string, SidePanelState>;
}

export function readStoredSidePanels(): StoredSidePanels {
  if (!readRestoreLastWorkspace()) return { shown: false, side: {} };
  try {
    return decodeStoredSidePanels(JSON.parse(window.localStorage.getItem(SIDE_PANEL_FILES_STORAGE_KEY) ?? "null"));
  } catch {
    return { shown: false, side: {} };
  }
}

export function writeSidePanelsOnChange(
  panels: Store<SidePanelsState>,
  rightPanels: () => Record<string, RightPanelMode>,
): void {
  createEffect(
    () => storableSidePanels(panels.side, rightPanels()),
    (value) => {
      try {
        window.localStorage.setItem(SIDE_PANEL_FILES_STORAGE_KEY, value);
      } catch {}
    },
    { defer: true },
  );
}

function storableSidePanels(side: Record<string, SidePanelState>, rightPanels: Record<string, RightPanelMode>): string {
  const owners = Object.fromEntries(
    Object.entries(side).flatMap(([ownerId, state]) => {
      const files = state.files.flatMap((file) =>
        isStorableSource(file.source) ? [{ name: file.name, source: file.source }] : [],
      );
      const livePage = state.livePage ?? null;
      if (files.length === 0 && !livePage) return [];
      const file = files.some((item) => filePreviewKey(item.source) === state.file) ? state.file : null;
      if (!livePage) return [[ownerId, { files, file }]];
      return [[ownerId, { files, file, livePage, liveSelected: state.selected === "live" }]];
    }),
  );
  const shownOwner =
    Object.keys(owners).find(
      (ownerId) =>
        (rightPanels[ownerId] === "file-preview" && owners[ownerId]?.file) || rightPanels[ownerId] === "live",
    ) ?? null;
  return JSON.stringify({ shownOwner, owners });
}

function isStorableSource(source: SidePanelFile["source"]): boolean {
  if (source.kind !== "attachment") return true;
  const url = source.attachment.previewUrl;
  return url === null || LOCAL_ATTACHMENT_URL.test(url);
}

function decodeStoredSidePanels(value: unknown): StoredSidePanels {
  if (!isDynamicRecord(value) || !isDynamicRecord(value.owners)) return { shown: false, side: {} };
  const side = Object.fromEntries(
    Object.entries(value.owners).flatMap(([ownerId, owner]) => {
      const state = decodeOwner(owner);
      return state ? [[ownerId, state]] : [];
    }),
  );
  const shownState = isString(value.shownOwner) ? side[value.shownOwner] : undefined;
  const shown = Boolean(shownState?.file || shownState?.selected === "live");
  return { shown, side };
}

function decodeOwner(value: unknown): SidePanelState | null {
  if (!isDynamicRecord(value) || !Array.isArray(value.files)) return null;
  const files = value.files.flatMap((item: unknown): SidePanelFile[] => {
    if (!isDynamicRecord(item) || !isString(item.name)) return [];
    const source = decodeSource(item.source);
    if (!source || !isStorableSource(source)) return [];
    const key = filePreviewKey(source);
    return [{ key, name: item.name, folder: source.kind === "workspace-folder", source, unavailable: false }];
  });
  const livePage = decodeLivePage(value.livePage);
  if (files.length === 0 && !livePage) return null;
  const file = isString(value.file) && files.some((item) => item.key === value.file) ? value.file : null;
  if (!livePage) return { panes: [], selected: null, files, file, maximized: false };
  const selected = value.liveSelected === true ? "live" : null;
  return { panes: ["live"], selected, files, file, maximized: false, livePage };
}

function decodeLivePage(value: unknown): { path: string; name: string } | null {
  if (!isDynamicRecord(value) || !isString(value.path) || !isString(value.name)) return null;
  return { path: value.path, name: value.name };
}

function decodeSource(value: unknown): SidePanelFile["source"] | null {
  if (!isDynamicRecord(value)) return null;
  if (value.kind === "attachment")
    return isAttachmentSummary(value.attachment) ? { kind: "attachment", attachment: value.attachment } : null;
  if (!isString(value.path)) return null;
  if (value.kind === "shared") return { kind: "shared", path: value.path };
  if (!isString(value.agentId)) return null;
  if (value.kind === "workspace-folder") return { kind: "workspace-folder", agentId: value.agentId, path: value.path };
  if (value.kind !== "workspace") return null;
  return {
    kind: "workspace",
    agentId: value.agentId,
    path: value.path,
    folder: isString(value.folder) ? value.folder : undefined,
  };
}

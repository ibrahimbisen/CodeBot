import type { HiddenReloadBlocker } from "@codebot/contracts/ipc";
import { onCleanup, onSettled, untrack } from "solid-js";
import { useTurns } from "../../turns";
import { useAgentThreads } from "../agent-threads/agent-threads-context";
import { useAgents } from "../agents/agents-context";
import { useConversationController } from "../conversation/conversation-controller-context";
import type { ComposerDraft } from "../conversation/conversation-types";
import { useDirectMessages } from "../conversation/direct-messages-context";
import { hasKeptRecording } from "../conversation/kept-recordings";
import { useDynamicIsland } from "../dynamic-island/dynamic-island-context";
import { useRemoteDesktop } from "../remote-desktop/remote-desktop-context";
import { useServerScope } from "../servers/server-scope";
import { useServers } from "../servers/servers-context";
import { speechBusy } from "../speech/speech-playback";
import { spokenRepliesPending } from "../speech/speech-replies";
import { hiddenReloadBlockers, hiddenReloadPort, holdHiddenReload } from "./hidden-reload";
import { useWindowPage } from "./window-page-context";

const ISLAND_MODES_THE_PAGE_RESTORES = new Set(["idle", "message", "working"]);

function draftKeepsMoreThanText(draft: ComposerDraft): boolean {
  return draft.attachments.length > 0 || draft.replyToMessageId !== null;
}

export function HiddenReloadBridge() {
  const windowPage = useWindowPage();
  const scope = useServerScope();
  const { servers, activeServerId } = useServers();
  const { activeAgentId } = useAgents();
  const agentThreads = useAgentThreads();
  const { activeTurns } = useTurns();
  const { activeDirectMember } = useDirectMessages();
  const remoteDesktop = useRemoteDesktop();
  const { dynamicIslandCoordinator } = useDynamicIsland();
  const conversation = useConversationController();

  const pageHeld = () =>
    !scope.loaded() ||
    windowPage.page() !== "agents" ||
    activeDirectMember() !== undefined ||
    remoteDesktop.remoteDesktopWorkspaceVisible();
  const draftHeld = () => {
    const agentId = activeAgentId();
    return (
      [conversation.drafts(), conversation.channelDrafts(), conversation.threadDrafts()].some((drafts) =>
        Object.values(drafts).some(draftKeepsMoreThanText),
      ) ||
      Object.keys(conversation.feedbackFixes()).length > 0 ||
      (agentId !== "" && agentThreads.hasDraft(agentId))
    );
  };
  const islandHeld = () => {
    const activeId = activeServerId();
    const otherIds = servers()
      .map((server) => server.id)
      .filter((serverId) => serverId !== activeId);
    if (otherIds.length > 0) {
      const mode = dynamicIslandCoordinator.presentation(otherIds).mode;
      if (mode !== "idle" && mode !== "working") return true;
    }
    return !ISLAND_MODES_THE_PAGE_RESTORES.has(dynamicIslandCoordinator.presentation([activeId]).mode);
  };
  const agentsWork = () =>
    Object.values(activeTurns()).some((turnId) => turnId !== null) ||
    dynamicIslandCoordinator.presentation(servers().map((server) => server.id)).mode === "working";
  const checks: [HiddenReloadBlocker, () => boolean][] = [
    ["page", pageHeld],
    ["draft", draftHeld],
    ["edit", () => conversation.editingAgentId() !== null || conversation.threadQueueEdit() !== null],
    ["upload", () => conversation.attachmentUploads.active()],
    ["sending", () => conversation.pendingSends.unsettled()],
    ["working", agentsWork],
    [
      "voice",
      () => conversation.voicePhase() !== "idle" || hasKeptRecording() || speechBusy() || spokenRepliesPending(),
    ],
    [
      "side-panel",
      () =>
        Object.values(conversation.rightPanels()).some((mode) => mode !== "none") ||
        conversation.sidebarFilePreview() !== null ||
        conversation.browserWindowOpen(),
    ],
    ["input", () => conversation.chatSearchOpen()],
    [
      "remote-desktop",
      () =>
        remoteDesktop.activeRemoteDesktopSession() !== undefined ||
        remoteDesktop.remoteDesktopConnectingServerId() !== null,
    ],
    ["island", islandHeld],
  ];
  for (const [blocker, held] of checks) onCleanup(holdHiddenReload(blocker, held));

  onSettled(() =>
    hiddenReloadPort().hiddenReload.onRequest(({ requestId }) => {
      const blockers = untrack(hiddenReloadBlockers);
      const port = hiddenReloadPort().hiddenReload;
      void port
        .memoryMb()
        .then((memoryMb) => port.answer({ requestId, blockers, memoryMb }))
        .catch(() => undefined);
    }),
  );

  return null;
}

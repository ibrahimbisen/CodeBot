import { type AgentProviderId, agentSteersTurns, isKnownAgentProvider } from "@codebot/contracts/agent-providers";
import { supportedAttachmentExtensions } from "@codebot/contracts/attachment-files";
import {
  type AccountUsageLimit,
  AGENT_GOAL_LIMITS,
  type AgentWait,
  CUSTOM_PROVIDER_DEFAULT_INPUTS,
  CUSTOM_PROVIDER_INPUT_KINDS,
  type CustomProviderModel,
  type CustomProviderSummary,
  canPreviewAttachment,
  customProviderOfModel,
  DEFAULT_PROVIDER_ACCOUNT_ID,
  hostChatCommand,
  LOCAL_SERVER_ID,
  type QueueSnapshot,
  queueHoldWorker,
  routineRunsTurn,
  savedCustomModelId,
  VOICE_MODELS,
} from "@codebot/contracts/ipc";
import {
  TEAM_ANY_FILE_ATTACHMENTS_CAPABILITY,
  TEAM_EML_ATTACHMENTS_CAPABILITY,
  TEAM_MEDIA_ATTACHMENTS_CAPABILITY,
  TEAM_MP4_ATTACHMENTS_CAPABILITY,
  TEAM_SVG_ATTACHMENTS_CAPABILITY,
  TEAM_ZIP_ATTACHMENTS_CAPABILITY,
} from "@codebot/contracts/team-protocol/current";
import { sourceText } from "@codebot/i18n/source";
import { spentUsageWindow } from "@codebot/team-client/plan-limits";
import { Button, CopyButton, Input, toast, X } from "@codebot/ui";
import { paidOutsidePool } from "@codebot/ui/components/provider-accounts";
import { AwaitingReplies } from "@codebot/ui/features/conversation/AwaitingReplies";
import { ComposerAddMenu } from "@codebot/ui/features/conversation/ComposerAddMenu";
import { ComposerAttachmentRow } from "@codebot/ui/features/conversation/ComposerAttachmentRow";
import { ComposerEditor } from "@codebot/ui/features/conversation/ComposerEditor";
import { ComposerErrorBanner } from "@codebot/ui/features/conversation/ComposerErrorBanner";
import {
  ComposerGoalNotice,
  ComposerNotice,
  ComposerSignInNotice,
  ComposerUpdateNotice,
  ComposerUsageLimitNotice,
} from "@codebot/ui/features/conversation/ComposerNotice";
import { ComposerReplyPreview } from "@codebot/ui/features/conversation/ComposerReplyPreview";
import { ComposerSendControl, type ComposerSendVoice } from "@codebot/ui/features/conversation/ComposerSendControl";
import { ComposerStackCard } from "@codebot/ui/features/conversation/ComposerStackCard";
import {
  ComposerCompactionNotice,
  ContextUsageMeter,
  contextUsageView,
} from "@codebot/ui/features/conversation/ContextUsage";
import { createSteerHold } from "@codebot/ui/features/conversation/createSteerHold";
import { type OpenWaitItem, OpenWaits } from "@codebot/ui/features/conversation/OpenWaits";
import { nextSteerableDelivery } from "@codebot/ui/features/conversation/queue-steer";
import { SpeakingBar } from "@codebot/ui/features/conversation/SpeakingBar";
import { slashCommandRoute } from "@codebot/ui/features/conversation/slash-command-route";
import { ComposerVoiceControls } from "@codebot/ui/features/conversation/VoiceRecordingMorph";
import { useText } from "@codebot/ui/text";
import { usesTouchLayout } from "@codebot/ui/utils";
import { createEffect, createMemo, createSignal, createStore, Loading, lazy, Show, snapshot } from "solid-js";
import { appPort } from "../../app-port";
import { reportErrorBanner, reportNotification } from "../../error-reports";
import { currentShortcut, shortcutLabel } from "../../keyboard-shortcut-preference";
import { deviceSendShortcut, sendShortcutAriaKey, sendShortcutHintKey } from "../../send-shortcut-preference";
import { isCloudFilesError, readableAgentError } from "../agents/agent-error-text";
import { folderAccessError, folderPrivacyPane } from "../agents/folder-access";
import { customProviderRestartMessage } from "../custom-providers/custom-provider-restart";
import { loadProjectScripts, projectScriptsOf, usesDevServers } from "../dev-servers/dev-servers-store";
import { ProjectScriptsDialog } from "../dev-servers/ProjectScriptsDialog";
import { MemberWorkNotice } from "../servers/MemberWorkNotice";
import { createAgentGoal, goalCommand, goalCommandEntry, withGoalCommand } from "../slash-commands/goal-command";
import { planCommandEntry, planCommandText, withPlanCommand } from "../slash-commands/plan-command";
import { isScriptsCommand, scriptsCommandEntry, withScriptsCommand } from "../slash-commands/scripts-command";
import {
  sideQuestionCommandEntry,
  sideQuestionCommandText,
  withSideQuestionCommand,
} from "../slash-commands/side-question-command";
import { createSlashCommandsFor } from "../slash-commands/slash-commands-source";
import { speechReading } from "../speech/speech-playback";
import { stopSpokenReply } from "../speech/speech-replies";
import { useConversationTerminal } from "../terminal/terminal-scope";
import { serverOfScope } from "../terminal/terminal-sessions";
import { ConversationBrowserTabNotice } from "./ConversationBrowserTabNotice";
import { copyComposerSelection, readComposerCopy } from "./composer-clipboard";
import { createComposerResize } from "./composer-resize";
import { useConversationController } from "./conversation-controller-context";
import { composerDraftKey } from "./conversation-keys";
import { useConversationViewScope } from "./conversation-scope";
import { ViewOnlyNote } from "./ProjectChatNotices";
import { planModeOn, setPlanMode } from "./plan-mode-store";
import { agentProjectScope, viewOnlyAgent } from "./project-scope";
import {
  createPromptHistoryBrowser,
  popPromptStash,
  promptStash,
  pushPromptStash,
  recordPrompt,
} from "./prompt-history";
import { conversationOwnerId, currentConversationTarget } from "./stores/composer-store";

const [dismissedCompactions, setDismissedCompactions] = createSignal<Record<string, string>>({});
const [dismissedUsageLimits, setDismissedUsageLimits] = createStore<Record<string, Record<string, string>>>({});

export function ConversationComposer() {
  const {
    agentReady,
    providerUpdateRequired,
    attachmentAction,
    attachmentBusy,
    uploadFailed,
    currentUploads,
    removeUpload,
    retryUpload,
    awaitingReplies,
    dismissAwaitingReplies,
    stopAwaitingReply,
    openWaitingAgent,
    composerFocusRequest,
    composerHasContent,
    currentChatConversationKey,
    currentChatError,
    currentChatErrorReference,
    currentChatErrorRun,
    currentChatErrorLink,
    currentChatErrorDetails,
    currentChatErrorNotice,
    currentDraft,
    currentTarget,
    dismissCurrentChatErrors,
    installedSkills,
    installedSkillsLoadFailed,
    mcpServers,
    editQueuedMessage,
    cancelQueuedMessageEdit,
    editingDeliveryId,
    editingPendingSave,
    openAttachmentPicker,
    pasteFiles,
    presentedQueueDeliveries,
    previewAttachment,
    openExternalMessageUrl,
    sendMessageAgain,
    takeBackRewindDraft,
    props,
    quoteRequest,
    openQuote,
    taggableBrowserTabs,
    taggableThreads,
    openTaggedReference,
    queuePanelVisible,
    queueOpen,
    renderedQueueDeliveries,
    releaseCutAttachments,
    removeAttachment,
    reorderPresentedQueue,
    replyTarget,
    setComposerFocusRequest,
    setAttachmentPickerElement,
    setShowComposerActions,
    showComposerActions,
    startVoiceRecording,
    stopVoiceRecording,
    cancelVoiceRecording,
    submitComposer,
    steerComposer,
    composerAnswersPrompt,
    submitting,
    rowDraftAttachments,
    currentPastePreviews,
    updateCurrentDraft,
    restoreDraftText,
    updateTeamTyping,
    voiceElapsedSeconds,
    voiceLevels,
    voiceLimitNotice,
    dismissVoiceLimitNotice,
    voiceLanguageNotice,
    dismissVoiceLanguageNotice,
    chooseOtherVoiceLanguage,
    voiceLiveText,
    voicePhase: sharedVoicePhase,
    voiceThreadKey,
    voiceModelProgress,
    sideQuestionAvailable,
    openSideQuestion,
    askSideQuestionNow,
    voiceConversationAvailable,
    voiceConversationOpen,
    toggleVoiceConversation,
    sendStarting,
    channel,
    providerSilentMinutes,
    providerOffline,
    agentProviderName,
    sideThreadOpen,
    canTeachBrowserTask,
    openBrowserTeach,
    clearScreen,
  } = useConversationViewScope();
  const { t, format, errorMessage, sourceText: localizeSourceText } = useText();
  const voicePhase = () => (voiceThreadKey() === undefined ? sharedVoicePhase() : "idle");
  const threadVoiceBusy = () => voiceThreadKey() !== undefined && sharedVoicePhase() !== "idle";
  const messageLabel = () =>
    channel
      ? t("channel.composer.placeholder", { name: channel.name() })
      : props.agent?.name
        ? t("composer.placeholder.message", { name: props.agent.name })
        : t("composer.placeholder.messageAgent");
  const slash = createSlashCommandsFor(() => {
    const agentId = props.agent?.id;
    return agentId && !channel ? { agentId, serverId: props.server?.id ?? LOCAL_SERVER_ID } : undefined;
  });
  const planChat = () => {
    const agentId = props.agent?.id;
    const serverId = props.server?.id ?? LOCAL_SERVER_ID;
    return agentId && !channel && props.agent?.provider === "claude" && serverId === LOCAL_SERVER_ID
      ? { agentId, serverId }
      : undefined;
  };
  const planOn = () => {
    const chat = planChat();
    return chat ? planModeOn(chat.serverId, chat.agentId) : false;
  };
  const [skillPickerRequest, setSkillPickerRequest] = createSignal(0);
  const pickSkill = () => (channel ? undefined : () => setSkillPickerRequest((current) => current + 1));
  const teachTask = () => (channel || !canTeachBrowserTask() ? undefined : () => void openBrowserTeach());
  const sideQuestionShown = () => !channel && sideQuestionAvailable();
  const askSideQuestion = () => {
    if (!sideQuestionShown()) return undefined;
    return () => {
      const draft = currentDraft();
      const text = draft.attachments.length === 0 ? draft.text : "";
      if (text) updateCurrentDraft({ text: "" });
      openSideQuestion(text);
    };
  };
  const agentGoal = createAgentGoal(() => {
    const agentId = props.agent?.id;
    return agentId && !channel ? { agentId, serverId: props.server?.id ?? LOCAL_SERVER_ID } : undefined;
  });
  const terminalTarget = useConversationTerminal();
  const scriptsTarget = () => {
    const target = terminalTarget();
    if (!usesDevServers(props.server)) return null;
    return target?.cwd ? { scope: target.scope, folder: target.cwd } : null;
  };
  const [editingScripts, setEditingScripts] = createSignal<{ scope: string; folder: string } | null>(null);
  const runScriptsCommand = (text: string): boolean => {
    const target = scriptsTarget();
    const chat = currentTarget();
    if (!target || !chat || editingDeliveryId() || currentDraft().attachments.length > 0 || !isScriptsCommand(text))
      return false;
    updateCurrentDraft({ text: "" });
    void loadProjectScripts(serverOfScope(target.scope), target.folder).then(
      () => setEditingScripts(target),
      (error) => {
        restoreDraftText(chat, text);
        refuseCommand(errorMessage(error, t("panel.devServers.failed")));
      },
    );
    return true;
  };
  const slashCommands = createMemo(() => {
    const listed = slash.commands();
    if (listed === undefined) return listed;
    const commands = scriptsTarget()
      ? withScriptsCommand(listed, scriptsCommandEntry({ description: t("slash.scripts.description") }))
      : listed;
    const withGoal = agentGoal.available()
      ? withGoalCommand(
          commands,
          goalCommandEntry({ description: t("slash.goal.description"), argumentHint: t("slash.goal.argumentHint") }),
        )
      : commands;
    const withPlan = planChat()
      ? withPlanCommand(
          withGoal,
          planCommandEntry({ description: t("slash.plan.description"), argumentHint: t("slash.plan.argumentHint") }),
        )
      : withGoal;
    if (!sideQuestionShown()) return withPlan;
    return withSideQuestionCommand(
      withPlan,
      sideQuestionCommandEntry({ description: t("slash.btw.description"), argumentHint: t("slash.btw.argumentHint") }),
    );
  });
  const goalAction = (work: Promise<void>, failure: string, restore?: string) => {
    const chat = currentTarget();
    work.catch((error) => {
      if (restore !== undefined && chat) restoreDraftText(chat, restore);
      refuseCommand(errorMessage(error, failure));
    });
  };
  const runGoalCommand = (text: string): boolean => {
    const draft = currentDraft();
    if (!agentGoal.available() || editingDeliveryId() || draft.attachments.length > 0) return false;
    const command = goalCommand(text);
    if (!command) return false;
    updateCurrentDraft({ text: "" });
    const current = agentGoal.goal();
    switch (command.kind) {
      case "set":
        goalAction(agentGoal.set(command.text), t("chat.goal.setFailed"), draft.text);
        break;
      case "stop":
        goalAction(agentGoal.stop(), t("chat.goal.stopFailed"), draft.text);
        break;
      case "clear":
        goalAction(agentGoal.clear(), t("chat.goal.clearFailed"), draft.text);
        break;
      case "max":
        if (command.turns === null) {
          updateCurrentDraft({ text: draft.text });
          toast.error(t("chat.goal.maxTurnsInvalid", { max: AGENT_GOAL_LIMITS.maxTurns }));
          break;
        }
        if (!current) {
          toast(t("chat.goal.none"));
          break;
        }
        goalAction(
          agentGoal.update(command.turns).then(() => {
            toast(t("chat.goal.maxTurnsSet", { max: command.turns ?? 0 }));
          }),
          t("chat.goal.setFailed"),
          draft.text,
        );
        break;
      case "show":
        toast(current ? current.text : t("chat.goal.none"));
        break;
    }
    return true;
  };
  const sideQuestionCommand = () => {
    const draft = currentDraft();
    if (!sideQuestionShown() || editingDeliveryId() || draft.attachments.length > 0) return null;
    return sideQuestionCommandText(draft.text);
  };
  const openVoiceConversation = () =>
    voiceConversationAvailable() && !channel?.guest && !voiceConversationOpen() ? toggleVoiceConversation : undefined;
  const sendVoice = (): ComposerSendVoice | undefined => {
    if (!(props.agent || channel) || channel?.guest || !voiceConversationAvailable()) return undefined;
    if (composerHasContent() || editingDeliveryId() || sharedVoicePhase() !== "idle") return undefined;
    if (attachmentBusy() || uploadFailed() || submitting() || !agentReady() || providerUpdateRequired())
      return undefined;
    if (voiceConversationOpen()) return "end";
    return sendStarting() ? undefined : "start";
  };
  const savePending = () => Boolean(editingDeliveryId() && editingPendingSave());
  const uploadFiles = createMemo(() =>
    currentUploads().flatMap((upload) =>
      upload.files.map((file, index) => ({
        key: `${upload.requestId}:${index}`,
        uploadId: upload.requestId,
        name: file.name,
        size: file.size,
        sent: upload.files.length === 1 ? upload.sent : null,
        error: upload.error,
      })),
    ),
  );
  const composerAttachmentRow = () =>
    rowDraftAttachments().length > 0 || currentPastePreviews().length > 0 || uploadFiles().length > 0;
  const composerResize = createComposerResize({
    full: () => currentDraft().text.includes("\n") || composerAttachmentRow(),
    empty: () => currentDraft().text.length === 0,
    conversationKey: () => currentChatConversationKey() ?? "",
  });
  const editorLocked = () =>
    !agentReady() &&
    !((props.agent || channel) && (props.agentStatus.phase === "starting" || props.agentStatus.phase === "restarting"));
  const queueOwner = () => {
    const target = currentConversationTarget(props);
    return target && `${target.serverId}:${target.agentId}`;
  };
  const controller = useConversationController();
  const feedbackFix = () => {
    const target = currentConversationTarget(props);
    if (!target || channel) return undefined;
    const fix = controller.feedbackFixes()[composerDraftKey(target)];
    return fix && currentDraft().text.trim() ? { target, fix } : undefined;
  };
  const awaitingVisible = () => awaitingReplies().length > 0;
  const waitItems = createMemo(() => openWaitItems(props.waits ?? [], props.queue));
  const waitsVisible = () => waitItems().length > 0 && Boolean(props.onCancelWait);
  const queueRows = () => (queueOpen() ? presentedQueueDeliveries() : renderedQueueDeliveries());
  const voiceAvailable = () => !props.runtime;
  const speaking = () => {
    const reading = speechReading();
    return reading &&
      reading.agentId === conversationOwnerId(props) &&
      reading.serverId === (props.server?.id ?? "local") &&
      !voiceConversationOpen()
      ? reading
      : null;
  };
  const speakingAgent = () => (channel ? channel.voiceAgent() : props.agent);
  const context = () =>
    props.contextState?.agentId === props.agent?.id && props.contextState?.threadId === props.agent?.threadId
      ? props.contextState
      : undefined;
  const newChat = () =>
    props.agent && props.onClearAgentContext ? { agent: props.agent, start: props.onClearAgentContext } : undefined;
  const promptScope = () => currentChatConversationKey() ?? "";
  const promptHistory = createPromptHistoryBrowser(promptScope);
  const stashShortcut = () => currentShortcut("stashDraft");
  const stashDraft = (value: string): string | undefined => {
    if (value.trim()) {
      if (!pushPromptStash(value)) return undefined;
      promptHistory.reset();
      toast.success(t("composer.stash.saved", { shortcut: shortcutLabel("stashDraft", t) }));
      return "";
    }
    return popPromptStash();
  };
  // The stash button: take the newest stashed draft back. A draft with text in the box goes to the stash first.
  const restoreStashedDraft = () => {
    const text = popPromptStash();
    if (text === undefined) return;
    const current = currentDraft().text;
    if (current.trim()) pushPromptStash(current);
    promptHistory.reset();
    updateCurrentDraft({ text });
    updateTeamTyping(text);
    setComposerFocusRequest((value) => value + 1);
  };
  // `/plan` turns plan mode on or off for this chat; `/plan <text>` turns it on and sends the text.
  const runPlanCommand = (text: string): boolean => {
    const chat = planChat();
    if (!chat || editingDeliveryId()) return false;
    const message = planCommandText(text);
    if (message === null) return false;
    if (message === "") {
      if (currentDraft().attachments.length > 0) return false;
      const on = !planOn();
      setPlanMode(chat.serverId, chat.agentId, on);
      updateCurrentDraft({ text: "" });
      toast.success(t(on ? "claudeCode.planMode.turnedOn" : "claudeCode.planMode.turnedOff"));
      return true;
    }
    setPlanMode(chat.serverId, chat.agentId, true);
    recordPrompt(promptScope(), text);
    promptHistory.reset();
    updateCurrentDraft({ text: message });
    submitComposer();
    return true;
  };
  const submitOrStartNewChat = () => {
    const draft = currentDraft();
    if (runGoalCommand(draft.text)) return;
    if (runPlanCommand(draft.text)) return;
    if (runScriptsCommand(draft.text)) return;
    const sideQuestionText = sideQuestionCommand();
    if (sideQuestionText !== null) {
      updateCurrentDraft({ text: "" });
      askSideQuestionNow(sideQuestionText);
      return;
    }
    const plain = !channel && !editingDeliveryId() && draft.attachments.length === 0;
    const command = plain ? hostChatCommand(draft.text) : null;
    const compact = props.onCompactAgentContext;
    if (command === "compact" && compact) {
      runHostCommand(draft.text, compact, t("composer.context.compactFailed"));
      return;
    }
    const start = newChat()?.start;
    if (command !== null && !(command === "clear" && start)) {
      refuseCommand(t("slash.command.unavailable", { command: draft.text.trim() }));
      return;
    }
    if (command === "clear" && start) {
      runHostCommand(draft.text, start, t("agentSettings.newChat.failed"));
      return;
    }
    const route = plain ? slashCommandRoute(slashCommands(), draft.text) : null;
    if (route?.kind === "terminalOnly") {
      refuseCommand(t("slash.command.terminalOnly", { command: draft.text.trim() }));
      return;
    }
    if (route?.kind === "screen") {
      updateCurrentDraft({ text: "" });
      slash.openScreen(route.screen);
      return;
    }
    recordPrompt(promptScope(), draft.text);
    promptHistory.reset();
    submitComposer();
  };
  // A command that the app does not take stays in the box, with the caret at the end, and the reason shows.
  const refuseCommand = (reason: string, id?: string) => {
    toast.error(reason, id === undefined ? undefined : { id });
    setComposerFocusRequest((value) => value + 1);
  };
  let commandRunning = false;
  // The box empties only after the app took the command.
  const runHostCommand = (text: string, run: () => Promise<void>, failure: string) => {
    if (commandRunning) return;
    commandRunning = true;
    const chat = currentChatConversationKey();
    run()
      .then(
        () => {
          if (currentChatConversationKey() === chat && currentDraft().text === text) updateCurrentDraft({ text: "" });
        },
        // One id: the same failure again updates the open toast and does not stack another.
        (error) => refuseCommand(errorMessage(error, failure), "chat-command-failed"),
      )
      .finally(() => {
        commandRunning = false;
      });
  };
  const newChatMenuItem = () => {
    const action = newChat();
    return action && { ...action, disabled: context()?.compaction?.status === "running" };
  };
  const compaction = () => {
    const value = context()?.compaction;
    return value && value.id !== dismissedCompactions()[currentChatConversationKey() ?? ""] ? value : null;
  };

  const signInRequired = createMemo(() => {
    const provider = props.agent?.provider;
    if (!provider || !props.onSignInProvider) return null;
    if (provider === "opencode") return null;
    const status = props.agentStatus.providers?.find((item) => item.id === provider);
    return status?.state === "sign-in-required" ? status : null;
  });
  const updateOpenCodeKey = () => {
    if (props.agent?.provider !== "opencode") return undefined;
    const error = currentChatError();
    const keyError = (["error.provider.opencodeKeyExpired", "error.provider.opencodeKeyRefused"] as const).some(
      (key) => error === localizeSourceText(sourceText(key)),
    );
    return keyError ? props.onManageProviders : undefined;
  };
  const errorInChat = (error: string) => {
    for (let index = props.messages.length - 1; index >= 0; index -= 1) {
      const message = props.messages[index];
      if (message?.author === "you") return false;
      const marker = message?.actionMarker;
      if (
        (marker?.kind === "sign-in-failure" || marker?.kind === "no-answer") &&
        readableAgentError(marker.text) === error
      )
        return true;
    }
    return false;
  };
  const lastOwnMessage = () => {
    for (let index = props.messages.length - 1; index >= 0; index -= 1) {
      const message = props.messages[index];
      if (message?.author === "you" && !message.actionMarker && (message.body.trim() || message.attachments?.length))
        return message;
    }
    return null;
  };
  const folderAccessAction = () => {
    const error = currentChatError();
    const kind = folderAccessError(error);
    if (!error || !(kind || isCloudFilesError(error))) return undefined;
    const local = (props.server?.id ?? LOCAL_SERVER_ID) === LOCAL_SERVER_ID;
    const privacy = kind === "blocked" && local && props.platform === "darwin";
    const retry = () => {
      const message = lastOwnMessage();
      dismissCurrentChatErrors();
      if (message) void sendMessageAgain(message);
      else setComposerFocusRequest((current) => current + 1);
    };
    return (
      <>
        <Show when={privacy}>
          <Button
            variant="outline"
            size="sm"
            type="button"
            onClick={() => void appPort().openExternal(folderPrivacyPane(error))}
          >
            {t("composer.folderAccess.openSettings")}
          </Button>
        </Show>
        <Button variant="outline" size="sm" type="button" onClick={retry}>
          {t("composer.folderAccess.tryAgain")}
        </Button>
      </>
    );
  };
  const goBackAction = () => {
    const rewind = props.rewind;
    const message = channel ? null : rewind?.failedMessage();
    if (!rewind || !message) return undefined;
    return (
      <Button variant="outline" size="sm" type="button" onClick={() => rewind.ask(message)}>
        {t("composer.rewind.goBack")}
      </Button>
    );
  };
  const errorBannerAction = () => {
    const action = errorRemedyAction();
    const goBack = goBackAction();
    if (!action) return goBack;
    return (
      <>
        {action}
        {goBack}
      </>
    );
  };
  const [undoingRewind, setUndoingRewind] = createSignal(false);
  const undoRewind = async () => {
    setUndoingRewind(true);
    try {
      await props.rewind?.runUndo();
      takeBackRewindDraft();
    } catch (error) {
      toast.error(errorMessage(error, t("error.backend.chatRewindUndoEnded")));
    } finally {
      setUndoingRewind(false);
    }
  };
  const errorRemedyAction = () => {
    const folderAction = folderAccessAction();
    if (folderAction) return folderAction;
    const updateKey = updateOpenCodeKey();
    if (updateKey)
      return (
        <Button variant="outline" size="sm" type="button" onClick={(event) => updateKey(event.currentTarget)}>
          {t("composer.updateKey.action")}
        </Button>
      );
    const link = currentChatErrorLink();
    if (link)
      return (
        <Button
          variant="outline"
          size="sm"
          type="button"
          onClick={() => void openExternalMessageUrl(link, { ownBrowser: true })}
        >
          {t("composer.verifyAccount.action")}
        </Button>
      );
    const details = currentChatErrorDetails();
    if (details)
      return (
        <CopyButton
          value={details}
          variant="outline"
          size="sm"
          label={t("agent.error.copyDetails")}
          onCopyError={() => toast.error(t("app.clipboard.copyFailed"))}
        />
      );
    return undefined;
  };
  const steers = () => !props.agent || agentSteersTurns(props.agent, props.modelOptions);
  const sendQueued = () => (steers() ? props.onSteerQueuedMessage : props.onSendQueuedMessageNow);
  const routineTurn = () => routineRunsTurn(props.queue?.deliveries, props.activeTurnId);
  const steerRefused = () => steers() && routineTurn();
  const steerOnTab = () =>
    props.activeTurnId &&
    !channel &&
    sendQueued() &&
    !steerRefused() &&
    !editingDeliveryId() &&
    composerHasContent() &&
    sideQuestionCommand() === null &&
    sharedVoicePhase() === "idle" &&
    agentReady() &&
    !attachmentBusy() &&
    !uploadFailed() &&
    !submitting()
      ? steerComposer
      : undefined;
  const takesQueuedKey = () =>
    Boolean(sendQueued() && props.activeTurnId) &&
    !channel &&
    !steerRefused() &&
    !editingDeliveryId() &&
    !composerHasContent() &&
    sharedVoicePhase() === "idle" &&
    !submitting();
  let composerWrap: HTMLDivElement | undefined;
  const steerHold = createSteerHold({
    surface: () => composerWrap,
    chat: () => {
      const target = currentConversationTarget(props);
      return target && composerDraftKey(target);
    },
    deliveries: presentedQueueDeliveries,
    allowed: () => steers() && takesQueuedKey(),
    steer: (id) => props.onSteerQueuedMessage(id),
  });
  const sendNextQueuedNow = () => {
    const send = props.onSendQueuedMessageNow;
    if (steers() || !send || !takesQueuedKey()) return undefined;
    const next = nextSteerableDelivery(presentedQueueDeliveries(), true);
    return next ? () => send(next.id) : undefined;
  };
  const textOnlyCustomModel = createMemo(() => {
    const agent = props.agent;
    if (channel || agent?.provider !== "pi" || !props.onUpdateCustomProvider) return undefined;
    if (!currentDraft().attachments.some((attachment) => attachment.kind === "image")) return undefined;
    const endpoint = customProviderOfModel(agent.model, props.customProviders ?? []);
    if (endpoint?.harness !== "pi") return undefined;
    const model = endpoint.models.find(
      (item) => savedCustomModelId(endpoint.id, endpoint.harness, item.id) === agent.model,
    );
    if (!model || (model.inputs ?? CUSTOM_PROVIDER_DEFAULT_INPUTS.pi).includes("image")) return undefined;
    return { endpoint, model };
  });
  const [allowingImages, setAllowingImages] = createSignal(false);
  const allowImages = async (endpoint: CustomProviderSummary, model: CustomProviderModel) => {
    const update = props.onUpdateCustomProvider;
    if (!update || allowingImages()) return;
    setAllowingImages(true);
    try {
      const restart = await update({
        id: endpoint.id,
        name: endpoint.name,
        baseUrl: endpoint.baseUrl,
        models: snapshot(endpoint.models).map((item) =>
          item.id === model.id
            ? {
                ...item,
                inputs: CUSTOM_PROVIDER_INPUT_KINDS.filter((kind) => kind === "image" || item.inputs?.includes(kind)),
              }
            : item,
        ),
      });
      toast.success(customProviderRestartMessage("Saved", restart, t));
    } catch (error) {
      toast.error(errorMessage(error, t("customProvider.saveFailed")));
    } finally {
      setAllowingImages(false);
    }
  };
  const providerWaitNotice = createMemo(() => {
    const provider = agentProviderName();
    if (!provider) return null;
    if (providerOffline())
      return { title: t("composer.providerWait.offlineTitle"), body: t("composer.providerWait.offline", { provider }) };
    const minutes = providerSilentMinutes();
    if (minutes === null) return null;
    const duration = format.number(minutes, { style: "unit", unit: "minute", unitDisplay: "long" });
    return { title: undefined, body: t("composer.providerWait.silent", { provider, duration }) };
  });
  const unreadableContent = () =>
    props.agent?.provider === "opencode" &&
    currentChatError() === localizeSourceText(sourceText("error.provider.opencodeUnreadableContent"));
  const chatErrorTone = createMemo<"warning" | "danger">((previous) => {
    if (!currentChatError()) return previous ?? "danger";
    return unreadableContent() || currentChatErrorNotice() ? "warning" : "danger";
  });
  const [now, setNow] = createSignal(Date.now());
  const agentAccountId = () => props.agent?.providerAccountId ?? DEFAULT_PROVIDER_ACCOUNT_ID;
  const agentUsageLimit = (limit: AccountUsageLimit) =>
    limit.id === props.agent?.provider && (limit.accountId ?? DEFAULT_PROVIDER_ACCOUNT_ID) === agentAccountId();
  const usageExhausted = createMemo(() => {
    const provider = props.agent?.provider;
    if (!provider || !isKnownAgentProvider(provider)) return null;
    const spent = spentUsageWindow(props.accountUsage?.limits, provider, agentAccountId(), props.agent?.model, now());
    if (!spent) return null;
    const { slot, window, covers, onCredits } = spent;
    return {
      provider,
      resetsAt: window.resetsAt,
      covers,
      onCredits,
      key: JSON.stringify([slot, window.windowDurationMins, onCredits]),
    };
  });
  const usageNoticeAccount = () => {
    const status = props.agentStatus.providers?.find((provider) => provider.id === props.agent?.provider);
    const email = status?.accounts?.find((account) => account.id === agentAccountId())?.email ?? status?.email;
    return JSON.stringify([props.agent?.provider, agentAccountId(), email]);
  };
  const keyNotInPool = () => {
    const status = props.agentStatus.providers?.find((provider) => provider.id === props.agent?.provider);
    return paidOutsidePool(status?.accountPool).length > 0;
  };
  const usageNotice = () => {
    const spent = usageExhausted();
    return spent &&
      !signInRequired() &&
      spent.covers &&
      dismissedUsageLimits[usageNoticeAccount()]?.[currentChatConversationKey() ?? ""] !== spent.key
      ? spent
      : null;
  };
  createEffect(
    () => ({
      account: usageNoticeAccount(),
      spent: usageExhausted(),
      loaded: props.accountUsage?.limits.some(
        (limit) => agentUsageLimit(limit) && (limit.primary !== null || limit.secondary !== null),
      ),
    }),
    ({ account, spent, loaded }) => {
      if (loaded && !spent) {
        setDismissedUsageLimits((state) => {
          delete state[account];
        });
      }
    },
  );
  createEffect(
    () => usageExhausted()?.resetsAt ?? null,
    (resetsAt) => {
      if (resetsAt === null) return;
      const timer = window.setTimeout(() => setNow(Date.now()), Math.max(0, resetsAt * 1_000 - Date.now()));
      return () => window.clearTimeout(timer);
    },
  );
  const attachmentAccept = () => {
    const server = props.server;
    const local = server?.kind !== "remote";
    const capabilities = server?.compatibility?.capabilities ?? [];
    if (local || capabilities.includes(TEAM_ANY_FILE_ATTACHMENTS_CAPABILITY)) return undefined;
    return supportedAttachmentExtensions({
      eml: capabilities.includes(TEAM_EML_ATTACHMENTS_CAPABILITY),
      media: capabilities.includes(TEAM_MEDIA_ATTACHMENTS_CAPABILITY),
      zip: capabilities.includes(TEAM_ZIP_ATTACHMENTS_CAPABILITY),
      mp4: capabilities.includes(TEAM_MP4_ATTACHMENTS_CAPABILITY),
      svg: capabilities.includes(TEAM_SVG_ATTACHMENTS_CAPABILITY),
    })
      .map((extension) => `.${extension}`)
      .join(",");
  };
  const sendLabel = () => {
    if (editingDeliveryId()) return t("composer.send.saveQueued");
    if (voicePhase() === "recording") return t("composer.send.voice");
    return composerAnswersPrompt() ? t("composer.send.answer") : t("composer.send.message");
  };
  const sendKeyShortcuts = () =>
    voicePhase() === "recording" ? undefined : sendShortcutAriaKey(deviceSendShortcut(props.platform));
  const sendTitle = () =>
    voicePhase() === "recording"
      ? undefined
      : t(sendShortcutHintKey(deviceSendShortcut(props.platform), editingDeliveryId() ? "save" : "send"));
  const sendFromButton = () => {
    submitOrStartNewChat();
    if (!usesTouchLayout()) setComposerFocusRequest((current) => current + 1);
  };
  const SendControl = () => (
    <ComposerSendControl
      stop={Boolean(
        (props.activeTurnId || props.subagentTurnId) &&
          !editingDeliveryId() &&
          !composerHasContent() &&
          voicePhase() !== "recording",
      )}
      onStop={props.onStop}
      voice={sendVoice()}
      onVoice={toggleVoiceConversation}
      label={sendLabel()}
      keyShortcuts={sendKeyShortcuts()}
      title={sendTitle()}
      disabled={
        attachmentBusy() ||
        uploadFailed() ||
        submitting() ||
        !agentReady() ||
        Boolean(providerUpdateRequired()) ||
        threadVoiceBusy() ||
        voicePhase() === "preparing" ||
        voicePhase() === "requesting" ||
        voicePhase() === "transcribing"
      }
      busy={submitting()}
      onSend={sendFromButton}
    />
  );
  return (
    <Show
      when={!channel?.readOnly() && !viewOnlyAgent(props.agent?.id)}
      fallback={
        channel?.readOnly() ? (
          <p class="channel-preview-notice">{t("channel.conversation.archivedNotice")}</p>
        ) : (
          <ViewOnlyNote owner={agentProjectScope(props.agent?.id)?.ownerName ?? null} />
        )
      }
    >
      <ComposerBody />
      <Show when={editingScripts()} keyed>
        {(target) => (
          <ProjectScriptsDialog
            scope={target.scope}
            folder={target.folder}
            scripts={projectScriptsOf(serverOfScope(target.scope), target.folder)}
            onClose={() => setEditingScripts(null)}
          />
        )}
      </Show>
    </Show>
  );
  function SignInCard(card: { provider: AgentProviderId }) {
    return (
      <Show when={card.provider} keyed>
        {(provider) => (
          <ComposerSignInNotice
            provider={provider}
            onShown={() =>
              reportNotification({
                operation: "provider",
                source: "provider",
                cause_code: "authentication",
                severity: "warning",
                presentation: "banner",
                provider,
              })
            }
            signingIn={signInRequired()?.connectionState === "connecting"}
            onSignIn={(provider) => props.onSignInProvider?.(provider)}
            onSignInWithCode={props.onSignInWithCodeProvider}
          />
        )}
      </Show>
    );
  }
  function ComposerBody() {
    return (
      <div
        ref={(element) => (composerWrap = element)}
        class={["composer-wrap", { "conversation-covered": sideThreadOpen() }]}
        inert={sideThreadOpen()}
      >
        {channel ? <channel.AboveComposer /> : null}
        <Show when={speaking() && speakingAgent()}>
          {(agent) => (
            <SpeakingBar
              agent={agent()}
              caption={speaking()?.part ?? ""}
              levels={speaking()?.levels ?? []}
              onStop={stopSpokenReply}
            />
          )}
        </Show>
        <div class="composer-stack">
          <ComposerStackCard when={agentGoal.goal()}>
            {(goal) => (
              <ComposerGoalNotice
                goal={goal()}
                onStop={() => goalAction(agentGoal.stop(), t("chat.goal.stopFailed"))}
                onResume={() => goalAction(agentGoal.set(goal().text, goal().maxTurns), t("chat.goal.setFailed"))}
                onClear={() => goalAction(agentGoal.clear(), t("chat.goal.clearFailed"))}
              />
            )}
          </ComposerStackCard>
          <ComposerStackCard when={awaitingVisible() && awaitingReplies()}>
            {(items) => (
              <AwaitingReplies
                items={items()}
                title={channel ? t("chat.awaiting.subtasks") : undefined}
                onDismiss={dismissAwaitingReplies}
                onOpenAgent={openWaitingAgent}
                onSteer={
                  props.activeTurnId && !channel && steers() && !steerRefused() ? props.onSteerQueuedMessage : undefined
                }
                onStop={channel ? (channel.readOnly() ? undefined : channel.stopAwaitingReply) : stopAwaitingReply}
                stopDisplay={channel ? undefined : "icon"}
              />
            )}
          </ComposerStackCard>
          <ComposerStackCard when={waitsVisible() && props.onCancelWait && waitItems()}>
            {(items) => (
              <OpenWaits
                items={items()}
                onCancel={(waitId) => props.onCancelWait?.(waitId)}
                onShowRequest={
                  props.onOpenSearchMessage
                    ? (waitId) => {
                        const wait = props.waits?.find((entry) => entry.id === waitId);
                        if (wait) void props.onOpenSearchMessage?.(wait.requestMessageId);
                      }
                    : undefined
                }
              />
            )}
          </ComposerStackCard>
          <div
            class="agent-queue-slot"
            data-open={queueOpen() ? "true" : "false"}
            aria-hidden={queueOpen() ? undefined : "true"}
            inert={queueOpen() ? undefined : true}
          >
            <div class="agent-queue-slot-inner">
              <Show when={queuePanelVisible() ? queueOwner() : undefined} keyed>
                {(_owner) => (
                  <Loading>
                    <QueuePanel
                      deliveries={queueRows()}
                      hold={queueHoldWorker(props.queue?.hold) === props.agent?.id ? null : props.queue?.hold}
                      agents={props.agents}
                      skills={installedSkills()}
                      editingDeliveryId={editingDeliveryId()}
                      canSteer={Boolean(props.activeTurnId) && !steerRefused()}
                      onSteer={sendQueued()}
                      sendsNow={!steers()}
                      steerNextId={steerHold.highlightedId()}
                      routineRuns={props.queue?.deliveries.some(
                        (delivery) =>
                          delivery.sender.kind === "routine" &&
                          (delivery.status === "starting" || delivery.status === "running"),
                      )}
                      onRunAsTask={props.threads?.onRunQueuedMessage}
                      onCancel={props.onCancelQueuedMessage}
                      onEdit={editQueuedMessage}
                      onReorder={reorderPresentedQueue}
                    />
                  </Loading>
                )}
              </Show>
            </div>
          </div>
          <ComposerStackCard when={providerWaitNotice()}>
            {(notice) => <ComposerNotice title={notice().title} body={notice().body} />}
          </ComposerStackCard>
          <Show when={!props.runtime}>
            <MemberWorkNotice server={props.server} />
          </Show>
          <ConversationBrowserTabNotice />
          <ComposerStackCard when={textOnlyCustomModel()}>
            {(shown) => (
              <ComposerNotice
                body={t("composer.imageInput.body", { model: shown().model.name })}
                action={
                  <Button
                    variant="outline"
                    size="sm"
                    type="button"
                    loading={allowingImages()}
                    loadingLabel={t("composer.imageInput.pending")}
                    aria-label={t("composer.imageInput.label", { model: shown().model.name })}
                    onClick={() => void allowImages(shown().endpoint, shown().model)}
                  >
                    {t("composer.imageInput.action")}
                  </Button>
                }
              />
            )}
          </ComposerStackCard>
          <ComposerStackCard when={editingDeliveryId()}>
            {() => (
              <ComposerNotice
                body={t("composer.queueEdit.body")}
                action={
                  <Button
                    variant="ghost"
                    size="sm"
                    type="button"
                    disabled={submitting() || attachmentBusy()}
                    onClick={() => void cancelQueuedMessageEdit()}
                  >
                    {t("composer.queueEdit.cancel")}
                  </Button>
                }
              />
            )}
          </ComposerStackCard>
          <ComposerStackCard when={channel ? null : props.rewind?.undo()}>
            {(undo) => (
              <ComposerNotice
                tone="info"
                body={t("composer.rewind.undoBody", { count: undo().messageCount })}
                action={
                  <Button
                    variant="outline"
                    size="sm"
                    type="button"
                    loading={undoingRewind()}
                    loadingLabel={t("composer.rewind.undoPending")}
                    onClick={() => void undoRewind()}
                  >
                    {t("composer.rewind.undo")}
                  </Button>
                }
              />
            )}
          </ComposerStackCard>
          <ComposerStackCard when={feedbackFix()}>
            {(request) => (
              <ComposerNotice
                body={t("composer.feedbackFix.body", { number: String(request().fix.number) })}
                action={
                  <Button
                    variant="ghost"
                    size="sm"
                    type="button"
                    onClick={() => controller.cancelFeedbackFix(request().target)}
                  >
                    {t("composer.feedbackFix.cancel")}
                  </Button>
                }
              />
            )}
          </ComposerStackCard>
          <ComposerStackCard when={voiceLimitNotice()}>
            {() => (
              <ComposerNotice
                body={t("composer.voice.limitReached")}
                onDismiss={() => {
                  dismissVoiceLimitNotice();
                  setComposerFocusRequest((current) => current + 1);
                }}
              />
            )}
          </ComposerStackCard>
          <ComposerStackCard when={voiceLanguageNotice()}>
            {() => (
              <ComposerNotice
                tone="info"
                body={t("composer.voice.languageNotice", { size: format.fileSize(whisperModelBytes()) })}
                action={
                  <Button type="button" size="sm" onClick={() => void chooseOtherVoiceLanguage()}>
                    {t("composer.voice.languageNotice.action")}
                  </Button>
                }
                onDismiss={() => {
                  dismissVoiceLanguageNotice();
                  setComposerFocusRequest((current) => current + 1);
                }}
              />
            )}
          </ComposerStackCard>
          <ComposerStackCard when={replyTarget()}>
            {(message) => (
              <ComposerReplyPreview
                message={message()}
                agents={props.agents}
                skills={installedSkills()}
                disabled={voicePhase() === "transcribing"}
                onCancel={() => updateCurrentDraft({ replyToMessageId: null })}
              />
            )}
          </ComposerStackCard>
          <ComposerStackCard when={providerUpdateRequired()}>
            {(status) => (
              <ComposerUpdateNotice
                provider={status().id}
                onUpdate={
                  props.providerRuntimeStatuses?.[status().id]?.availableVersion ? props.onDownloadProvider : undefined
                }
                updating={
                  props.providerRuntimeStatuses?.[status().id]?.phase === "downloading" ||
                  props.providerRuntimeStatuses?.[status().id]?.phase === "finishing"
                }
              />
            )}
          </ComposerStackCard>
          <ComposerStackCard when={signInRequired()?.id}>
            {(shown) => <SignInCard provider={shown()} />}
          </ComposerStackCard>
          <ComposerStackCard when={usageNotice()}>
            {(spent) => (
              <ComposerUsageLimitNotice
                provider={spent().provider}
                resetsAt={spent().resetsAt}
                onCredits={spent().onCredits}
                keyNotInPool={keyNotInPool()}
                onDismiss={() => {
                  const account = usageNoticeAccount();
                  const chat = currentChatConversationKey() ?? "";
                  const window = spent().key;
                  setDismissedUsageLimits((state) => {
                    state[account] = { ...state[account], [chat]: window };
                  });
                  setComposerFocusRequest((current) => current + 1);
                }}
                onShown={() =>
                  reportNotification({
                    operation: "turn",
                    source: "provider",
                    cause_code: "usage_limit",
                    severity: spent().onCredits ? "warning" : "error",
                    presentation: "banner",
                    provider: spent().provider,
                  })
                }
              />
            )}
          </ComposerStackCard>
          <Show when={compaction()?.id} keyed>
            {(id) => (
              <ComposerCompactionNotice
                startedAt={compaction()?.startedAt ?? 0}
                expectedMs={compaction()?.expectedMs}
                status={compaction()?.status}
                reason={compaction()?.reason}
                onDone={() =>
                  setDismissedCompactions((current) => ({ ...current, [currentChatConversationKey() ?? ""]: id }))
                }
              />
            )}
          </Show>
          <ComposerStackCard
            when={
              currentChatError() &&
              currentChatError() !== providerUpdateRequired()?.message &&
              !errorInChat(currentChatError() ?? "")
                ? currentChatError()
                : null
            }
          >
            {(message) => (
              <ComposerErrorBanner
                message={message()}
                title={currentChatErrorRun() ?? undefined}
                tone={chatErrorTone()}
                reference={currentChatErrorReference()}
                onShown={() => reportErrorBanner(message(), "turn")}
                conversationKey={currentChatConversationKey()}
                onDismiss={() => {
                  dismissCurrentChatErrors();
                  setComposerFocusRequest((current) => current + 1);
                }}
                action={errorBannerAction()}
              />
            )}
          </ComposerStackCard>
        </div>
        <div
          ref={composerResize.ref}
          class="composer"
          data-compact={composerResize.expanded() ? undefined : ""}
          data-has-attachments={composerAttachmentRow() ? "" : undefined}
          onPointerDown={(event) => {
            if (!(event.target instanceof Element)) return;
            if (event.target.closest("button, .composer-editor-surface, .ui-action-menu, .image-lightbox")) return;
            event.preventDefault();
            setComposerFocusRequest((current) => current + 1);
          }}
        >
          <ComposerAttachmentRow
            attachments={rowDraftAttachments()}
            pending={currentPastePreviews()}
            uploads={uploadFiles()}
            onRemoveUpload={removeUpload}
            onRetryUpload={retryUpload}
            removeDisabled={voicePhase() === "transcribing" || savePending()}
            onRemove={(attachment) => removeAttachment(attachment.id)}
            macWindowControls={props.platform === "darwin"}
          />
          <div class="composer-input-label">
            <ComposerEditor
              agentId={props.agent?.id}
              agents={props.mentionAgents ?? props.agents}
              onMentionOpen={props.onMentionOpen}
              people={channel?.group?.mentionPeople()}
              everyoneMention={Boolean(channel) && (props.mentionAgents ?? props.agents).length > 1}
              skills={installedSkills()}
              skillsLoadFailed={installedSkillsLoadFailed()}
              slashCommands={slashCommands()}
              onSlashScreen={slash.openScreen}
              mcpServers={mcpServers()}
              attachments={currentDraft().attachments}
              value={currentDraft().text}
              disabled={submitting() || voicePhase() === "transcribing" || editorLocked() || savePending()}
              placeholder={
                !agentReady()
                  ? props.agentsConnecting
                    ? t("common.connecting")
                    : props.runtime
                      ? props.server?.state !== "online"
                        ? t("composer.placeholder.connectHost")
                        : props.loaded
                          ? t("composer.placeholder.hostSetup")
                          : messageLabel()
                      : t("composer.placeholder.cliSetup")
                  : replyTarget()
                    ? t("composer.placeholder.reply")
                    : composerAnswersPrompt()
                      ? t("composer.placeholder.answer")
                      : messageLabel()
              }
              ariaLabel={channel ? t("channel.composer.label") : messageLabel()}
              focusRequest={composerFocusRequest()}
              skillPickerRequest={skillPickerRequest()}
              quoteRequest={quoteRequest()}
              onOpenQuote={openQuote}
              browserTabs={taggableBrowserTabs()}
              threads={taggableThreads()}
              onSearchThreads={props.onSearchThreads}
              onOpenTag={openTaggedReference}
              onValueChange={(text) => {
                updateCurrentDraft({ text });
                updateTeamTyping(text);
              }}
              onSubmit={submitOrStartNewChat}
              onHistory={editingDeliveryId() ? undefined : promptHistory.navigate}
              onStash={editingDeliveryId() ? undefined : stashDraft}
              stashShortcut={stashShortcut()}
              onSteer={steerOnTab()}
              onSteerQueued={steers() ? steerHold.steerNext() : sendNextQueuedNow()}
              sendShortcut={deviceSendShortcut(props.platform)}
              dictation={{ text: voiceLiveText(), final: voicePhase() === "transcribing" }}
              onPasteFiles={(files, selection, text) => pasteFiles(files, selection, undefined, text)}
              onCopyAttachments={(clipboard, text, attachments, remaining) => {
                const copied = copyComposerSelection(clipboard, text, attachments, props.runtime?.previewAttachment);
                if (remaining !== undefined) releaseCutAttachments(attachments, remaining, copied);
              }}
              onPasteAttachments={(clipboard, selection) => {
                const copy = readComposerCopy(clipboard);
                return copy ? pasteFiles(copy.files, selection, copy) : undefined;
              }}
              onOpenAttachment={(attachment) =>
                canPreviewAttachment(attachment)
                  ? void previewAttachment(attachment)
                  : attachmentAction(attachment, "open")
              }
            />
          </div>
          <div class="composer-toolbar">
            <Input
              ref={setAttachmentPickerElement}
              type="file"
              accept={attachmentAccept()}
              multiple
              hidden
              tabindex={-1}
              data-codebot-attachment-picker={props.runtime ? undefined : "true"}
              onChange={(event) => {
                if (props.runtime?.importFiles)
                  void props.runtime.importFiles(Array.from(event.currentTarget.files ?? []));
              }}
            />
            <ComposerAddMenu
              open={showComposerActions()}
              onOpenChange={setShowComposerActions}
              disabled={
                attachmentBusy() || submitting() || voicePhase() === "transcribing" || !agentReady() || savePending()
              }
              attachDisabled={attachmentBusy()}
              onAttach={openAttachmentPicker}
              onPickSkill={pickSkill()}
              onTeach={teachTask()}
              onSideQuestion={askSideQuestion()}
              onVoice={openVoiceConversation()}
              newChat={newChatMenuItem()}
              onBringAgent={channel?.bringAgent?.()}
            />
            <div class="composer-primary-actions">
              <Show when={planOn() ? planChat() : undefined}>
                {(chat) => (
                  <Button
                    variant="secondary"
                    size="sm"
                    type="button"
                    class="composer-plan-chip"
                    title={t("claudeCode.planMode.on")}
                    aria-label={t("claudeCode.planMode.turnOff")}
                    onClick={() => setPlanMode(chat().serverId, chat().agentId, false)}
                  >
                    {t("claudeCode.planMode.label")}
                    <X aria-hidden="true" />
                  </Button>
                )}
              </Show>
              <Show when={stashShortcut() && promptStash().length > 0 && !editingDeliveryId()}>
                <Button
                  variant="ghost"
                  size="sm"
                  type="button"
                  class="composer-stash-button"
                  title={t("composer.stash.restoreHint")}
                  onClick={restoreStashedDraft}
                >
                  {t("composer.stash.restore", { count: promptStash().length })}
                </Button>
              </Show>
              <Show when={contextUsageView(context())}>
                {(usage) => (
                  <ContextUsageMeter
                    newChat={newChat()}
                    clearScreen={clearScreen.canClear() ? clearScreen.clear : undefined}
                    compact={props.onCompactAgentContext}
                    compactBlocked={props.activeTurnId ? t("composer.context.compactWaitTurn") : undefined}
                    changeLimit={props.onChangeContextLimit}
                    usage={usage()}
                  />
                )}
              </Show>
              <Show when={attachmentBusy() && props.runtime?.cancelImportFiles} keyed>
                {(cancelImportFiles) => (
                  <Button variant="ghost" type="button" onClick={() => void cancelImportFiles()}>
                    {t("composer.upload.cancel")}
                  </Button>
                )}
              </Show>
              <Show when={voiceAvailable()} fallback={<SendControl />}>
                <ComposerVoiceControls
                  phase={voicePhase()}
                  levels={voiceLevels()}
                  elapsedSeconds={voiceElapsedSeconds()}
                  modelProgress={voiceModelProgress()}
                  blocked={!(props.agent || channel) || !agentReady() || threadVoiceBusy()}
                  onStart={() => void startVoiceRecording()}
                  onCancel={cancelVoiceRecording}
                  onFinish={stopVoiceRecording}
                  onSend={sendFromButton}
                  send={<SendControl />}
                />
              </Show>
            </div>
          </div>
        </div>
      </div>
    );
  }
}

function openWaitItems(waits: readonly AgentWait[], queue: QueueSnapshot | undefined): OpenWaitItem[] {
  const pending = new Set(
    queue?.deliveries
      .filter(
        (delivery) => delivery.status === "queued" || delivery.status === "starting" || delivery.status === "running",
      )
      .map((delivery) => delivery.id),
  );
  return waits.map((wait) => ({
    id: wait.id,
    note: wait.note,
    request: wait.requestText,
    openedAt: wait.createdAt,
    state: wait.wakeDeliveryId && pending.has(wait.wakeDeliveryId) ? "resuming" : wait.wokenAt ? "woken" : "waiting",
  }));
}

const QueuePanel = lazy(() =>
  import("@codebot/ui/features/conversation/QueuePanel").then((module) => ({ default: module.QueuePanel })),
);

function whisperModelBytes(): number {
  return (
    VOICE_MODELS.flatMap((model) => (model.kind === "local" && model.id === "whisper-turbo" ? [model.bytes] : []))[0] ??
    0
  );
}

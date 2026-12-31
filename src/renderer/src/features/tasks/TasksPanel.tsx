import { type AgentApproval, LOCAL_SERVER_ID } from "@codebot/contracts/ipc";
import { currentText } from "@codebot/ui/text";
import { appendVoiceTranscript } from "@codebot/ui/voice-recording";
import { createEffect, createSignal, onCleanup } from "solid-js";
import { actionToast } from "../../action-toast";
import { appPort } from "../../app-port";
import { useNavigation } from "../../navigation";
import { usePlatform } from "../../platform";
import { deviceSendShortcut } from "../../send-shortcut-preference";
import { useTurns } from "../../turns";
import { useAgentTasks } from "../agent-tasks/agent-tasks-context";
import { useAgentThreads } from "../agent-threads/agent-threads-context";
import { remoteAgentError } from "../agents/agent-error-text";
import { attentionKey } from "../agents/agent-runtime-snapshot";
import { useAgents } from "../agents/agents-context";
import { createAttachmentDownloads } from "../conversation/attachment-downloads";
import { EMPTY_DRAFT } from "../conversation/composer-draft";
import { useConversationController } from "../conversation/conversation-controller-context";
import { composerDraftKey } from "../conversation/conversation-keys";
import type { ComposerDraft } from "../conversation/conversation-types";
import { createVoiceStore, VOICE_LEVEL_COUNT, type VoiceStoreDeps } from "../conversation/stores/voice-store";
import { createServerResponseStyle } from "../servers/server-personality";
import { useServers } from "../servers/servers-context";
import { TasksView, type TasksVoiceAdapter, type TasksVoiceControls } from "./TasksView";
import { desktopTasksSource } from "./tasks-port";

const VOICE_TARGET_AGENT_ID = "tasks";

interface TasksPanelProps {
  serverId: string;
  hostName: string;
  onBack?: (() => void) | undefined;
}

export function TasksPanel(props: TasksPanelProps) {
  const { agentsForNewWork, modelOptions } = useAgents();
  const { approvals, pendingPrompts, respondToApprovalRequest } = useTurns();
  const threads = useAgentTasks();
  const { taskDrafts } = useConversationController();
  const tabs = useAgentThreads();
  const { selectAgent } = useNavigation();
  const platform = usePlatform();
  const { servers } = useServers();
  const responseStyle = createServerResponseStyle(
    () => servers().find((server) => server.id === props.serverId),
    window.codebot.hostAdmin,
  );

  const attachmentFiles = createAttachmentDownloads({
    serverId: () => props.serverId,
    calls: () => ({
      open: (input) => window.codebot.agent.openAttachment(input, props.serverId),
      stop: (attachmentId) => window.codebot.agent.stopAttachmentDownload(attachmentId, props.serverId),
      subscribe: window.codebot.agent.onAttachmentDownload,
    }),
    target: () => undefined,
    onError: (error) => {
      const { t, errorMessage } = currentText();
      actionToast.error(errorMessage(error, t("attachment.error.open")));
    },
  });

  const respondApproval = (approval: AgentApproval, decision: "accept" | "decline") =>
    respondToApprovalRequest(approval.agentId, approval.requestId, decision, {
      onError: (error) => {
        const { t, errorMessage } = currentText();
        actionToast.error(errorMessage(error, t("app.errorStatus.approval")));
      },
    });

  return (
    <TasksView
      {...props}
      drafts={taskDrafts}
      source={desktopTasksSource()}
      failureText={props.serverId === LOCAL_SERVER_ID ? undefined : remoteAgentError}
      agents={agentsForNewWork()}
      modelOptions={modelOptions()}
      voice={createTasksVoice}
      onOpenLink={(url) => void appPort().openUrl(url)}
      onAttachmentAction={attachmentFiles.open}
      downloads={attachmentFiles.downloads}
      files={{
        accepted: threads.filesAccepted,
        import: (data, serverId) => window.codebot.agent.importAttachmentData(data, serverId),
        discard: (id, serverId) => window.codebot.agent.discardDraftAttachment(id, serverId),
      }}
      approvals={approvals()}
      waitsForAnswer={(task) => pendingPrompts()[attentionKey(task.agentId, task.threadId)] !== undefined}
      onOpenInChat={(task) => {
        tabs.open(task.agentId, task.id);
        selectAgent(task.agentId);
      }}
      sendShortcut={deviceSendShortcut(platform.appInfo()?.platform)}
      responseStyle={responseStyle()}
      onRead={(input, messageId) => threads.markTaskRead(input.agentId, input.taskId, messageId)}
      onRespondApproval={respondApproval}
    />
  );
}

function createTasksVoice(controls: TasksVoiceControls): TasksVoiceAdapter {
  const [phase, setPhase] = createSignal<ReturnType<VoiceStoreDeps["voicePhase"]>>("idle");
  const [taskId, setTaskId] = createSignal<string | undefined>();
  const [levels, setLevels] = createSignal<number[]>(Array.from({ length: VOICE_LEVEL_COUNT }, () => 0));
  const [elapsedSeconds, setElapsedSeconds] = createSignal(0);
  const [liveText, setLiveText] = createSignal("");
  const [modelProgress, setModelProgress] = createSignal<number | null>(null);
  let mounted = true;
  let recordingServer: string | undefined;
  const voiceServer = () => recordingServer ?? controls.serverId();
  const target = () => ({ agentId: VOICE_TARGET_AGENT_ID, serverId: voiceServer() });
  const key = () => composerDraftKey(target());
  const draft = (): ComposerDraft => ({ ...EMPTY_DRAFT, text: controls.draft(voiceServer()) });
  const resources: VoiceStoreDeps["resources"] = {
    voiceSubmitRequest: undefined,
    voiceDisposed: false,
    voiceRequestGeneration: 0,
    voiceRecorder: undefined,
    voiceStream: undefined,
    voiceRecordingTimer: undefined,
    voiceElapsedTimer: undefined,
    voiceChunks: [],
    voiceLiveRequest: undefined,
    voiceCloudStream: undefined,
    voiceMeterStop: undefined,
    voiceAgentId: undefined,
    voiceServerId: undefined,
    voiceThreadSend: false,
  };
  const showError = (message: string | null) => {
    if (message) controls.showError(message);
  };
  const store = createVoiceStore({
    props: {
      agent: { id: VOICE_TARGET_AGENT_ID },
      get server() {
        return { id: voiceServer() };
      },
    },
    resources,
    voicePhase: phase,
    setVoicePhase: setPhase,
    setVoiceModelProgress: setModelProgress,
    voiceElapsedSeconds: elapsedSeconds,
    setVoiceElapsedSeconds: setElapsedSeconds,
    setVoiceLiveTranscript: (transcript) => setLiveText(transcript?.text ?? ""),
    voiceThreadKey: taskId,
    setVoiceThreadKey: setTaskId,
    setVoiceLevels: setLevels,
    drafts: () => ({ [key()]: draft() }),
    setDrafts: (update) => controls.setDraft(voiceServer(), update({ [key()]: draft() })[key()]?.text ?? ""),
    setConversationErrors: (update) => showError(update({})[key()] ?? null),
    setComposerError: showError,
    setComposerFocusRequest: () => controls.focus(),
    clearConversationError: () => {},
    setConversationError: (_target, message) => showError(message),
    viewIsMounted: () => mounted,
    draftIsOpen: (recorded) => recorded.serverId === voiceServer(),
    hooks: {
      saveEdit: async () => false,
      submit: async (override) =>
        voiceServer() === controls.serverId() && controls.start(override?.text ?? controls.draft(voiceServer())),
      restoreTranscript: ({ serverId }, transcript) =>
        controls.setDraft(serverId, appendVoiceTranscript(controls.draft(serverId), transcript)),
    },
    afterClose: {
      keepTranscript: ({ serverId }, openTaskId, transcript) => {
        if (openTaskId === undefined)
          controls.setDraft(serverId, appendVoiceTranscript(controls.draft(serverId), transcript));
        else controls.appendTaskTranscript(serverId, openTaskId, transcript);
      },
      reportError: (message) => actionToast.error(message),
    },
    thread: {
      openDraftKey: () => (taskId() === undefined ? undefined : (controls.openTaskId() ?? undefined)),
      appendTranscript: (id, text) => controls.appendTaskTranscript(voiceServer(), id, text),
      send: controls.sendTask,
      reportError: (message) => actionToast.error(message),
      reportLimit: () => actionToast.warning(currentText().t("composer.voice.limitReached")),
    },
  });
  function startRecording(id?: string): void {
    if (phase() !== "idle") return;
    recordingServer = controls.serverId();
    void store.startVoiceRecording(id);
  }
  createEffect(
    () => ({ open: controls.openTaskId(), owner: taskId(), recording: phase() === "recording" }),
    ({ open, owner, recording }) => {
      if (recording && owner !== undefined && owner !== open) store.stopVoiceRecording();
    },
  );

  onCleanup(() => {
    mounted = false;
    resources.voiceDisposed = true;
    if (resources.voiceRecordingTimer) clearTimeout(resources.voiceRecordingTimer);
    if (resources.voiceElapsedTimer) clearInterval(resources.voiceElapsedTimer);
    if (resources.voiceRecorder?.state === "recording") resources.voiceRecorder.stop();
    for (const track of resources.voiceStream?.getTracks() ?? []) track.stop();
    resources.voiceMeterStop?.();
    if (!resources.voiceRecorder) store.cancelCloudStream();
  });

  return {
    get phase() {
      return phase();
    },
    get levels() {
      return levels();
    },
    get elapsedSeconds() {
      return elapsedSeconds();
    },
    get liveText() {
      return liveText();
    },
    get modelProgress() {
      return modelProgress();
    },
    get taskId() {
      return taskId();
    },
    onStart: () => startRecording(),
    startTask: startRecording,
    sendTask: store.stopVoiceRecordingAndSend,
    onCancel: store.cancelVoiceRecording,
    onFinish: store.stopVoiceRecording,
    submit() {
      if (phase() !== "recording") return;
      resources.voiceSubmitRequest = { ...target(), draft: draft(), queuedEdit: undefined };
      store.stopVoiceRecording();
    },
  };
}

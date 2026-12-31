import {
  DEFAULT_VOICE_MODEL_ID,
  VOICE_AUDIO_LIMITS,
  VOICE_MODELS,
  VOICE_STREAM_LIMITS,
  type VoiceModelId,
  type VoiceServerSettings,
} from "@codebot/contracts/ipc";
import { VOICE_LIMIT_WARNING_SECONDS } from "@codebot/ui/features/conversation/VoiceRecordingMorph";
import { currentText } from "@codebot/ui/text";
import {
  appendVoiceTranscript,
  encodePcm16,
  recordingToSamples,
  recordingToWav,
  startVoiceMeter as startLevelMeter,
} from "@codebot/ui/voice-recording";
import { onCleanup } from "solid-js";
import { desktopAnalytics } from "../../../analytics";
import { unlockCompletionSound } from "../../../completion-sound";
import { playVoiceLimitStop, playVoiceLimitWarning } from "../../../voice-limit-sound";
import { forgetDictatedMessage, noteDictatedMessage, stopSpokenReply } from "../../speech/speech-replies";
import { EMPTY_DRAFT } from "../composer-draft";
import { composerDraftKey } from "../conversation-keys";
import { conversationRuntime } from "../conversation-runtime";
import type { ComposerDraft, ConversationProps, ConversationTarget, VoiceLiveTranscript } from "../conversation-types";
import { keepRecording, offerRecordingInToast, offerTranscriptCopy, type RecordingOffer } from "../kept-recordings";
import { type MicrophoneWatch, openMicrophone, watchMicrophone } from "../microphone";
import { markVoiceInUse } from "../voice-in-use";
import { voiceCaptureError, voiceTranscriptionError } from "../voice-status";
import { conversationOwnerId } from "./composer-store";

const LIVE_TRANSCRIPT_INTERVAL_MS = 1_000;
const STREAM_INTERVAL_MS = 250;
const SILENCE_WARNING_MS = 5_000;
const KEEP_WITHOUT_SPEECH_SECONDS = 10;
const RESEND_STEP_WAIT_MS = 1_500;
const RESEND_QUIET_MS = 2_500;
const RESEND_FINISH_WAIT_MS = 12_000;

class NoSpeechError extends Error {}

interface FinishedRecording {
  target: ConversationTarget;
  threadKey: string | undefined;
  durationSeconds: number;
  offerLanguageChoice: boolean;
}

function voiceRoute(modelId: VoiceModelId, server: VoiceServerSettings | null) {
  const model = VOICE_MODELS.find((candidate) => candidate.id === modelId);
  const own = server?.routes.dictation === true;
  return {
    own,
    livePreview: !own && (model?.livePreview ?? true),
    streamed: !own && model?.kind === "cloud" && model.provider === "elevenlabs",
  };
}

export { VOICE_LEVEL_COUNT } from "@codebot/ui/voice-recording";

export interface VoiceCloudStream {
  streamId: string;
  sentSamples: number;
  stopTranscript: () => void;
}

interface VoiceSubmitHooks {
  saveEdit: (
    draftOverride?: ComposerDraft,
    target?: ConversationTarget & { deliveryId: string; originalAttachmentIds: string[] },
    submittedSnapshot?: ComposerDraft,
  ) => Promise<boolean>;
  submit: (
    draftOverride?: ComposerDraft,
    targetOverride?: ConversationTarget,
    submittedSnapshot?: ComposerDraft,
  ) => Promise<boolean>;
  restoreTranscript: (target: ConversationTarget, transcript: string) => void;
}

type VoiceStoreProps = Pick<ConversationProps, "runtime"> & {
  agent: Pick<NonNullable<ConversationProps["agent"]>, "id"> | undefined;
  channel?: Pick<NonNullable<ConversationProps["channel"]>, "id"> | undefined;
  server: Pick<NonNullable<ConversationProps["server"]>, "id"> | undefined;
};

export interface VoiceStoreDeps {
  props: VoiceStoreProps;
  resources: {
    voiceSubmitRequest:
      | undefined
      | {
          agentId: string;
          serverId: string;
          draft: ComposerDraft;
          queuedEdit: { deliveryId: string; originalAttachmentIds: string[] } | undefined;
        };
    voiceDisposed: boolean;
    voiceRequestGeneration: number;
    voiceRecorder: Pick<MediaRecorder, "state" | "stop"> | undefined;
    voiceStream: { getTracks(): Array<Pick<MediaStreamTrack, "stop">> } | undefined;
    voiceRecordingTimer: ReturnType<typeof setTimeout> | undefined;
    voiceElapsedTimer: ReturnType<typeof setInterval> | undefined;
    voiceChunks: Blob[];
    voiceLiveRequest: Promise<void> | undefined;
    voiceCloudStream: VoiceCloudStream | undefined;
    voiceMeterStop: (() => void) | undefined;
    voiceAgentId: string | undefined;
    voiceServerId: string | undefined;
    voiceThreadSend: boolean;
  };
  voicePhase: () => "idle" | "preparing" | "requesting" | "recording" | "transcribing";
  setVoicePhase: (phase: "idle" | "preparing" | "requesting" | "recording" | "transcribing") => void;
  setVoiceModelProgress: (progress: number | null) => void;
  voiceElapsedSeconds: () => number;
  setVoiceElapsedSeconds: (seconds: number) => void;
  setVoiceLiveTranscript: (transcript: VoiceLiveTranscript | null) => void;
  voiceThreadKey: () => string | undefined;
  setVoiceThreadKey: (key: string | undefined) => void;
  setVoiceLevels: (levels: number[]) => void;
  drafts: () => Record<string, ComposerDraft>;
  setDrafts: (update: (current: Record<string, ComposerDraft>) => Record<string, ComposerDraft>) => void;
  setConversationErrors: (update: (current: Record<string, string>) => Record<string, string>) => void;
  setComposerError: (error: string | null, targetOverride?: ConversationTarget) => void;
  setComposerFocusRequest: (update: (current: number) => number) => void;
  clearConversationError: (target: ConversationTarget) => void;
  setConversationError: (target: ConversationTarget, message: string) => void;
  viewIsMounted: () => boolean;
  setVoiceLimitReached?: (target: ConversationTarget, reached: boolean) => void;
  offerVoiceLanguageChoice?: (target: ConversationTarget) => void;
  offerRecording?: (offer: RecordingOffer) => (() => void) | undefined;
  draftIsOpen?: (target: ConversationTarget) => boolean;
  hooks: VoiceSubmitHooks;
  thread?: VoiceThreadHooks;
  afterClose?: VoiceAfterCloseHooks;
}

interface VoiceAfterCloseHooks {
  keepTranscript: (target: ConversationTarget, threadKey: string | undefined, text: string) => void;
  reportError: (message: string) => void;
}

interface VoiceThreadHooks {
  openDraftKey: () => string | undefined;
  besideDraftKey?: () => string | undefined;
  appendTranscript: (key: string, text: string) => void;
  send: (key: string) => Promise<void>;
  reportError: (message: string) => void;
  reportLimit: () => void;
}

export function createVoiceStore(deps: VoiceStoreDeps) {
  const { resources } = deps;
  let preparingModelId: VoiceModelId | null = null;
  let stoppedAtLimit = false;
  let usesDefaultParakeet = false;
  let watch: MicrophoneWatch | undefined;
  let endUse: (() => void) | undefined;

  function setPhase(phase: ReturnType<VoiceStoreDeps["voicePhase"]>): void {
    if (phase === "idle") {
      endUse?.();
      endUse = undefined;
    } else endUse ??= markVoiceInUse();
    deps.setVoicePhase(phase);
  }

  async function startVoiceRecording(threadKey?: string): Promise<void> {
    const agentId = conversationOwnerId(deps.props);
    const serverId = deps.props.server?.id ?? "local";
    if (!agentId || deps.voicePhase() !== "idle") return;
    deps.setVoiceThreadKey(threadKey);
    stopSpokenReply();
    unlockCompletionSound();
    const target = { agentId, serverId };
    const destination = { ...target, threadKey };
    const fail = (message: string) =>
      threadKey === undefined ? deps.setConversationError(target, message) : deps.thread?.reportError(message);
    const stillOpen = () =>
      deps.viewIsMounted() &&
      (deps.thread?.openDraftKey() === threadKey ||
        (threadKey !== undefined && deps.thread?.besideDraftKey?.() === threadKey));
    if (threadKey === undefined) {
      deps.setVoiceLimitReached?.(target, false);
      deps.clearConversationError(target);
      deps.setComposerError(null);
    }
    resources.voiceSubmitRequest = undefined;
    const generation = ++resources.voiceRequestGeneration;
    setPhase("preparing");
    deps.setVoiceModelProgress(null);
    let stream: MediaStream | undefined;
    let cloud: VoiceCloudStream | undefined;
    try {
      const voice = conversationRuntime(deps.props).voice;
      let livePreview = true;
      let streamed = false;
      const [, modelStatus] = await Promise.all([
        Promise.all([voice.getSettings(), voice.getServer()]).then(([settings, server]) => {
          preparingModelId = settings.modelId;
          const route = voiceRoute(settings.modelId, server);
          livePreview = route.livePreview;
          usesDefaultParakeet = !route.own && !settings.saved && settings.modelId === DEFAULT_VOICE_MODEL_ID;
          streamed = route.streamed;
        }),
        voice.prepareModel(),
      ]);
      if (resources.voiceDisposed || resources.voiceRequestGeneration !== generation) return;
      if (modelStatus.phase !== "ready") {
        setPhase("idle");
        deps.setVoiceModelProgress(null);
        fail(currentText().errorMessage(modelStatus.message, currentText().t("composer.voice.prepareFailed")));
        return;
      }
      if (!stillOpen()) {
        setPhase("idle");
        deps.setVoiceModelProgress(null);
        return;
      }
      setPhase("requesting");
      deps.setVoiceModelProgress(null);
      stream = await openMicrophone();
      if (resources.voiceDisposed || !stillOpen() || resources.voiceRequestGeneration !== generation) {
        for (const track of stream.getTracks()) track.stop();
        if (!resources.voiceDisposed && resources.voiceRequestGeneration === generation) setPhase("idle");
        return;
      }
      cloud = streamed ? await openCloudStream(destination, fail, stillOpen, generation) : undefined;
      if (streamed && !cloud) {
        for (const track of stream.getTracks()) track.stop();
        return;
      }
      const recorder = new MediaRecorder(stream);
      resources.voiceStream = stream;
      resources.voiceRecorder = recorder;
      resources.voiceAgentId = agentId;
      resources.voiceServerId = serverId;
      resources.voiceThreadSend = false;
      resources.voiceChunks = [];
      deps.setVoiceLiveTranscript(null);
      recorder.addEventListener("dataavailable", (event) => {
        if (event.data.size === 0 || resources.voiceRecorder !== recorder) return;
        resources.voiceChunks.push(event.data);
        if (livePreview && recorder.state === "recording" && !resources.voiceLiveRequest && !watch?.quiet()) {
          const request = cloud ? streamNewAudio(recorder, cloud) : refreshLiveTranscript(recorder, destination);
          resources.voiceLiveRequest = request.finally(() => {
            resources.voiceLiveRequest = undefined;
          });
        }
      });
      recorder.addEventListener("stop", () => {
        if (resources.voiceRecorder === recorder) void finishVoiceRecording(recorder.mimeType);
      });
      recorder.start(cloud ? STREAM_INTERVAL_MS : LIVE_TRANSCRIPT_INTERVAL_MS);
      startVoiceMeter(stream);
      watch = watchMicrophone(stream, { warnAfterMs: SILENCE_WARNING_MS });
      startVoiceElapsedTimer();
      setPhase("recording");
      resources.voiceRecordingTimer = setTimeout(stopVoiceRecordingAtLimit, VOICE_AUDIO_LIMITS.maximumSeconds * 1_000);
    } catch (error) {
      if (stream) {
        for (const track of stream.getTracks()) track.stop();
        if (resources.voiceStream === stream) {
          resources.voiceStream = undefined;
          resources.voiceRecorder = undefined;
        }
      }
      if (cloud && resources.voiceCloudStream === cloud) cancelCloudStream();
      if (resources.voiceRequestGeneration === generation) setPhase("idle");
      fail(voiceCaptureError(error));
    }
  }

  async function openCloudStream(
    destination: Omit<VoiceLiveTranscript, "text">,
    fail: (message: string) => void,
    stillOpen: () => boolean,
    generation: number,
  ): Promise<VoiceCloudStream | undefined> {
    const voice = conversationRuntime(deps.props).voice;
    let streamId: string;
    try {
      ({ streamId } = await voice.startStream());
    } catch (error) {
      if (resources.voiceRequestGeneration === generation) setPhase("idle");
      fail(voiceTranscriptionError(error));
      return undefined;
    }
    if (resources.voiceDisposed || !stillOpen() || resources.voiceRequestGeneration !== generation) {
      void voice.cancelStream({ streamId }).catch(() => {});
      if (!resources.voiceDisposed && resources.voiceRequestGeneration === generation) setPhase("idle");
      return undefined;
    }
    const stopTranscript = voice.onStreamTranscript((event) => {
      if (event.streamId === streamId && !resources.voiceDisposed)
        deps.setVoiceLiveTranscript({ ...destination, text: event.text.trim() });
    });
    const cloud = { streamId, sentSamples: 0, stopTranscript };
    resources.voiceCloudStream = cloud;
    return cloud;
  }

  async function sendCloudAudio(cloud: VoiceCloudStream, samples: Float32Array): Promise<void> {
    const pcm = encodePcm16(samples.subarray(cloud.sentSamples));
    cloud.sentSamples = Math.max(cloud.sentSamples, samples.length);
    const voice = conversationRuntime(deps.props).voice;
    for (let offset = 0; offset < pcm.byteLength; offset += VOICE_STREAM_LIMITS.maximumChunkBytes)
      await voice.appendStream({
        streamId: cloud.streamId,
        pcm: pcm.slice(offset, offset + VOICE_STREAM_LIMITS.maximumChunkBytes),
      });
  }

  async function streamNewAudio(recorder: MediaRecorder, cloud: VoiceCloudStream): Promise<void> {
    let samples: Float32Array;
    try {
      samples = await recordingToSamples(new Blob(resources.voiceChunks, { type: recorder.mimeType }));
    } catch {
      return;
    }
    try {
      await sendCloudAudio(cloud, samples);
    } catch {
      if (resources.voiceRecorder === recorder) stopVoiceRecording();
    }
  }

  function cancelCloudStream(): void {
    const cloud = resources.voiceCloudStream;
    if (!cloud) return;
    resources.voiceCloudStream = undefined;
    cloud.stopTranscript();
    void conversationRuntime(deps.props)
      .voice.cancelStream({ streamId: cloud.streamId })
      .catch(() => {});
  }

  const removeVoiceModelListener = conversationRuntime(deps.props).voice.onModelStatus((status) => {
    if (deps.voicePhase() !== "preparing" || status.modelId !== preparingModelId || status.phase !== "downloading")
      return;
    deps.setVoiceModelProgress(status.progress);
  });
  onCleanup(removeVoiceModelListener);
  onCleanup(() => endUse?.());

  function stopVoiceRecording(): void {
    if (deps.voicePhase() !== "recording" || !resources.voiceRecorder) return;
    setPhase("transcribing");
    stopVoiceElapsedTimer();
    if (resources.voiceRecordingTimer) clearTimeout(resources.voiceRecordingTimer);
    resources.voiceRecordingTimer = undefined;
    resources.voiceRecorder.stop();
    stopVoiceStream();
  }

  function stopVoiceRecordingAndSend(): void {
    if (deps.voicePhase() !== "recording" || deps.voiceThreadKey() === undefined) return;
    resources.voiceThreadSend = true;
    stopVoiceRecording();
  }

  function stopVoiceRecordingAtLimit(): void {
    if (deps.voicePhase() !== "recording" || !resources.voiceRecorder) return;
    playVoiceLimitStop();
    stoppedAtLimit = true;
    stopVoiceRecording();
  }

  function cancelVoiceRecording(): void {
    const recorder = resources.voiceRecorder;
    if (deps.voicePhase() !== "recording" || !recorder) return;
    stopVoiceElapsedTimer();
    if (resources.voiceRecordingTimer) clearTimeout(resources.voiceRecordingTimer);
    resources.voiceRecordingTimer = undefined;
    resources.voiceRecorder = undefined;
    resources.voiceAgentId = undefined;
    resources.voiceServerId = undefined;
    resources.voiceThreadSend = false;
    resources.voiceChunks = [];
    resources.voiceSubmitRequest = undefined;
    recorder.stop();
    stopVoiceStream();
    watch = undefined;
    cancelCloudStream();
    deps.setVoiceLiveTranscript(null);
    setPhase("idle");
  }

  function startVoiceMeter(stream: MediaStream): void {
    resources.voiceMeterStop?.();
    const stop = startLevelMeter(stream, deps.setVoiceLevels);
    if (!stop) return;
    resources.voiceMeterStop = () => {
      stop();
      resources.voiceMeterStop = undefined;
    };
  }

  async function refreshLiveTranscript(
    recorder: MediaRecorder,
    destination: Omit<VoiceLiveTranscript, "text">,
  ): Promise<void> {
    try {
      const audio = await recordingToWav(new Blob(resources.voiceChunks, { type: recorder.mimeType }));
      const result = await conversationRuntime(deps.props).voice.transcribe({ audio });
      if (resources.voiceRecorder === recorder && !resources.voiceDisposed)
        deps.setVoiceLiveTranscript({ ...destination, text: result.text.trim() });
    } catch {}
  }

  async function finishVoiceRecording(mimeType: string): Promise<void> {
    const targetAgentId = resources.voiceAgentId;
    const targetServerId = resources.voiceServerId;
    const threadKey = deps.voiceThreadKey();
    const sendThread = resources.voiceThreadSend;
    const chunks = resources.voiceChunks;
    const submitRequest = resources.voiceSubmitRequest;
    const atLimit = stoppedAtLimit;
    stoppedAtLimit = false;
    const offerLanguageChoice = usesDefaultParakeet;
    usesDefaultParakeet = false;
    const cloud = resources.voiceCloudStream;
    resources.voiceCloudStream = undefined;
    resources.voiceRecorder = undefined;
    resources.voiceAgentId = undefined;
    resources.voiceServerId = undefined;
    resources.voiceThreadSend = false;
    resources.voiceChunks = [];
    resources.voiceSubmitRequest = undefined;
    stopVoiceElapsedTimer();
    if (resources.voiceRecordingTimer) clearTimeout(resources.voiceRecordingTimer);
    resources.voiceRecordingTimer = undefined;
    stopVoiceStream();
    const heard = watch;
    watch = undefined;
    if (!targetAgentId || !targetServerId || (resources.voiceDisposed && !deps.afterClose)) {
      if (cloud) {
        cloud.stopTranscript();
        void conversationRuntime(deps.props)
          .voice.cancelStream({ streamId: cloud.streamId })
          .catch(() => {});
      }
      return;
    }
    const recording: FinishedRecording = {
      target: { agentId: targetAgentId, serverId: targetServerId },
      threadKey,
      durationSeconds: deps.voiceElapsedSeconds(),
      offerLanguageChoice,
    };
    const audio = chunks.length > 0 ? new Blob(chunks, { type: mimeType }) : undefined;
    let silent = false;
    await transcribeRecording(recording, {
      transcribe: async () => {
        await resources.voiceLiveRequest;
        const voice = conversationRuntime(deps.props).voice;
        if (heard?.dead()) {
          silent = true;
          if (cloud) void voice.cancelStream({ streamId: cloud.streamId }).catch(() => {});
          throw new Error(heard.nothingHeard());
        }
        if (cloud) return finishCloudStream(cloud, audio);
        if (!audio) throw new Error(currentText().t("composer.voice.noSpeechRecorded"));
        return (await voice.transcribe({ audio: await recordingToWav(audio) })).text;
      },
      deliver: (text) => deliverTranscript(recording, text, { submitRequest, sendThread, atLimit }),
      failed: (error) => {
        cloud?.stopTranscript();
        if (silent || !audio || !keepForRetry(recording, audio, error)) reportFailure(recording, error);
      },
    });
  }

  async function finishCloudStream(cloud: VoiceCloudStream, audio: Blob | undefined): Promise<string> {
    const voice = conversationRuntime(deps.props).voice;
    try {
      if (audio) await sendCloudAudio(cloud, await recordingToSamples(audio));
    } catch (error) {
      void voice.cancelStream({ streamId: cloud.streamId }).catch(() => {});
      throw error;
    }
    try {
      return (await voice.finishStream({ streamId: cloud.streamId })).text;
    } finally {
      cloud.stopTranscript();
    }
  }

  async function transcribeRecording(
    recording: FinishedRecording,
    steps: {
      transcribe: () => Promise<string>;
      deliver: (text: string) => Promise<void>;
      failed: (error: unknown) => void;
    },
  ): Promise<void> {
    const analytics = desktopAnalytics.scope();
    const startedAt = performance.now();
    const measured = () => ({
      audio_duration_seconds: recording.durationSeconds,
      duration_ms: Math.max(0, Math.round(performance.now() - startedAt)),
    });
    let text: string | undefined;
    const endTranscription = markVoiceInUse();
    try {
      text = await steps.transcribe();
      if (!text.trim()) {
        text = undefined;
        throw new NoSpeechError(currentText().t("composer.voice.noSpeechDetected"));
      }
      analytics.track("voice_transcription", { result: "succeeded", ...measured() });
      await steps.deliver(text);
    } catch (error) {
      analytics.track("voice_transcription", {
        result: "failed",
        ...measured(),
        failure_code: "transcription_failed",
      });
      if (text === undefined) steps.failed(error);
      else reportFailure(recording, error);
    } finally {
      endTranscription();
      if (!resources.voiceDisposed) {
        deps.setVoiceLiveTranscript(null);
        setPhase("idle");
      }
    }
  }

  function isAway(recording: FinishedRecording): boolean {
    return resources.voiceDisposed || deps.draftIsOpen?.(recording.target) === false;
  }

  async function deliverTranscript(
    recording: FinishedRecording,
    text: string,
    options: {
      submitRequest: VoiceStoreDeps["resources"]["voiceSubmitRequest"];
      sendThread: boolean;
      atLimit: boolean;
    },
  ): Promise<void> {
    const { target: recordingTarget, threadKey } = recording;
    const { submitRequest, sendThread, atLimit } = options;
    if (isAway(recording)) {
      if (deps.afterClose) deps.afterClose.keepTranscript(recordingTarget, threadKey, text);
      else offerTranscriptCopy(text);
      return;
    }
    if (threadKey !== undefined) {
      deps.thread?.appendTranscript(threadKey, text);
      if (atLimit) deps.thread?.reportLimit();
      if (sendThread) await deps.thread?.send(threadKey);
      return;
    }
    deps.clearConversationError(recordingTarget);
    const draft = submitRequest?.draft ?? deps.drafts()[composerDraftKey(recordingTarget)] ?? EMPTY_DRAFT;
    const transcribedDraft = { ...draft, text: appendVoiceTranscript(draft.text, text) };
    const spokenReply = !deps.props.runtime;
    const inChannel = (agentId: string) => ({ channel: deps.props.channel?.id === agentId });
    if (submitRequest) {
      const target = { agentId: submitRequest.agentId, serverId: submitRequest.serverId };
      if (spokenReply) noteDictatedMessage(target, text, inChannel(target.agentId));
      let delivered: boolean;
      if (submitRequest.queuedEdit) {
        delivered = await deps.hooks.saveEdit(
          transcribedDraft,
          {
            ...target,
            ...submitRequest.queuedEdit,
          },
          submitRequest.draft,
        );
      } else {
        delivered = await deps.hooks.submit(transcribedDraft, target, submitRequest.draft);
      }
      if (!delivered) {
        if (spokenReply) forgetDictatedMessage(target);
        deps.hooks.restoreTranscript(target, text);
      }
    } else {
      if (spokenReply) noteDictatedMessage(recordingTarget, text, inChannel(recordingTarget.agentId));
      const key = composerDraftKey(recordingTarget);
      deps.setDrafts((current) => ({ ...current, [key]: transcribedDraft }));
      if (atLimit) deps.setVoiceLimitReached?.(recordingTarget, true);
      if (
        conversationOwnerId(deps.props) === recordingTarget.agentId &&
        (deps.props.server?.id ?? "local") === recordingTarget.serverId
      ) {
        deps.setComposerFocusRequest((current) => current + 1);
      }
    }
    if (recording.offerLanguageChoice) deps.offerVoiceLanguageChoice?.(recordingTarget);
  }

  function reportFailure(recording: FinishedRecording, error: unknown): void {
    const message = voiceTranscriptionError(error);
    if (isAway(recording)) {
      deps.afterClose?.reportError(message);
      return;
    }
    if (recording.threadKey !== undefined) {
      deps.thread?.reportError(message);
      return;
    }
    deps.setConversationErrors((current) => ({ ...current, [composerDraftKey(recording.target)]: message }));
  }

  function keepForRetry(recording: FinishedRecording, audio: Blob, error: unknown): boolean {
    if (error instanceof NoSpeechError && recording.durationSeconds < KEEP_WITHOUT_SPEECH_SECONDS) return false;
    let withdraw: (() => void) | undefined;
    const kept = keepRecording(audio, () => withdraw?.());
    if (!kept) return false;
    const offer: RecordingOffer = {
      message: voiceTranscriptionError(error),
      retry: () => {
        if (!resources.voiceDisposed) {
          if (deps.voicePhase() !== "idle") return false;
          deps.setVoiceThreadKey(recording.threadKey);
          setPhase("transcribing");
        }
        void transcribeRecording(recording, {
          transcribe: () => transcribeAgain(audio),
          deliver: (text) =>
            deliverTranscript(recording, text, { submitRequest: undefined, sendThread: false, atLimit: false }),
          failed: (nextError) => {
            kept.discard();
            if (!keepForRetry(recording, audio, nextError)) reportFailure(recording, nextError);
          },
        }).then(kept.discard);
        return true;
      },
      discard: kept.discard,
    };
    withdraw = deps.offerRecording?.(offer) ?? offerRecordingInToast(offer);
    return true;
  }

  async function transcribeAgain(audio: Blob): Promise<string> {
    const voice = conversationRuntime(deps.props).voice;
    const [settings, server, modelStatus] = await Promise.all([
      voice.getSettings(),
      voice.getServer(),
      voice.prepareModel(),
    ]);
    if (modelStatus.phase !== "ready")
      throw new Error(modelStatus.message ?? currentText().t("composer.voice.prepareFailed"));
    if (!voiceRoute(settings.modelId, server).streamed)
      return (await voice.transcribe({ audio: await recordingToWav(audio) })).text;
    const samples = await recordingToSamples(audio);
    const { streamId } = await voice.startStream();
    let transcriptArrived: (() => void) | undefined;
    const stopTranscript = voice.onStreamTranscript((event) => {
      if (event.streamId === streamId) transcriptArrived?.();
    });
    const nextTranscript = (waitMs: number) =>
      new Promise<boolean>((resolve) => {
        const settle = (arrived: boolean) => {
          clearTimeout(timer);
          transcriptArrived = undefined;
          resolve(arrived);
        };
        const timer = setTimeout(() => settle(false), waitMs);
        transcriptArrived = () => settle(true);
      });
    try {
      const cloud = { streamId, sentSamples: 0, stopTranscript };
      const step = VOICE_STREAM_LIMITS.maximumChunkBytes / 2;
      for (let end = step; end < samples.length + step; end += step) {
        await sendCloudAudio(cloud, samples.subarray(0, end));
        await nextTranscript(RESEND_STEP_WAIT_MS);
      }
      const latestFinish = Date.now() + RESEND_FINISH_WAIT_MS;
      while (Date.now() < latestFinish && (await nextTranscript(RESEND_QUIET_MS)));
    } catch (error) {
      void voice.cancelStream({ streamId }).catch(() => {});
      throw error;
    } finally {
      stopTranscript();
    }
    return (await voice.finishStream({ streamId })).text;
  }

  function stopVoiceStream(): void {
    for (const track of resources.voiceStream?.getTracks() ?? []) track.stop();
    resources.voiceStream = undefined;
    resources.voiceMeterStop?.();
    watch?.stop();
  }

  function startVoiceElapsedTimer(): void {
    stopVoiceElapsedTimer();
    const startedAt = Date.now();
    let warned = false;
    deps.setVoiceElapsedSeconds(0);
    resources.voiceElapsedTimer = setInterval(() => {
      const elapsed = Math.min(VOICE_AUDIO_LIMITS.maximumSeconds, Math.floor((Date.now() - startedAt) / 1_000));
      deps.setVoiceElapsedSeconds(elapsed);
      if (!warned && elapsed >= VOICE_AUDIO_LIMITS.maximumSeconds - VOICE_LIMIT_WARNING_SECONDS) {
        warned = true;
        playVoiceLimitWarning();
      }
    }, 250);
  }

  function stopVoiceElapsedTimer(): void {
    if (resources.voiceElapsedTimer) clearInterval(resources.voiceElapsedTimer);
    resources.voiceElapsedTimer = undefined;
  }

  return {
    startVoiceRecording,
    stopVoiceRecording,
    stopVoiceRecordingAndSend,
    cancelVoiceRecording,
    finishVoiceRecording,
    stopVoiceStream,
    cancelCloudStream,
    startVoiceElapsedTimer,
    stopVoiceElapsedTimer,
    offerRecordingInToast,
  };
}

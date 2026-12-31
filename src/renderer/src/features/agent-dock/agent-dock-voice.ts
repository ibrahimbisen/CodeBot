import type { AgentDockVoice, AgentDockVoiceTarget } from "@codebot/ui/features/agent-dock/AgentDock";
import type { AgentDockKeptRecording } from "@codebot/ui/features/agent-dock/AgentDockChat";
import { appendVoiceTranscript, VOICE_LEVEL_COUNT } from "@codebot/ui/voice-recording";
import { createSignal, getOwner, onCleanup, runWithOwner, untrack } from "solid-js";
import { actionToast } from "../../action-toast";
import { composerDraftKey } from "../conversation/conversation-keys";
import type { ComposerDraft } from "../conversation/conversation-types";
import type { createVoiceStore, VoiceStoreDeps } from "../conversation/stores/voice-store";

type VoiceStore = ReturnType<typeof createVoiceStore>;
type KeptForSeat = AgentDockKeptRecording & { seatKey: string; moveToToast: () => void };

export function createAgentDockVoice(serverId: () => string): AgentDockVoice {
  const [phase, setPhase] = createSignal<ReturnType<VoiceStoreDeps["voicePhase"]>>("idle");
  const [levels, setLevels] = createSignal<number[]>(Array.from({ length: VOICE_LEVEL_COUNT }, () => 0));
  const [elapsedSeconds, setElapsedSeconds] = createSignal(0);
  const [liveText, setLiveText] = createSignal("");
  const [modelProgress, setModelProgress] = createSignal<number | null>(null);
  const [kept, setKept] = createSignal<KeptForSeat[]>([]);
  let current: AgentDockVoiceTarget | undefined;
  let recordingServer: string | undefined;
  const voiceServer = () => recordingServer ?? serverId();
  const target = () => current;
  const recordedChats = new Map<string, AgentDockVoiceTarget>();
  let mounted = true;
  const recordingTarget = () => ({ agentId: target()?.seatKey ?? "", serverId: voiceServer() });
  const key = () => composerDraftKey(recordingTarget());
  const draft = (): ComposerDraft => ({ text: target()?.draft() ?? "", attachments: [], replyToMessageId: null });
  const showError = (message: string | null) => {
    if (message) target()?.showError(message);
  };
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
  const deps: VoiceStoreDeps = {
    props: {
      get agent() {
        const seatKey = target()?.seatKey;
        return seatKey ? { id: seatKey } : undefined;
      },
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
    voiceThreadKey: () => undefined,
    setVoiceThreadKey: () => {},
    setVoiceLevels: setLevels,
    drafts: () => ({ [key()]: draft() }),
    setDrafts: (update) => target()?.setDraft(update({ [key()]: draft() })[key()]?.text ?? ""),
    setConversationErrors: (update) => showError(update({})[key()] ?? null),
    setComposerError: showError,
    setComposerFocusRequest: () => target()?.focus(),
    clearConversationError: () => {},
    setConversationError: (_target, message) => showError(message),
    viewIsMounted: () => mounted,
    offerRecording(offer) {
      const recorded = current;
      const recordedServer = recordingServer;
      if (!recorded || !mounted) return undefined;
      recorded.showError(offer.message);
      let withdraw = () => {
        recorded.showError("");
        setKept((entries) => entries.filter((candidate) => candidate !== entry));
      };
      const entry: KeptForSeat = {
        seatKey: recorded.seatKey,
        onRetry() {
          if (phase() !== "idle") return;
          current = recorded;
          recordingServer = recordedServer;
          if (offer.retry()) withdraw();
        },
        onDiscard: offer.discard,
        moveToToast() {
          if (store) withdraw = store.offerRecordingInToast(offer);
        },
      };
      setKept((entries) => [...entries, entry]);
      return () => withdraw();
    },
    hooks: {
      saveEdit: async () => false,
      submit: async (override) => {
        const chat = target();
        if (!chat) return false;
        const text = override?.text ?? chat.draft();
        chat.setDraft(text);
        chat.send(text);
        return true;
      },
      restoreTranscript: (_target, transcript) => {
        const chat = target();
        chat?.setDraft(appendVoiceTranscript(chat.draft(), transcript));
      },
    },
    afterClose: {
      keepTranscript: (recorded, _threadKey, transcript) => {
        const chat = recordedChats.get(composerDraftKey(recorded));
        chat?.setDraft(appendVoiceTranscript(chat.draft(), transcript));
      },
      reportError: (message) => actionToast.error(message),
    },
  };
  const owner = getOwner();
  let store: VoiceStore | undefined;
  let loading: Promise<VoiceStore | undefined> | undefined;
  let starts = 0;
  const stopBeforeStart = () => {
    starts += 1;
  };
  const loadStore = () =>
    (loading ??= import("../conversation/stores/voice-store").then((module) => {
      if (!mounted) return undefined;
      store = runWithOwner(owner, () => module.createVoiceStore(deps));
      return store;
    }));

  onCleanup(() => {
    mounted = false;
    resources.voiceDisposed = true;
    if (resources.voiceRecordingTimer) clearTimeout(resources.voiceRecordingTimer);
    if (resources.voiceElapsedTimer) clearInterval(resources.voiceElapsedTimer);
    if (resources.voiceRecorder?.state === "recording") resources.voiceRecorder.stop();
    for (const track of resources.voiceStream?.getTracks() ?? []) track.stop();
    resources.voiceMeterStop?.();
    if (!resources.voiceRecorder) store?.cancelCloudStream();
    for (const entry of untrack(kept)) entry.moveToToast();
  });

  return {
    kept: (seatKey) => kept().find((entry) => entry.seatKey === seatKey),
    get phase() {
      return phase();
    },
    get seatKey() {
      return phase() === "idle" ? null : (target()?.seatKey ?? null);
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
    onStart(next) {
      if (phase() !== "idle") return;
      current = next;
      recordingServer = serverId();
      recordedChats.set(key(), next);
      const start = ++starts;
      void loadStore().then((loaded) => {
        if (start === starts) void loaded?.startVoiceRecording();
      });
    },
    onCancel: () => (store ? store.cancelVoiceRecording() : stopBeforeStart()),
    onFinish: () => (store ? store.stopVoiceRecording() : stopBeforeStart()),
    onSend() {
      if (phase() !== "recording") return;
      resources.voiceSubmitRequest = { ...recordingTarget(), draft: draft(), queuedEdit: undefined };
      store?.stopVoiceRecording();
    },
  };
}

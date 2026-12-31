import { toast } from "@codebot/ui";
import { createRoot } from "solid-js";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { ComposerDraft } from "../conversation-types";
import { hasKeptRecording, KEPT_RECORDING_LIMITS, keepRecording } from "../kept-recordings";
import { createVoiceStore, type VoiceStoreDeps } from "./voice-store";

vi.mock("@codebot/ui/voice-recording", async (load) => ({
  ...(await load<typeof import("@codebot/ui/voice-recording")>()),
  recordingToWav: async (blob: Blob) => {
    if (!recordings.includes(blob)) recordings.push(blob);
    return Uint8Array.of(recordings.indexOf(blob));
  },
  recordingToSamples: async (blob: Blob) => new Float32Array(blob.size),
}));

const recordings: Blob[] = [];
const target = { agentId: "a1", serverId: "local" };
const key = "a1";

function setup(options: { modelId?: string; elapsedSeconds?: number } = {}) {
  const transcribe = vi.fn<(input: { audio: Uint8Array }) => Promise<{ text: string }>>();
  const finishStream = vi.fn(async (_input: { streamId: string }) => ({ text: "spoken words" }));
  const appendStream = vi.fn(async (_input: { streamId: string; pcm: Uint8Array }) => undefined);
  const voice = {
    transcribe,
    finishStream,
    appendStream,
    startStream: vi.fn(async () => ({ streamId: "second" })),
    cancelStream: vi.fn(async () => undefined),
    onStreamTranscript: () => () => undefined,
    onModelStatus: () => () => undefined,
    getSettings: async () => ({ modelId: options.modelId ?? "parakeet", saved: true }),
    getServer: async () => null,
    prepareModel: async () => ({ phase: "ready", message: null }),
  };
  let phase: ReturnType<VoiceStoreDeps["voicePhase"]> = "transcribing";
  let drafts: Record<string, ComposerDraft> = {
    [key]: { text: "typed", attachments: [], replyToMessageId: null },
  };
  let errors: Record<string, string> = {};
  const resources: VoiceStoreDeps["resources"] = {
    voiceSubmitRequest: undefined,
    voiceDisposed: false,
    voiceRequestGeneration: 0,
    voiceRecorder: undefined,
    voiceStream: undefined,
    voiceRecordingTimer: undefined,
    voiceElapsedTimer: undefined,
    voiceChunks: [new Blob(["sound"])],
    voiceLiveRequest: undefined,
    voiceCloudStream: undefined,
    voiceMeterStop: undefined,
    voiceAgentId: target.agentId,
    voiceServerId: target.serverId,
    voiceThreadSend: false,
  };
  const submit = vi.fn(async () => true);
  // biome-ignore lint/nursery/noUnsafeTypeAssertion: the test gives only the fields that are read.
  const runtime = { voice } as never;
  const deps: VoiceStoreDeps = {
    props: { agent: { id: "a1" }, server: { id: "local" }, runtime },
    resources,
    voicePhase: () => phase,
    setVoicePhase: (next) => {
      phase = next;
    },
    setVoiceModelProgress: () => undefined,
    voiceElapsedSeconds: () => options.elapsedSeconds ?? 5,
    setVoiceElapsedSeconds: () => undefined,
    setVoiceLiveTranscript: () => undefined,
    voiceThreadKey: () => undefined,
    setVoiceThreadKey: () => undefined,
    setVoiceLevels: () => undefined,
    drafts: () => drafts,
    setDrafts: (update) => {
      drafts = update(drafts);
    },
    setConversationErrors: (update) => {
      errors = update(errors);
    },
    setComposerError: () => undefined,
    setComposerFocusRequest: () => undefined,
    clearConversationError: () => undefined,
    setConversationError: () => undefined,
    viewIsMounted: () => true,
    hooks: { saveEdit: async () => false, submit, restoreTranscript: () => undefined },
  };
  const { store, dispose } = createRoot((dispose) => ({ store: createVoiceStore(deps), dispose }));
  return {
    store,
    dispose,
    resources,
    voice,
    submit,
    text: () => Object.values(drafts)[0]?.text,
    draftCount: () => Object.keys(drafts).length,
    errors: () => Object.values(errors),
    phase: () => phase,
    setPhase: (next: typeof phase) => {
      phase = next;
    },
  };
}

type Shown = {
  action: { onClick: (event: { preventDefault: () => void }) => void };
  cancel: { onClick: () => void };
  onDismiss: () => void;
};

describe("a voice recording that could not be transcribed", () => {
  const watchToasts = () => vi.spyOn(toast, "error");
  let shown: ReturnType<typeof watchToasts>;
  // biome-ignore lint/nursery/noUnsafeTypeAssertion: the test reads only the buttons that the notice always has.
  const lastToast = () => shown.mock.lastCall?.[1] as unknown as Shown;

  beforeEach(() => {
    shown = watchToasts();
  });
  afterEach(() => {
    if (hasKeptRecording()) lastToast().cancel.onClick();
    expect(hasKeptRecording()).toBe(false);
    vi.useRealTimers();
  });

  it("is transcribed again from the same audio and goes into the draft of its chat", async () => {
    const test = setup();
    test.voice.transcribe.mockRejectedValueOnce(new Error("offline")).mockResolvedValueOnce({ text: "spoken words" });
    test.resources.voiceSubmitRequest = {
      ...target,
      draft: { text: "typed", attachments: [], replyToMessageId: null },
      queuedEdit: undefined,
    };
    await test.store.finishVoiceRecording("audio/webm");
    expect(test.text()).toBe("typed");
    expect(test.phase()).toBe("idle");
    expect(hasKeptRecording()).toBe(true);
    lastToast().action.onClick({ preventDefault: () => undefined });
    await vi.waitFor(() => expect(hasKeptRecording()).toBe(false));
    const [first, second] = test.voice.transcribe.mock.calls;
    expect(second?.[0].audio).toEqual(first?.[0].audio);
    expect(test.text()).toBe("typed spoken words");
    expect(test.draftCount()).toBe(1);
    expect(test.submit).not.toHaveBeenCalled();
    test.dispose();
  });

  it("stays when the second try fails, when the notice is swiped away and while another recording runs", async () => {
    const test = setup();
    test.voice.transcribe.mockRejectedValue(new Error("offline"));
    await test.store.finishVoiceRecording("audio/webm");
    lastToast().action.onClick({ preventDefault: () => undefined });
    await vi.waitFor(() => expect(shown).toHaveBeenCalledTimes(2));
    expect(hasKeptRecording()).toBe(true);
    lastToast().onDismiss();
    expect(shown).toHaveBeenCalledTimes(3);
    test.setPhase("recording");
    const preventDefault = vi.fn();
    lastToast().action.onClick({ preventDefault });
    expect(preventDefault).toHaveBeenCalledOnce();
    expect(test.voice.transcribe).toHaveBeenCalledTimes(2);
    test.dispose();
  });

  it("goes when the user discards it", async () => {
    const test = setup();
    test.voice.transcribe.mockRejectedValue(new Error("offline"));
    await test.store.finishVoiceRecording("audio/webm");
    lastToast().cancel.onClick();
    expect(hasKeptRecording()).toBe(false);
    test.dispose();
  });

  it("is not kept when a short recording has no speech", async () => {
    const test = setup({ elapsedSeconds: 2 });
    test.voice.transcribe.mockResolvedValue({ text: " " });
    await test.store.finishVoiceRecording("audio/webm");
    expect(hasKeptRecording()).toBe(false);
    expect(test.errors()).toHaveLength(1);
    test.dispose();
  });

  it("opens a new stream for a model that only takes a stream", async () => {
    vi.useFakeTimers();
    const test = setup({ modelId: "elevenlabs-scribe-v2-realtime" });
    test.resources.voiceCloudStream = { streamId: "first", sentSamples: 0, stopTranscript: () => undefined };
    test.voice.finishStream.mockRejectedValueOnce(new Error("offline"));
    await test.store.finishVoiceRecording("audio/webm");
    expect(hasKeptRecording()).toBe(true);
    test.voice.appendStream.mockClear();
    lastToast().action.onClick({ preventDefault: () => undefined });
    await vi.advanceTimersByTimeAsync(20_000);
    expect(hasKeptRecording()).toBe(false);
    expect(test.voice.appendStream.mock.lastCall?.[0].streamId).toBe("second");
    expect(test.voice.finishStream).toHaveBeenLastCalledWith({ streamId: "second" });
    expect(test.text()).toBe("typed spoken words");
    test.dispose();
  });
});

describe("kept recordings", () => {
  it("drops the oldest one at the limit and each one after a day", () => {
    vi.useFakeTimers();
    const dropped: number[] = [];
    for (let index = 0; index <= KEPT_RECORDING_LIMITS.count; index += 1)
      keepRecording(new Blob(["sound"]), () => dropped.push(index));
    expect(dropped).toEqual([0]);
    vi.advanceTimersByTime(KEPT_RECORDING_LIMITS.milliseconds);
    expect(dropped).toEqual([0, 1, 2, 3]);
    expect(hasKeptRecording()).toBe(false);
    vi.useRealTimers();
  });
});

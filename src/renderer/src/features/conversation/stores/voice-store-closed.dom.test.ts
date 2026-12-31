// biome-ignore-all lint/nursery/noUnsafeTypeAssertion: the test gives small fake dependencies to the real store.
import { createRoot } from "solid-js";
import { describe, expect, it, vi } from "vitest";
import type { ConversationProps } from "../conversation-types";
import { createVoiceStore, type VoiceStoreDeps } from "./voice-store";

vi.mock("@codebot/ui/voice-recording", async (importActual) => ({
  ...(await importActual<object>()),
  recordingToWav: async () => new Uint8Array([1]),
}));

function setup(transcribe: () => Promise<{ text: string }>) {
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
    voiceAgentId: "tasks",
    voiceServerId: "studio",
    voiceThreadSend: true,
  };
  const keepTranscript = vi.fn();
  const reportError = vi.fn();
  const send = vi.fn(async () => undefined);
  const appendTranscript = vi.fn();
  const runtime = { voice: { transcribe, onModelStatus: () => () => undefined } };
  const store = createRoot(() =>
    createVoiceStore({
      props: { runtime: runtime as unknown as ConversationProps["runtime"], agent: undefined, server: undefined },
      resources,
      voicePhase: () => "transcribing",
      setVoicePhase: () => undefined,
      setVoiceModelProgress: () => undefined,
      voiceElapsedSeconds: () => 1,
      setVoiceElapsedSeconds: () => undefined,
      setVoiceLiveTranscript: () => undefined,
      voiceThreadKey: () => "task-1",
      setVoiceThreadKey: () => undefined,
      setVoiceLevels: () => undefined,
      drafts: () => ({}),
      setDrafts: () => undefined,
      setConversationErrors: () => undefined,
      setComposerError: () => undefined,
      setComposerFocusRequest: () => undefined,
      clearConversationError: () => undefined,
      setConversationError: () => undefined,
      viewIsMounted: () => false,
      hooks: { saveEdit: async () => true, submit: async () => true, restoreTranscript: () => undefined },
      thread: {
        openDraftKey: () => "task-1",
        appendTranscript,
        send,
        reportError: () => undefined,
        reportLimit: () => undefined,
      },
      afterClose: { keepTranscript, reportError },
    }),
  );
  return { store, resources, keepTranscript, reportError, send, appendTranscript };
}

describe("a dictation whose page closed before the text was ready", () => {
  it("keeps the text and does not send it", async () => {
    let answer: (result: { text: string }) => void = () => undefined;
    const voice = setup(
      () =>
        new Promise((resolve) => {
          answer = resolve;
        }),
    );
    const finished = voice.store.finishVoiceRecording("audio/webm");
    voice.resources.voiceDisposed = true;
    await new Promise((resolve) => setTimeout(resolve, 0));
    answer({ text: "Call the hotel" });
    await finished;
    expect(voice.keepTranscript).toHaveBeenCalledWith(
      { agentId: "tasks", serverId: "studio" },
      "task-1",
      "Call the hotel",
    );
    expect(voice.appendTranscript).not.toHaveBeenCalled();
    expect(voice.send).not.toHaveBeenCalled();
  });

  it("says that it failed", async () => {
    const voice = setup(async () => Promise.reject(new Error("offline")));
    voice.resources.voiceDisposed = true;
    await voice.store.finishVoiceRecording("audio/webm");
    expect(voice.reportError).toHaveBeenCalledTimes(1);
    expect(voice.keepTranscript).not.toHaveBeenCalled();
  });
});

// biome-ignore-all lint/nursery/noUnsafeTypeAssertion: the test gives small fake dependencies to the real store.
import { toast } from "@codebot/ui";
import { createRoot } from "solid-js";
import { describe, expect, it, vi } from "vitest";
import type { ConversationProps } from "../conversation-types";
import { hasKeptRecording } from "../kept-recordings";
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
  const runtime = {
    voice: {
      transcribe,
      onModelStatus: () => () => undefined,
      getSettings: async () => ({ modelId: "parakeet", saved: true }),
      getServer: async () => null,
      prepareModel: async () => ({ phase: "ready", message: null }),
    },
  };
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

  it("says that it failed when there is no recording to try again", async () => {
    const voice = setup(async () => Promise.reject(new Error("offline")));
    voice.resources.voiceChunks = [];
    voice.resources.voiceDisposed = true;
    await voice.store.finishVoiceRecording("audio/webm");
    expect(voice.reportError).toHaveBeenCalledTimes(1);
    expect(voice.keepTranscript).not.toHaveBeenCalled();
    expect(hasKeptRecording()).toBe(false);
  });

  it("offers a failed recording again and keeps the text of the next try", async () => {
    const shown = vi.spyOn(toast, "error");
    const transcribe = vi
      .fn<() => Promise<{ text: string }>>()
      .mockRejectedValueOnce(new Error("offline"))
      .mockResolvedValueOnce({ text: "Call the hotel" });
    const voice = setup(transcribe);
    voice.resources.voiceDisposed = true;
    await voice.store.finishVoiceRecording("audio/webm");
    expect(hasKeptRecording()).toBe(true);
    expect(voice.reportError).not.toHaveBeenCalled();
    const notice = shown.mock.lastCall?.[1] as unknown as {
      action: { onClick: (event: { preventDefault: () => void }) => void };
    };
    notice.action.onClick({ preventDefault: () => undefined });
    await vi.waitFor(() => expect(hasKeptRecording()).toBe(false));
    expect(voice.keepTranscript).toHaveBeenCalledWith(
      { agentId: "tasks", serverId: "studio" },
      "task-1",
      "Call the hotel",
    );
    expect(voice.send).not.toHaveBeenCalled();
  });
});

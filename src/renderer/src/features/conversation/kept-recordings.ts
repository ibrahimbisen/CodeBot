import { toast } from "@codebot/ui";
import { copyText } from "@codebot/ui/clipboard";
import { currentText } from "@codebot/ui/text";
import { actionToast } from "../../action-toast";
import { markVoiceInUse } from "./voice-in-use";

export const KEPT_RECORDING_LIMITS = {
  count: 3,
  bytes: 64 * 1024 * 1024,
  milliseconds: 24 * 60 * 60 * 1_000,
} as const;

interface KeptRecording {
  bytes: number;
  discard: () => void;
}

export interface RecordingOffer {
  message: string;
  retry: () => boolean;
  discard: () => void;
}

const kept = new Set<KeptRecording>();

function keptBytes(): number {
  return [...kept].reduce((total, recording) => total + recording.bytes, 0);
}

export function hasKeptRecording(): boolean {
  return kept.size > 0;
}

export function keepRecording(audio: Blob, onDiscard: () => void): KeptRecording | undefined {
  if (audio.size > KEPT_RECORDING_LIMITS.bytes) return undefined;
  const recording: KeptRecording = {
    bytes: audio.size,
    discard() {
      if (!kept.delete(recording)) return;
      clearTimeout(expiry);
      endUse();
      onDiscard();
    },
  };
  const expiry = setTimeout(recording.discard, KEPT_RECORDING_LIMITS.milliseconds);
  const endUse = markVoiceInUse();
  kept.add(recording);
  for (const oldest of [...kept]) {
    if (kept.size <= KEPT_RECORDING_LIMITS.count && keptBytes() <= KEPT_RECORDING_LIMITS.bytes) break;
    oldest.discard();
  }
  return recording;
}

export function offerRecordingInToast(offer: RecordingOffer): () => void {
  const { t } = currentText();
  let closed = false;
  let id: string | number | undefined;
  const show = () => {
    id = actionToast.error(offer.message, {
      description: t("composer.voice.kept"),
      duration: Number.POSITIVE_INFINITY,
      action: {
        label: t("common.tryAgain"),
        onClick: (event) => {
          if (offer.retry()) closed = true;
          else event.preventDefault();
        },
      },
      cancel: {
        label: t("composer.voice.discard"),
        onClick: () => {
          closed = true;
          offer.discard();
        },
      },
      onDismiss: () => {
        if (!closed) show();
      },
    });
  };
  show();
  return () => {
    closed = true;
    if (id !== undefined) toast.dismiss(id);
  };
}

export function offerTranscriptCopy(text: string): void {
  const { t } = currentText();
  actionToast.success(t("composer.voice.textReady"), {
    duration: Number.POSITIVE_INFINITY,
    action: { label: t("common.copy"), onClick: () => void copyText(text) },
  });
}

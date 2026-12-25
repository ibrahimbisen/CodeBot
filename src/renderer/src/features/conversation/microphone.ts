import { toast } from "@codebot/ui";
import { currentText } from "@codebot/ui/text";

export interface MicrophoneChoice {
  deviceId: string;
  label: string;
}

const ID_KEY = "codebot.microphone.id";
const NAME_KEY = "codebot.microphone.name";
const TOAST_ID = "codebot-microphone-silent";
const SAMPLE_INTERVAL_MS = 100;
const SOUND_DB = -65;
const DEAD_DB = -75;
const MEASURED_MINIMUM_MS = 1_000;

export function savedMicrophone(): MicrophoneChoice | null {
  try {
    const deviceId = localStorage.getItem(ID_KEY);
    return deviceId ? { deviceId, label: localStorage.getItem(NAME_KEY) ?? "" } : null;
  } catch {
    return null;
  }
}

export function saveMicrophone(choice: MicrophoneChoice | null): void {
  toast.dismiss(TOAST_ID);
  try {
    if (choice) {
      localStorage.setItem(ID_KEY, choice.deviceId);
      localStorage.setItem(NAME_KEY, choice.label);
    } else {
      localStorage.removeItem(ID_KEY);
      localStorage.removeItem(NAME_KEY);
    }
  } catch {}
}

export async function listMicrophones(): Promise<MicrophoneChoice[]> {
  const devices = (await navigator.mediaDevices?.enumerateDevices?.()) ?? [];
  return devices
    .filter((device) => device.kind === "audioinput" && device.deviceId !== "" && device.deviceId !== "default")
    .map((device) => ({ deviceId: device.deviceId, label: device.label }));
}

function deviceGone(error: unknown): boolean {
  if (typeof error !== "object" || error === null || !("name" in error)) return false;
  return error.name === "OverconstrainedError" || error.name === "NotFoundError";
}

export async function openMicrophone(processing?: MediaTrackConstraints): Promise<MediaStream> {
  const open = (deviceId?: string) =>
    navigator.mediaDevices.getUserMedia({
      audio: deviceId ? { ...processing, deviceId: { exact: deviceId } } : (processing ?? true),
      video: false,
    });
  const saved = savedMicrophone();
  if (!saved) return open();
  try {
    return await open(saved.deviceId);
  } catch (error) {
    if (!deviceGone(error)) throw error;
  }
  const renamed = (await listMicrophones()).find((device) => saved.label !== "" && device.label === saved.label);
  if (!renamed) return open();
  saveMicrophone(renamed);
  return open(renamed.deviceId);
}

let openSettings: (() => void) | undefined;

export function onMicrophoneSettingsRequest(handler: () => void): () => void {
  openSettings = handler;
  return () => {
    if (openSettings === handler) openSettings = undefined;
  };
}

function microphoneName(stream: MediaStream): string {
  return stream.getAudioTracks?.()[0]?.label || currentText().t("composer.voice.microphone.unnamed");
}

export interface MicrophoneWatch {
  quiet: () => boolean;
  dead: () => boolean;
  nothingHeard: () => string;
  stop: () => void;
}

export function watchMicrophone(
  stream: MediaStream,
  options: { warnAfterMs: number; warn?: () => boolean },
): MicrophoneWatch {
  const { t } = currentText();
  const name = microphoneName(stream);
  let context: AudioContext | undefined;
  let analyser: AnalyserNode | undefined;
  try {
    context = new AudioContext();
    analyser = context.createAnalyser();
    analyser.fftSize = 2048;
    context.createMediaStreamSource(stream).connect(analyser);
  } catch {
    analyser = undefined;
  }
  const samples = new Float32Array(analyser?.fftSize ?? 0);
  let loudestDb = Number.NEGATIVE_INFINITY;
  let measuredMs = 0;
  let warned = false;
  let heard = false;
  const timer = setInterval(() => {
    if (!analyser || context?.state !== "running") return;
    analyser.getFloatTimeDomainData(samples);
    let sum = 0;
    for (const sample of samples) sum += sample * sample;
    const rms = Math.sqrt(sum / samples.length);
    loudestDb = Math.max(loudestDb, rms > 0 ? 20 * Math.log10(rms) : Number.NEGATIVE_INFINITY);
    measuredMs += SAMPLE_INTERVAL_MS;
    if (loudestDb >= SOUND_DB) {
      if (!heard) toast.dismiss(TOAST_ID);
      heard = true;
      return;
    }
    if (warned || measuredMs < options.warnAfterMs || options.warn?.() === false) return;
    warned = true;
    toast.warning(t("composer.voice.microphone.silent", { name }), {
      id: TOAST_ID,
      description: t("composer.voice.microphone.silentHelp"),
      duration: Number.POSITIVE_INFINITY,
      ...(openSettings
        ? { action: { label: t("composer.voice.microphone.choose"), onClick: () => openSettings?.() } }
        : {}),
    });
  }, SAMPLE_INTERVAL_MS);
  return {
    quiet: () => measuredMs > 0 && loudestDb < DEAD_DB,
    dead: () => measuredMs >= MEASURED_MINIMUM_MS && loudestDb < DEAD_DB,
    nothingHeard: () => t("composer.voice.microphone.nothingHeard", { name }),
    stop: () => {
      clearInterval(timer);
      void context?.close();
      context = undefined;
    },
  };
}

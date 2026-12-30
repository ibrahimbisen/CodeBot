import { INPUT_LIMITS } from "../input-limits";
import { SPEECH_LIMITS, VOICE_SERVER_LIMITS } from "../ipc-voice";
import { adminRoute, boolean, empty, fields, nullable, type OptionalRouteCodec, string } from "./admin-wire";

export const VOICE_SERVER_CAPABILITY = "voice-server-v1";

export const VOICE_SERVER_ROUTES = {
  status: "/v1/voice-server/status",
  transcribe: "/v1/voice-server/transcribe",
  speak: "/v1/voice-server/speak",
} as const;

const name = nullable(string(VOICE_SERVER_LIMITS.name));

export const VOICE_SERVER_CODECS: ReadonlyMap<string, OptionalRouteCodec> = new Map([
  [
    VOICE_SERVER_ROUTES.status,
    adminRoute(
      empty,
      fields({ dictation: boolean, speech: boolean, transcriptionModel: name, speechModel: name, voice: name }),
    ),
  ],
  [VOICE_SERVER_ROUTES.transcribe, adminRoute(empty, fields({ text: string(INPUT_LIMITS.messageText) }))],
  [VOICE_SERVER_ROUTES.speak, adminRoute(fields({ text: string(SPEECH_LIMITS.maximumTextLength) }), empty)],
]);

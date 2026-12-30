import type { ServerSummary, VoiceServerSettings } from "@codebot/contracts/ipc";
import { VOICE_SERVER_CAPABILITY } from "@codebot/contracts/team-protocol/voice-server-v1";
import { serverRoleCanAdminister, serverSupportsCapability } from "../servers/server-capabilities";

export interface VoiceServerComputer {
  id: string;
  name: string;
}

export function voiceServerComputers(
  servers: readonly ServerSummary[],
  saved: VoiceServerSettings | null,
): VoiceServerComputer[] {
  return servers
    .filter(
      (server) =>
        server.kind === "remote" &&
        !server.thisComputer &&
        (server.id === saved?.serverId ||
          (serverRoleCanAdminister(server) && serverSupportsCapability(server, VOICE_SERVER_CAPABILITY))),
    )
    .map(({ id, name }) => ({ id, name }));
}

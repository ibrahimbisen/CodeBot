import {
  createRemoteTeamPeer,
  type RemoteTeamBootstrapPayload,
  type RemoteTeamCommand,
} from "@codebot/team-client/remote-peer";

export type ClientCommand = RemoteTeamCommand extends infer Command
  ? Command extends { id: string }
    ? Omit<Command, "id">
    : never
  : never;

declare global {
  interface Window {
    getBootstrap(hostId: string, key: string, sessionId: string | null): Promise<RemoteTeamBootstrapPayload>;
    endSession(sessionId: string): Promise<void>;
    client: {
      states(): string[];
      execute(command: string): Promise<string>;
    };
  }
}

function startClient(): void {
  const states: string[] = [];
  let commands = 0;
  const peer = createRemoteTeamPeer({
    current: {
      getBootstrap: (hostId, key, sessionId) => window.getBootstrap(hostId, key, sessionId),
      endSession: (sessionId) => window.endSession(sessionId),
      onConnectionUpdate: async (update) => {
        states.push(update.state);
      },
      onTeamEvent: async () => undefined,
    },
  });
  window.client = {
    states: () => states,
    execute: async (input) => {
      commands += 1;
      const command: ClientCommand = JSON.parse(input);
      return JSON.stringify(await peer.execute({ ...command, id: `command-${commands}` }));
    },
  };
}

startClient();

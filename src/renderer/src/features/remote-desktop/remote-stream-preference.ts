import {
  DEFAULT_REMOTE_STREAM_SETTINGS,
  parseRemoteStreamSettings,
  type RemoteStreamSettings,
} from "@codebot/ui/features/remote-desktop/remote-stream-settings";
import { createStore } from "solid-js";

const STORAGE_PREFIX = "codebot:remote-stream:";

const [chosen, setChosen] = createStore<Record<string, RemoteStreamSettings>>({});

function readSaved(serverId: string): RemoteStreamSettings {
  try {
    const saved = window.localStorage.getItem(`${STORAGE_PREFIX}${serverId}`);
    return saved ? parseRemoteStreamSettings(JSON.parse(saved)) : DEFAULT_REMOTE_STREAM_SETTINGS;
  } catch {
    return DEFAULT_REMOTE_STREAM_SETTINGS;
  }
}

export function remoteStreamSettings(serverId: string): RemoteStreamSettings {
  return chosen[serverId] ?? readSaved(serverId);
}

export function saveRemoteStreamSettings(serverId: string, settings: RemoteStreamSettings): void {
  setChosen((state) => {
    state[serverId] = settings;
  });
  try {
    window.localStorage.setItem(`${STORAGE_PREFIX}${serverId}`, JSON.stringify(settings));
  } catch {}
}

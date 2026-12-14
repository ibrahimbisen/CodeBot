import {
  isDevServerFolder,
  isDevServerLogsInput,
  isDevServerRef,
  isProjectScriptsFolder,
  isSaveProjectScriptsInput,
  isSetDevServerPathInput,
  isStartDevServerInput,
} from "@codebot/contracts/ipc";
import { sourceText } from "@codebot/i18n/source";
import { type IpcGroupHandlers, payloadHandler } from "./define-ipc-group";

function decoded<Payload>(is: (value: unknown) => value is Payload): (value: unknown) => Payload {
  return (value) => {
    if (!is(value)) throw new Error("Invalid dev server request.");
    return value;
  };
}

function unavailable(): never {
  throw new Error(sourceText("error.project.devServersUnavailable"));
}

export function devServerIpcHandlers(): Pick<IpcGroupHandlers, "devServers" | "projectScripts"> {
  const nothing = async () => undefined;
  return {
    devServers: {
      list: payloadHandler(decoded(isDevServerFolder), async () => []),
      start: payloadHandler(decoded(isStartDevServerInput), unavailable),
      stop: payloadHandler(decoded(isDevServerRef), unavailable),
      restart: payloadHandler(decoded(isDevServerRef), unavailable),
      remove: payloadHandler(decoded(isDevServerRef), nothing),
      logs: payloadHandler(decoded(isDevServerLogsInput), unavailable),
      stopFolder: payloadHandler(decoded(isDevServerFolder), nothing),
      setPath: payloadHandler(decoded(isSetDevServerPathInput), unavailable),
    },
    projectScripts: {
      get: payloadHandler(decoded(isProjectScriptsFolder), unavailable),
      save: payloadHandler(decoded(isSaveProjectScriptsInput), unavailable),
    },
  };
}

import {
  DEFAULT_REMOTE_TOOLS_POLICY,
  isDevServerRef,
  isOpenRemoteDevServerInput,
  isOpenRemoteTerminalInput,
  isProjectScriptsFolder,
  isReadRemoteTerminalInput,
  isRemoteTerminalRef,
  isRemoteToolsPolicy,
  isResizeRemoteTerminalInput,
  isSaveProjectScriptsInput,
  isSetDevServerPathInput,
  isStartDevServerInput,
  isWriteRemoteTerminalInput,
} from "@codebot/contracts/ipc";
import { sourceText } from "@codebot/i18n/source";
import { handler, type IpcGroupHandlers, payloadHandler } from "./define-ipc-group";
import { scopedHandler, scopedQueryHandler } from "./scoped-handler";

function decoded<Payload>(is: (value: unknown) => value is Payload): (value: unknown) => Payload {
  return (value) => {
    if (!is(value)) throw new Error("Invalid remote tools request.");
    return value;
  };
}

function noTerminals(): never {
  throw new Error(sourceText("error.project.terminalUnavailable"));
}

function noDevServers(): never {
  throw new Error(sourceText("error.project.devServersUnavailable"));
}

export function remoteToolsIpcHandlers(): Pick<IpcGroupHandlers, "remoteTools"> {
  const terminals = { local: noTerminals, remote: noTerminals };
  const devServers = { local: noDevServers, remote: noDevServers };
  return {
    remoteTools: {
      getPolicy: handler(async () => DEFAULT_REMOTE_TOOLS_POLICY),
      setPolicy: payloadHandler(decoded(isRemoteToolsPolicy), noTerminals),
      openTerminal: scopedHandler(decoded(isOpenRemoteTerminalInput), terminals),
      listTerminals: scopedQueryHandler(terminals),
      readTerminal: scopedHandler(decoded(isReadRemoteTerminalInput), terminals),
      writeTerminal: scopedHandler(decoded(isWriteRemoteTerminalInput), terminals),
      resizeTerminal: scopedHandler(decoded(isResizeRemoteTerminalInput), terminals),
      closeTerminal: scopedHandler(decoded(isRemoteTerminalRef), terminals),
      listDevServers: scopedQueryHandler(devServers),
      startDevServer: scopedHandler(decoded(isStartDevServerInput), devServers),
      stopDevServer: scopedHandler(decoded(isDevServerRef), devServers),
      restartDevServer: scopedHandler(decoded(isDevServerRef), devServers),
      removeDevServer: scopedHandler(decoded(isDevServerRef), devServers),
      devServerLogs: scopedHandler(decoded(isDevServerRef), devServers),
      setDevServerPath: scopedHandler(decoded(isSetDevServerPathInput), devServers),
      openDevServer: scopedHandler(decoded(isOpenRemoteDevServerInput), devServers),
      getScripts: scopedHandler(decoded(isProjectScriptsFolder), devServers),
      saveScripts: scopedHandler(decoded(isSaveProjectScriptsInput), devServers),
    },
  };
}

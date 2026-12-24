import {
  isOpenTerminalInput,
  isResizeTerminalInput,
  isShownTerminalInput,
  isTerminalSessionRef,
  isWriteTerminalInput,
} from "@codebot/contracts/ipc";
import { sourceText } from "@codebot/i18n/source";
import { handler, type IpcGroupHandlers, payloadHandler } from "./define-ipc-group";

function decoded<Payload>(is: (value: unknown) => value is Payload): (value: unknown) => Payload {
  return (value) => {
    if (!is(value)) throw new Error("Invalid terminal request.");
    return value;
  };
}

export function terminalIpcHandlers(): Pick<IpcGroupHandlers, "terminal"> {
  const nothingOpen = async () => undefined;
  return {
    terminal: {
      open: payloadHandler(decoded(isOpenTerminalInput), () => {
        throw new Error(sourceText("error.project.terminalUnavailable"));
      }),
      write: payloadHandler(decoded(isWriteTerminalInput), nothingOpen),
      shown: payloadHandler(decoded(isShownTerminalInput), nothingOpen),
      resize: payloadHandler(decoded(isResizeTerminalInput), nothingOpen),
      kill: payloadHandler(decoded(isTerminalSessionRef), nothingOpen),
      reset: handler(nothingOpen),
    },
  };
}

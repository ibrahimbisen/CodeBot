import { isReadMemoryUsageInput, type ReadMemoryUsageInput } from "@codebot/contracts/ipc";
import { sourceText } from "@codebot/i18n/source";
import { handler, type IpcGroupHandlers, payloadHandler } from "./define-ipc-group";

function decodeReadMemoryUsageInput(value: unknown): ReadMemoryUsageInput {
  if (!isReadMemoryUsageInput(value)) throw new Error("Invalid memory use request.");
  return value;
}

function unavailable(): never {
  throw new Error(sourceText("error.app.memoryUsageUnavailable"));
}

export function memoryUsageIpcHandlers(): Pick<IpcGroupHandlers, "memoryUsage"> {
  return {
    memoryUsage: {
      read: payloadHandler(decodeReadMemoryUsageInput, unavailable),
      report: handler(unavailable),
    },
  };
}

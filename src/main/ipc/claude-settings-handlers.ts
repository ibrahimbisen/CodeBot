import {
  isClaudeDeleteFileInput,
  isClaudePluginCommandInput,
  isClaudeRemoveHookInput,
  isClaudeSaveFileInput,
  isClaudeSaveHookInput,
  isClaudeSetPluginEnabledInput,
  isClaudeSettingsProject,
  isClaudeSetValueInput,
} from "@codebot/contracts/ipc";
import { sourceText } from "@codebot/i18n/source";
import { type IpcGroupHandlers, payloadHandler } from "./define-ipc-group";

function decoded<Payload>(is: (value: unknown) => value is Payload): (value: unknown) => Payload {
  return (value) => {
    if (!is(value)) throw new Error("Invalid Claude settings request.");
    return value;
  };
}

function unavailable(): never {
  throw new Error(sourceText("error.provider.claudeSettingsUnavailable"));
}

export function claudeSettingsIpcHandlers(): Pick<IpcGroupHandlers, "claudeSettings"> {
  return {
    claudeSettings: {
      get: payloadHandler(decoded(isClaudeSettingsProject), unavailable),
      plugins: payloadHandler(decoded(isClaudeSettingsProject), unavailable),
      saveHook: payloadHandler(decoded(isClaudeSaveHookInput), unavailable),
      removeHook: payloadHandler(decoded(isClaudeRemoveHookInput), unavailable),
      setValue: payloadHandler(decoded(isClaudeSetValueInput), unavailable),
      setPluginEnabled: payloadHandler(decoded(isClaudeSetPluginEnabledInput), unavailable),
      pluginCommand: payloadHandler(decoded(isClaudePluginCommandInput), unavailable),
      saveFile: payloadHandler(decoded(isClaudeSaveFileInput), unavailable),
      deleteFile: payloadHandler(decoded(isClaudeDeleteFileInput), unavailable),
    },
  };
}

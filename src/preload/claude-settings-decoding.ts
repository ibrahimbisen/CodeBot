import { isClaudePluginCommandResult, isClaudePluginsState, isClaudeSettingsOverview } from "@codebot/contracts/ipc";
import { guardedDecoder } from "@codebot/contracts/ipc-decoding";

export const decodeClaudeSettingsOverview = guardedDecoder(isClaudeSettingsOverview, "Claude settings");
export const decodeClaudePluginsState = guardedDecoder(isClaudePluginsState, "Claude plugins");
export const decodeClaudePluginCommandResult = guardedDecoder(isClaudePluginCommandResult, "Claude plugin result");

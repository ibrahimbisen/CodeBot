import {
  isRemoteDevServerPage,
  isRemoteTerminal,
  isRemoteTerminalInputWritten,
  isRemoteTerminalList,
  isRemoteTerminalOutput,
  isRemoteToolsPolicy,
} from "@codebot/contracts/ipc";
import { guardedDecoder } from "@codebot/contracts/ipc-decoding";

export const decodeRemoteToolsPolicy = guardedDecoder(isRemoteToolsPolicy, "remote tools policy");
export const decodeRemoteTerminal = guardedDecoder(isRemoteTerminal, "remote terminal");
export const decodeRemoteTerminalList = guardedDecoder(isRemoteTerminalList, "remote terminal list");
export const decodeRemoteTerminalOutput = guardedDecoder(isRemoteTerminalOutput, "remote terminal output");
export const decodeRemoteTerminalInputWritten = guardedDecoder(
  isRemoteTerminalInputWritten,
  "remote terminal input answer",
);
export const decodeRemoteDevServerPage = guardedDecoder(isRemoteDevServerPage, "dev server page");

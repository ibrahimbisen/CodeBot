import { isTerminalData, isTerminalExit, isTerminalSession } from "@codebot/contracts/ipc";
import { guardedDecoder } from "@codebot/contracts/ipc-decoding";

export const decodeTerminalSession = guardedDecoder(isTerminalSession, "terminal session");
export const decodeTerminalData = guardedDecoder(isTerminalData, "terminal output");
export const decodeTerminalExit = guardedDecoder(isTerminalExit, "terminal exit");

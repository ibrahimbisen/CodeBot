import {
  isDevServer,
  isDevServerList,
  isDevServerLogs,
  isDevServerOutput,
  isDevServersChanged,
  isProjectScripts,
} from "@codebot/contracts/ipc";
import { guardedDecoder } from "@codebot/contracts/ipc-decoding";

export const decodeDevServer = guardedDecoder(isDevServer, "dev server");
export const decodeDevServerList = guardedDecoder(isDevServerList, "dev server list");
export const decodeDevServerLogs = guardedDecoder(isDevServerLogs, "dev server output");
export const decodeDevServersChanged = guardedDecoder(isDevServersChanged, "dev server list");
export const decodeDevServerOutput = guardedDecoder(isDevServerOutput, "dev server output");
export const decodeProjectScripts = guardedDecoder(isProjectScripts, "project scripts");

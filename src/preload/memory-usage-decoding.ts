import { isMemoryUsage, isMemoryUsageReport } from "@codebot/contracts/ipc";
import { guardedDecoder } from "@codebot/contracts/ipc-decoding";

export const decodeMemoryUsage = guardedDecoder(isMemoryUsage, "memory use");
export const decodeMemoryUsageReport = guardedDecoder(isMemoryUsageReport, "memory report");

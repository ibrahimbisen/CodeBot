import {
  isAgentThreadOpeningSettings,
  isReplyRuleSettings,
  isTurnStepDetails,
  isWorkingStyleSettings,
} from "@codebot/contracts/ipc";
import { guardedDecoder } from "@codebot/contracts/ipc-decoding";

export const decodeReplyRuleFromHost = guardedDecoder(isReplyRuleSettings, "reply rule response");
export const decodeWorkingStyleFromHost = guardedDecoder(isWorkingStyleSettings, "working style response");
export const decodeThreadOpeningFromHost = guardedDecoder(isAgentThreadOpeningSettings, "thread opening response");
export const decodeTurnStepDetailsFromHost = guardedDecoder(isTurnStepDetails, "turn step details response");

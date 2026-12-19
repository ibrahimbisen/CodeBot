import {
  EMPTY_PEOPLE_ACCESS,
  EMPTY_PEOPLE_DIRECTORY,
  EMPTY_SERVER_INVITATIONS,
  emptyChatInvitationList,
  parseAllowNewPeople,
  parseChatInvitationAccept,
  parseChatInvitationDecline,
  parseChatInvitationSeen,
  parseChatInvitationUnblock,
  parsePersonAccess,
  parseServerInvitation,
} from "@codebot/contracts/chat-invitations";
import { sourceText } from "@codebot/i18n/source";
import { handler, type IpcGroupHandlers, payloadHandler } from "./define-ipc-group";

export function chatInvitationIpcHandlers(): Pick<IpcGroupHandlers, "chatInvitations"> {
  return {
    chatInvitations: {
      directory: handler(async () => ({ ...EMPTY_PEOPLE_DIRECTORY })),
      access: handler(async () => ({ ...EMPTY_PEOPLE_ACCESS })),
      setAccess: payloadHandler(parsePersonAccess, () =>
        Promise.reject(new Error(sourceText("error.chat.serverTooOld"))),
      ),
      setAllowNew: payloadHandler(parseAllowNewPeople, () =>
        Promise.reject(new Error(sourceText("error.chat.serverTooOld"))),
      ),
      list: handler(async () => emptyChatInvitationList()),
      seen: payloadHandler(parseChatInvitationSeen, async () => undefined),
      accept: payloadHandler(parseChatInvitationAccept, () =>
        Promise.reject(new Error(sourceText("error.chat.serverTooOld"))),
      ),
      decline: payloadHandler(parseChatInvitationDecline, async () => undefined),
      blocks: handler(async () => ({ people: [] })),
      unblock: payloadHandler(parseChatInvitationUnblock, async () => undefined),
      server: payloadHandler(parseServerInvitation, (input) =>
        input.action === "list"
          ? Promise.resolve({ ...EMPTY_SERVER_INVITATIONS })
          : Promise.reject(new Error(sourceText("error.chat.serverTooOld"))),
      ),
    },
  };
}

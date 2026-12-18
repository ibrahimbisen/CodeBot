import { defineMessages } from "../../../message";

export const messages = defineMessages("error.chat", {
  "error.chat.serverTooOld": "This server does not support group chats. Update CodeBot on the computer that runs it.",
  "error.chat.remoteFailed": "The server could not finish this chat action. Try again.",
  "error.chat.peopleStale": "Someone else changed the people of this chat. Check the list and save again.",
  "error.chat.unknownPerson": "One of these people is not a member of this server.",
  "error.chat.peopleManage": "Only the owner or an admin of this server can add people to a chat that has only agents.",
  "error.chat.peopleLimit": "A group chat can have at most {limit} people.",
  "error.chat.positionInvalid": "The start point of a person in this chat is not valid.",
  "error.chat.notInChat": "You are not in this chat.",
  "error.chat.peopleEmpty": "A group chat needs at least one person.",
  "error.chat.mentionUnknown": "One of the mentioned people is not in this chat.",
  "error.chat.agentNoAccess": "You have no access to this agent. Ask the owner of the server to let you chat with it.",
  "error.chat.agentsBusy":
    "An agent works in this chat. Wait until it stops, or show the earlier messages to the new people.",
  "error.chat.offline": "This computer is offline. Try again when it is back.",
});

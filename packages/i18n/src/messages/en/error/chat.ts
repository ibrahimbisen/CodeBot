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
  "error.chat.inviteEmail": "Enter a complete email address.",
  "error.chat.inviteManage": "Only the owner or an admin of this server who is in this chat can invite people to it.",
  "error.chat.inviteNotPublished": "Publish this server first. Then you can invite people.",
  "error.chat.inviteIsMember": "This person is already on the server. Pick them in the list of people.",
  "error.chat.inviteLimit": "This chat has too many open invitations. Remove one first.",
  "error.chat.guestHostUpdate":
    "Update CodeBot on {computer} first. The app there is too old to keep a guest inside one chat, so no invitation was made.",
  "error.chat.guestAppUpdate": "Update CodeBot on this computer to open this chat. This version is too old for it.",
  "error.chat.guestInChat": "This person is already in this chat.",
  "error.chat.guestSelf": "This is your own email address.",
  "error.chat.guestUnavailable": "CodeBot on this computer cannot open a chat for guests now. Try again later.",
  "error.chat.guestOffline": "The chat could not go online for guests, so no invitation was made. {reason}",
  "error.chat.guestNotFound": "This guest is not in the chat any more.",
  "error.chat.guestAgentsOwner": "Only the owner of this computer can let guests ask the agents.",
  "error.chat.guestNoAgents": "Guests cannot ask the agents in this chat.",
  "error.chat.guestClosed": "You can use only this chat.",
  "error.chat.mentionUnknown": "One of the mentioned people is not in this chat.",
  "error.chat.agentNoAccess": "You have no access to this agent. Ask the owner of the server to let you chat with it.",
  "error.chat.agentsBusy":
    "An agent works in this chat. Wait until it stops, or show the earlier messages to the new people.",
  "error.chat.offline": "This computer is offline. Try again when it is back.",
});

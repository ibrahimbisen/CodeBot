import { defineMessages } from "../../message";

export const messages = defineMessages("people", {
  "people.search.label": "Type a name or email",
  "people.search.invite": "Invite {email}",
  "people.search.getsInvite": "Gets a link",
  "people.search.alreadyIn": "This person is already in this chat.",
  "people.search.alreadyMember": "This person is already on this server.",
  "people.search.none": "Nobody you know matches. Type the full email to invite someone.",
  "people.search.suggestions": "Suggestions",
  "people.search.start": "Type an email to invite the first person.",
  "people.publish.title": "Publish this server first",
  "people.publish.description":
    "An invited person can only connect when this server is published. It is not published now.",
  "people.publish.action": "Publish server",
  "people.publish.needed": "Publish this server to invite people.",
  "people.publish.offline": "This server is offline. You can invite people when it is back.",
});

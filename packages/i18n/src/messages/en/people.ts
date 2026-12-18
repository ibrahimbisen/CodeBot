import { defineMessages } from "../../message";

export const messages = defineMessages("people", {
  "people.search.label": "Type a name or email",
  "people.search.invite": "Invite {email}",
  "people.search.getsInvite": "Gets a link",
  "people.search.alreadyIn": "This person is already in this chat.",
  "people.search.alreadyMember": "This person is already on this server.",
  "people.search.none": "Nobody found. Type their full email to invite them.",
  "people.search.suggestions": "Suggestions",
  "people.search.start": "Type an email to invite the first person.",
  "people.contacts.suggest": "Suggest from my contacts",
  "people.contacts.denied":
    "CodeBot cannot read your contacts. To allow it, open System Settings, then Privacy & Security, then Contacts, and turn on CodeBot.",
  "people.contacts.note": "Contacts stay on this Mac. Only the email you pick goes into the invitation.",
  "people.share.action": "Share…",
  "people.share.messages": "Messages",
  "people.share.mail": "Mail",
  "people.share.subject": "Your CodeBot invitation",
  "people.share.text": "I invited you to join {name} on CodeBot. Open this link to join: {link}",
  "people.share.failed": "Could not open the app. Use Copy link and send it yourself.",
  "people.publish.title": "Publish this server first",
  "people.publish.description":
    "An invited person can only connect when this server is published. It is not published now.",
  "people.publish.action": "Publish server",
  "people.publish.needed": "Publish this server to invite people.",
  "people.publish.offline": "This server is offline. You can invite people when it is back.",
});

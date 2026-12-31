import { defineMessages } from "../../../message";

export const messages = defineMessages("error.project", {
  "error.project.serverTooOld": "This server does not support projects. Update CodeBot on the computer that runs it.",
  "error.project.remoteFailed": "The server could not finish this project action. Try again.",
  "error.project.replyUnsupported": "This server cannot share reply settings. Update the server.",
  "error.project.replyFailed": "The server could not save the reply rule. Try again.",
  "error.project.workingStyleUnsupported": "This server does not have the working style setting. Update the server.",
  "error.project.workingStyleInvalid": "The working style must be a text of at most 8,000 characters.",
  "error.project.threadOpeningUnsupported":
    "This server does not have the setting for opening threads. Update the server.",
  "error.project.threadOpeningInvalid": "Choose when agents may open threads.",
  "error.project.notFound": "This project no longer exists.",
  "error.project.archived": "This project is archived. Restore it first.",
  "error.project.nameRequired": "Give the project a name.",
  "error.project.limit": "You have the maximum number of projects ({limit}). Delete a project first.",
  "error.project.agentLimit": "A project can have at most {limit} agents.",
  "error.project.agentRequired": "A project needs at least one agent.",
  "error.project.agentNotFound": "This agent is not part of the project.",
  "error.project.agentNameRequired": "Give the agent a name.",
  "error.project.runtimeProviderMismatch":
    "A chat can use another model of the provider of its agent. For another provider, start the chat with an agent of that provider.",
  "error.project.chatNotFound": "This chat no longer exists.",
  "error.project.cursorInvalid": "This part of the chat list is no longer valid. Load the chats again.",
  "error.project.folderMissing": "This folder does not exist.",
  "error.project.folderProtected": "CodeBot cannot use this folder. Choose a different folder.",
  "error.project.workspaceOutside":
    "The workspace of a project agent must be a project folder or a folder in one. Choose a different folder.",
  "error.project.mainFolderMissing":
    "The main folder of this project is missing: {path}. Restore the folder or choose a new main folder.",
  "error.project.ownerOnly": "Only the person who created this project can use it.",
  "error.project.memberFolder": "Use a folder in your own project space on this server.",
  "error.project.providerOff":
    "{provider} is off in the project {project}. Turn it on in the project settings, or give the agent a model of a provider that is on.",
  "error.project.accountOff":
    "The {provider} account of this agent is off in the project {project}. Turn it on in the project settings, or choose another account.",
  "error.project.providerUseInvalid": "These project provider settings are not valid. Open the project settings again.",
  "error.project.memberOpenAccess":
    "Only an owner or admin can give a project access to files outside its folders on this computer.",
  "error.project.terminalUnavailable": "Terminals are not available in this version of the app.",
  "error.project.devServersUnavailable":
    "Dev servers and project scripts are not available in this version of the app.",
  "error.project.sharingOwnerOnly":
    "Only the project owner or a server admin can change who this project is shared with.",
  "error.project.sharingStale": "Someone else changed the sharing of this project. Check the list and save again.",
  "error.project.sharingNeedsTrust":
    "People who can chat can make these agents run commands on this computer. Confirm that you trust them, or set the folder lock to Strict or Normal first.",
  "error.project.sharingUnknownMember":
    "One of these people is not a member of this server, or is an owner or admin who already has access.",
  "error.project.sharingUnknownChat": "One of the selected chats no longer exists. Open the list again.",
  "error.project.sharingManageNeedsAllChats":
    'A person who can manage a project sees all its chats. Choose "All chats", or a lower level.',
  "error.project.sharingNotShared": "This project is not shared with you by name, so you cannot leave it.",
  "error.project.chatNotShared": "This chat is not shared with you.",
  "error.project.externalToolsClosed":
    "This agent uses connected tools or the browser of the owner, and your share does not allow them. Ask the owner to remove the tools or to give you all chats.",
  "error.project.sharingLimit": "A project can be shared with at most {limit} people.",
  "error.project.sharingEntryChatLimit": "One person can have at most {limit} picked chats in a project.",
  "error.project.sharingProjectChatLimit":
    "A project can have at most {limit} picked and hidden chats over all people together.",
  "error.project.sharingChatLimit":
    'You started too many chats in this project. Ask the owner to delete old chats, or to choose "All chats".',
});

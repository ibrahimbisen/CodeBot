import {
  type ConversationMessageSender,
  IPC_ENDPOINTS,
  isProjectActivityList,
  isProjectChat,
  isProjectChatSearchPage,
  isProjectChatsPage,
  isProjectDetail,
  isProjectFolderChange,
  isProjectShareChatsPage,
  isProjectSharing,
  isProjectSummary,
  isProjectSummaryList,
  LOCAL_SERVER_ID,
  type ProjectFolderChoice,
  type ProjectSharingOperations,
} from "@codebot/contracts/ipc";
import { guardedDecoder } from "@codebot/contracts/ipc-decoding";
import {
  PROJECT_SHARING_CAPABILITY,
  PROJECT_SHARING_ROUTES,
  type ProjectSharingOperation,
} from "@codebot/contracts/team-protocol/project-sharing-v1";
import {
  PROJECT_AGENT_PLACEMENT_CAPABILITY,
  PROJECT_PROVIDER_USE_CAPABILITY,
  PROJECTS_V1_CAPABILITY,
  PROJECTS_V1_ROUTES,
  type ProjectsV1Operation,
} from "@codebot/contracts/team-protocol/projects-v1";
import type { AppTranslate } from "@codebot/i18n";
import { sourceText } from "@codebot/i18n/source";
import type { Effect } from "effect";
import type { BrowserWindow } from "electron";
import { runCauseEffect } from "../../backend/effect-boundary";
import type { ProjectOperations } from "../../backend/projects/project-operations";
import { rememberChosenPath, resolveFileGrantOrChosen } from "../file-grants";
import { pickFolder } from "../folder-dialog";
import type { ResponseDecoder } from "../remote-host-decoding";
import type { RemoteRequestInit } from "../remote-server-client";
import type { RemoteWorkflowError } from "../remote-service-effects";
import { sendToRenderer } from "../renderer-ipc";
import { eventPayloadHandler, type IpcGroupHandlers } from "./define-ipc-group";
import {
  parseChooseProjectFolder,
  parseCreateProject,
  parseCreateProjectAgent,
  parseListProjectChats,
  parseListProjectShareChats,
  parseProjectAgentRef,
  parseProjectChatRef,
  parseProjectFolder,
  parseProjectId,
  parseSearchProjectChats,
  parseSetProjectAgentWorkspace,
  parseSetProjectChatArchived,
  parseSetProjectChatPinned,
  parseSetProjectChatRuntime,
  parseSetProjectProviderUse,
  parseSetProjectSharing,
  parseStartProjectChat,
  parseUpdateProject,
  parseUpdateProjectAgent,
} from "./project-inputs";
import { scopedEventHandler, scopedHandler, scopedQueryHandler } from "./scoped-handler";

interface ProjectRemoteServers {
  supportsCapability(
    serverId: string,
    capability:
      | typeof PROJECTS_V1_CAPABILITY
      | typeof PROJECT_AGENT_PLACEMENT_CAPABILITY
      | typeof PROJECT_PROVIDER_USE_CAPABILITY
      | typeof PROJECT_SHARING_CAPABILITY,
  ): boolean;
  request<T>(
    serverId: string,
    path: string,
    decoder: ResponseDecoder<T>,
    init?: RemoteRequestInit,
  ): Effect.Effect<T, RemoteWorkflowError>;
}

const decodeSummary = guardedDecoder(isProjectSummary, "project response");
const decodeSummaries = guardedDecoder(isProjectSummaryList, "projects response");
const decodeDetail = guardedDecoder(isProjectDetail, "project detail response");
const decodeFolderChange = guardedDecoder(isProjectFolderChange, "project folder response");
const decodeChat = guardedDecoder(isProjectChat, "project chat response");
const decodeChatsPage = guardedDecoder(isProjectChatsPage, "project chats response");
const decodeSearchPage = guardedDecoder(isProjectChatSearchPage, "project chat search response");
const decodeActivity = guardedDecoder(isProjectActivityList, "project activity response");
const decodeSharing = guardedDecoder(isProjectSharing, "project sharing response");
const decodeShareChats = guardedDecoder(isProjectShareChatsPage, "project share chats response");
const decodeNothing = (): void => undefined;

export interface ProjectIpcDependencies {
  projects: ProjectOperations;
  projectSharing?: ProjectSharingOperations;
  remoteServers: ProjectRemoteServers;
  sender: () => ConversationMessageSender | undefined;
  getMainWindow: () => BrowserWindow | null;
  translate: AppTranslate;
}

export function projectIpcHandlers({
  projects,
  projectSharing,
  remoteServers,
  sender,
  getMainWindow,
  translate,
}: ProjectIpcDependencies): Pick<IpcGroupHandlers, "projects"> {
  function remote<T>(
    serverId: string,
    operation: ProjectsV1Operation,
    decoder: ResponseDecoder<T>,
    input?: unknown,
  ): Promise<T> {
    if (!remoteServers.supportsCapability(serverId, PROJECTS_V1_CAPABILITY))
      throw new Error(sourceText("error.project.serverTooOld"));
    return runCauseEffect(
      remoteServers.request(serverId, PROJECTS_V1_ROUTES[operation], decoder, {
        method: "POST",
        body: input === undefined ? {} : { input },
      }),
    );
  }

  function localSharing(): ProjectSharingOperations {
    if (!projectSharing) throw new Error(sourceText("error.project.serverTooOld"));
    return projectSharing;
  }

  function remoteSharing<T>(
    serverId: string,
    operation: ProjectSharingOperation,
    decoder: ResponseDecoder<T>,
    input: unknown,
  ): Promise<T> {
    if (!remoteServers.supportsCapability(serverId, PROJECT_SHARING_CAPABILITY))
      throw new Error(sourceText("error.project.serverTooOld"));
    return runCauseEffect(
      remoteServers.request(serverId, PROJECT_SHARING_ROUTES[operation], decoder, { method: "POST", body: { input } }),
    );
  }

  function sharingChanged(projectId: string): void {
    sendToRenderer(getMainWindow(), IPC_ENDPOINTS.projects.sharingChanged, { serverId: LOCAL_SERVER_ID, projectId });
  }

  return {
    projects: {
      list: scopedQueryHandler({
        local: () => projects.list(),
        remote: (serverId) => remote(serverId, "list", decodeSummaries),
      }),
      get: scopedHandler(parseProjectId, {
        local: (projectId) => runCauseEffect(projects.get(projectId)),
        remote: (input, serverId) => remote(serverId, "get", decodeDetail, input),
      }),
      create: scopedHandler(parseCreateProject, {
        local: (input) => runCauseEffect(projects.create(input, sender()?.id ?? null)),
        remote: (input, serverId) => remote(serverId, "create", decodeDetail, input),
      }),
      update: scopedHandler(parseUpdateProject, {
        local: (input) => runCauseEffect(projects.update(input)),
        remote: (input, serverId) => remote(serverId, "update", decodeDetail, input),
      }),
      setProviderUse: scopedHandler(parseSetProjectProviderUse, {
        local: (input) => runCauseEffect(projects.setProviderUse(input)),
        remote: (input, serverId) => {
          if (!remoteServers.supportsCapability(serverId, PROJECT_PROVIDER_USE_CAPABILITY))
            throw new Error(sourceText("error.project.serverTooOld"));
          return remote(serverId, "setProviderUse", decodeDetail, input);
        },
      }),
      archive: scopedHandler(parseProjectId, {
        local: (projectId) => runCauseEffect(projects.archive(projectId)),
        remote: (input, serverId) => remote(serverId, "archive", decodeSummary, input),
      }),
      restore: scopedHandler(parseProjectId, {
        local: (projectId) => runCauseEffect(projects.restore(projectId)),
        remote: (input, serverId) => remote(serverId, "restore", decodeSummary, input),
      }),
      delete: scopedHandler(parseProjectId, {
        local: (projectId) => runCauseEffect(projects.delete(projectId)),
        remote: (input, serverId) => remote(serverId, "delete", decodeNothing, input),
      }),
      chooseFolder: eventPayloadHandler(
        parseChooseProjectFolder,
        async (event, { projectId }): Promise<ProjectFolderChoice> => {
          const project = projectId === undefined ? null : projects.find(projectId);
          if (projectId !== undefined && !project) throw new Error(sourceText("error.project.notFound"));
          const picked = await pickFolder(getMainWindow(), {
            title: project
              ? translate("project.dialog.addFolder", { project: project.name })
              : translate("project.dialog.chooseMainFolder"),
            properties: ["openDirectory", "createDirectory"],
            ...(project ? { defaultPath: project.mainFolder } : {}),
          });
          if (picked === undefined) return { outcome: "cancelled" };
          rememberChosenPath(event.sender, picked);
          const choice = await runCauseEffect(projects.checkFolder(picked));
          if (choice.outcome !== "cancelled") rememberChosenPath(event.sender, choice.path);
          return choice;
        },
      ),
      addFolder: scopedEventHandler(parseProjectFolder, {
        local: (input, event) =>
          runCauseEffect(projects.addFolder({ ...input, path: resolveFileGrantOrChosen(event.sender.id, input.path) })),
        remote: (input, serverId) => remote(serverId, "addFolder", decodeFolderChange, input),
      }),
      removeFolder: scopedHandler(parseProjectFolder, {
        local: (input) => runCauseEffect(projects.removeFolder(input)),
        remote: (input, serverId) => remote(serverId, "removeFolder", decodeFolderChange, input),
      }),
      createAgent: scopedHandler(parseCreateProjectAgent, {
        local: (input) => runCauseEffect(projects.createAgent(input)),
        remote: (input, serverId) => remote(serverId, "createAgent", decodeDetail, input),
      }),
      updateAgent: scopedHandler(parseUpdateProjectAgent, {
        local: (input) => runCauseEffect(projects.updateAgent(input)),
        remote: (input, serverId) => remote(serverId, "updateAgent", decodeDetail, input),
      }),
      addAgent: scopedHandler(parseProjectAgentRef, {
        local: (input) => runCauseEffect(projects.addAgent(input)),
        remote: (input, serverId) => {
          if (!remoteServers.supportsCapability(serverId, PROJECT_AGENT_PLACEMENT_CAPABILITY))
            throw new Error(sourceText("error.project.serverTooOld"));
          return remote(serverId, "addAgent", decodeDetail, input);
        },
      }),
      setAgentWorkspace: scopedHandler(parseSetProjectAgentWorkspace, {
        local: (input) => runCauseEffect(projects.setAgentWorkspace(input)),
        remote: (input, serverId) => {
          if (!remoteServers.supportsCapability(serverId, PROJECT_AGENT_PLACEMENT_CAPABILITY))
            throw new Error(sourceText("error.project.serverTooOld"));
          return remote(serverId, "setAgentWorkspace", decodeDetail, input);
        },
      }),
      removeAgent: scopedHandler(parseProjectAgentRef, {
        local: (input) => runCauseEffect(projects.removeAgent(input)),
        remote: (input, serverId) => remote(serverId, "removeAgent", decodeDetail, input),
      }),
      listChats: scopedHandler(parseListProjectChats, {
        local: (input) => projects.listChats(input),
        remote: (input, serverId) => remote(serverId, "listChats", decodeChatsPage, input),
      }),
      getChat: scopedHandler(parseProjectChatRef, {
        local: (input) => projects.getChat(input),
        remote: (input, serverId) => remote(serverId, "getChat", decodeChat, input),
      }),
      searchChats: scopedHandler(parseSearchProjectChats, {
        local: (input) => projects.searchChats(input),
        remote: (input, serverId) => remote(serverId, "searchChats", decodeSearchPage, input),
      }),
      startChat: scopedHandler(parseStartProjectChat, {
        local: (input) => runCauseEffect(projects.startChat(input, sender())),
        remote: (input, serverId) => remote(serverId, "startChat", decodeChat, input),
      }),
      setChatArchived: scopedHandler(parseSetProjectChatArchived, {
        local: (input) => runCauseEffect(projects.setChatArchived(input)),
        remote: (input, serverId) => remote(serverId, "setChatArchived", decodeChat, input),
      }),
      setChatPinned: scopedHandler(parseSetProjectChatPinned, {
        local: (input) => projects.setChatPinned(input),
        remote: (input, serverId) => remote(serverId, "setChatPinned", decodeChat, input),
      }),
      setChatRuntime: scopedHandler(parseSetProjectChatRuntime, {
        local: (input) => runCauseEffect(projects.setChatRuntime(input)),
        remote: (input, serverId) => remote(serverId, "setChatRuntime", decodeChat, input),
      }),
      listActivity: scopedQueryHandler({
        local: () => projects.listActivity(),
        remote: (serverId) => remote(serverId, "listActivity", decodeActivity),
      }),
      getSharing: scopedHandler(parseProjectId, {
        local: (projectId) => localSharing().getSharing(projectId),
        remote: (projectId, serverId) => remoteSharing(serverId, "getSharing", decodeSharing, { projectId }),
      }),
      setSharing: scopedHandler(parseSetProjectSharing, {
        local: async (input) => {
          const sharing = await localSharing().setSharing(input);
          sharingChanged(input.projectId);
          return sharing;
        },
        remote: (input, serverId) => remoteSharing(serverId, "setSharing", decodeSharing, input),
      }),
      listShareChats: scopedHandler(parseListProjectShareChats, {
        local: (input) => localSharing().listShareChats(input),
        remote: (input, serverId) => remoteSharing(serverId, "listShareChats", decodeShareChats, input),
      }),
      leave: scopedHandler(parseProjectId, {
        local: (projectId) => localSharing().leave(projectId),
        remote: (projectId, serverId) => remoteSharing(serverId, "leave", decodeNothing, { projectId }),
      }),
    },
  };
}

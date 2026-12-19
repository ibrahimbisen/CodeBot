import { isIdentifier } from "../ipc-bounded-values";
import { isDynamicRecord } from "../runtime-values";
import { adminRoute, fields, type OptionalRouteCodec } from "./admin-wire";
import { type ProjectsWireEvent, projectsPayload, projectsWireEvent } from "./projects-v1";

export const PROJECT_SHARING_CAPABILITY = "project-sharing-v1";

export const PROJECT_SHARING_ROUTES = {
  getSharing: "/v1/projects/sharing/get",
  setSharing: "/v1/projects/sharing/set",
  listShareChats: "/v1/projects/sharing/chats",
  leave: "/v1/projects/sharing/leave",
} as const;

export type ProjectSharingOperation = keyof typeof PROJECT_SHARING_ROUTES;

const request = fields({ input: projectsPayload });

export const PROJECT_SHARING_CODECS: ReadonlyMap<string, OptionalRouteCodec> = new Map(
  Object.values(PROJECT_SHARING_ROUTES).map((path) => [path, adminRoute(request, projectsPayload)]),
);

export interface ProjectSharingEvent {
  type: "project-sharing-changed";
  projectId: string;
}

export function projectSharingChangedEvent(value: unknown): ProjectSharingEvent | null {
  if (!isDynamicRecord(value) || value.type !== "project-sharing-changed") return null;
  if (!isIdentifier(value.projectId)) throw new Error("Invalid project sharing event.");
  return { type: "project-sharing-changed", projectId: value.projectId };
}

/** A project event of a joined server: the three project events and the change of a share. */
export type RemoteProjectEvent = ProjectsWireEvent | ProjectSharingEvent;

export function remoteProjectEvent(value: unknown): RemoteProjectEvent | null {
  return projectsWireEvent(value) ?? projectSharingChangedEvent(value);
}

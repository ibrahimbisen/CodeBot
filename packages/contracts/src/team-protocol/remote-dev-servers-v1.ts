import {
  type AdminDecoder,
  adminRoute,
  boolean,
  count,
  empty,
  fields,
  identifier,
  list,
  nullable,
  type OptionalRouteCodec,
  oneOf,
  string,
} from "./admin-wire";

export const REMOTE_DEV_SERVERS_CAPABILITY = "remote-dev-servers-v1";

export const REMOTE_DEV_SERVERS_ROUTES = {
  list: "/v1/dev-servers/list",
  start: "/v1/dev-servers/start",
  stop: "/v1/dev-servers/stop",
  restart: "/v1/dev-servers/restart",
  remove: "/v1/dev-servers/remove",
  logs: "/v1/dev-servers/logs",
  setPath: "/v1/dev-servers/set-path",
  open: "/v1/dev-servers/open",
  scripts: "/v1/dev-servers/scripts",
  saveScripts: "/v1/dev-servers/scripts/save",
} as const;

const path = string(4_096);
const server: AdminDecoder = fields({
  id: identifier,
  name: string(320),
  command: string(16_000),
  cwd: path,
  status: oneOf("starting", "running", "exited", "failed", "stopped"),
  pid: nullable(count),
  ports: list(count, 64),
  startedAt: count,
  exitCode: nullable(count),
  agentId: nullable(string(200)),
  scriptId: nullable(string(64)),
  path: nullable(string(8_000)),
});
const reference = fields({ id: identifier });
const scripts: AdminDecoder = fields({
  scripts: list(
    fields({
      id: string(64),
      name: string(120),
      command: string(8_000),
      runAs: oneOf("terminal", "server"),
    }),
    30,
  ),
  setupScriptId: nullable(string(64)),
  runSetupOnNewChat: boolean,
});

export const REMOTE_DEV_SERVERS_CODECS: ReadonlyMap<string, OptionalRouteCodec> = new Map([
  [REMOTE_DEV_SERVERS_ROUTES.list, adminRoute(empty, fields({ servers: list(server, 256) }))],
  [
    REMOTE_DEV_SERVERS_ROUTES.start,
    adminRoute(fields({ cwd: path, command: string(4_000) }, { name: string(80), scriptId: string(64) }), server),
  ],
  [REMOTE_DEV_SERVERS_ROUTES.stop, adminRoute(reference, server)],
  [REMOTE_DEV_SERVERS_ROUTES.restart, adminRoute(reference, server)],
  [REMOTE_DEV_SERVERS_ROUTES.remove, adminRoute(reference, empty)],
  [REMOTE_DEV_SERVERS_ROUTES.logs, adminRoute(reference, fields({ id: identifier, text: string(131_072) }))],
  [REMOTE_DEV_SERVERS_ROUTES.setPath, adminRoute(fields({ id: identifier, path: string(2_000) }), server)],
  [
    REMOTE_DEV_SERVERS_ROUTES.open,
    adminRoute(
      fields({ id: identifier, port: count }, { agentId: identifier, threadId: identifier }),
      fields({ tabId: identifier }),
    ),
  ],
  [REMOTE_DEV_SERVERS_ROUTES.scripts, adminRoute(fields({ folder: path }), scripts)],
  [REMOTE_DEV_SERVERS_ROUTES.saveScripts, adminRoute(fields({ folder: path, scripts }), scripts)],
]);

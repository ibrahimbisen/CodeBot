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
  string,
} from "./admin-wire";

export const REMOTE_TERMINALS_CAPABILITY = "remote-terminals-v1";

export const REMOTE_TERMINALS_ROUTES = {
  open: "/v1/terminals/open",
  list: "/v1/terminals/list",
  output: "/v1/terminals/output",
  input: "/v1/terminals/input",
  resize: "/v1/terminals/resize",
  close: "/v1/terminals/close",
} as const;

const path = string(4_096);
const terminal: AdminDecoder = fields({
  id: identifier,
  shell: string(4_096),
  cwd: path,
  startedAt: count,
  running: boolean,
});

export const REMOTE_TERMINALS_CODECS: ReadonlyMap<string, OptionalRouteCodec> = new Map([
  [
    REMOTE_TERMINALS_ROUTES.open,
    adminRoute(fields({ key: identifier, cwd: nullable(path), cols: count, rows: count }), terminal),
  ],
  [REMOTE_TERMINALS_ROUTES.list, adminRoute(empty, fields({ terminals: list(terminal, 64) }))],
  [
    REMOTE_TERMINALS_ROUTES.output,
    adminRoute(
      fields({ id: identifier, after: count, waitMs: count }),
      fields({
        data: string(262_144),
        from: count,
        next: count,
        inputSequence: count,
        running: boolean,
        exitCode: nullable(count),
      }),
    ),
  ],
  [
    REMOTE_TERMINALS_ROUTES.input,
    adminRoute(fields({ id: identifier, sequence: count, data: string(32_768) }), fields({ sequence: count })),
  ],
  [REMOTE_TERMINALS_ROUTES.resize, adminRoute(fields({ id: identifier, cols: count, rows: count }), empty)],
  [REMOTE_TERMINALS_ROUTES.close, adminRoute(fields({ id: identifier }), empty)],
]);

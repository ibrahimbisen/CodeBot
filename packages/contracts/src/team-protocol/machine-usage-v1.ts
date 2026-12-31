import {
  adminRoute,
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

export const MACHINE_USAGE_CAPABILITY = "machine-usage-v1";

export const MACHINE_USAGE_ROUTES = {
  usage: "/v1/host/machine/usage",
} as const;

export const MACHINE_USAGE_KINDS = ["agent", "shared", "other-agents", "app", "rest", "free"] as const;

export const MACHINE_USAGE_LIMITS = {
  whole: 10_000,
  parts: 4_096,
  programs: 3,
  name: 256,
} as const;

const agent = fields(
  { id: identifier, name: string(MACHINE_USAGE_LIMITS.name) },
  { avatarSeed: string(128), avatarHue: nullable(count), avatarColor: string(16) },
);

const division = nullable(
  fields(
    {
      parts: list(
        fields({
          kind: oneOf(...MACHINE_USAGE_KINDS),
          share: count,
          agents: list(agent, MACHINE_USAGE_LIMITS.parts),
        }),
        MACHINE_USAGE_LIMITS.parts,
      ),
    },
    {
      programs: list(fields({ name: string(MACHINE_USAGE_LIMITS.name), share: count }), MACHINE_USAGE_LIMITS.programs),
    },
  ),
);

export const MACHINE_USAGE_CODECS: ReadonlyMap<string, OptionalRouteCodec> = new Map([
  [
    MACHINE_USAGE_ROUTES.usage,
    adminRoute(empty, fields({ cpu: division, memory: division, memoryTotalBytes: nullable(count) })),
  ],
]);

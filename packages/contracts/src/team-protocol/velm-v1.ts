import { directJsonPayloadCodecs } from "./json-payload-codec";

/** The Velm boards of the host, read-only, for the phone. Needs an administrator. */
export const VELM_CAPABILITY = "velm-v1";

export const VELM_ROUTES = {
  /** `{}` gives `{ state, message }`; `state` is `disabled`, `stopped`, `starting`, `running` or `failed`. */
  status: "/v1/velm/status",
  /** `{}` gives `{ state, message, boards, spaces }`; a board is `{ id, title, items, modified, starred, trashed, space }`. */
  boards: "/v1/velm/boards",
  /** `{ id }` gives `{ kind: "image", mime, base64 }` (a picture of the board) or `{ kind: "empty" }`. */
  board: "/v1/velm/board",
} as const;

export type VelmOperation = keyof typeof VELM_ROUTES;

export const VELM_CODECS = directJsonPayloadCodecs(VELM_ROUTES);

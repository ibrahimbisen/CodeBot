import { createFileRoute } from "@tanstack/solid-router";
import { WEB_APPEARANCE_BOOT_SCRIPT } from "../../../../src/renderer/src/features/web-client/web-appearance-boot";
import { WEB_CLIENT_START_SCRIPT, webClientHeaders } from "../lib/web-client-csp";
import { webClientSignalUrls } from "../lib/web-client-signal";

export const Route = createFileRoute("/app")({
  head: () => ({
    meta: [{ title: "CodeBot web" }, { name: "robots", content: "noindex, nofollow" }],
    scripts: [{ children: WEB_CLIENT_START_SCRIPT }, { children: WEB_APPEARANCE_BOOT_SCRIPT }],
  }),
  headers: ({ ssr }) => webClientHeaders(ssr?.nonce, webClientSignalUrls()),
});

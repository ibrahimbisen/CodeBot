import { createFileRoute } from "@tanstack/solid-router";
import { webClientFrameResponse } from "../lib/web-client-csp";

export const Route = createFileRoute("/app-frame")({
  server: { handlers: { GET: webClientFrameResponse } },
});

import { readFileSync } from "node:fs";
import { join } from "node:path";
import type { Router } from "../http/router";
import { joinPage } from "../login/pages";

const SCRIPT = readFileSync(join(import.meta.dirname, "..", "join", "join-page.js"), "utf8");
const POLICY = [
  "default-src 'none'",
  "style-src 'unsafe-inline'",
  "script-src 'self'",
  "connect-src 'self'",
  "base-uri 'none'",
  "form-action 'none'",
  "frame-ancestors 'none'",
].join("; ");

function answer(body: string, type: string): Response {
  return new Response(body, {
    headers: {
      "Content-Type": `${type}; charset=utf-8`,
      "Cache-Control": "no-store",
      "Content-Security-Policy": POLICY,
      "Referrer-Policy": "no-referrer",
      "X-Content-Type-Options": "nosniff",
      "X-Frame-Options": "DENY",
      "X-Robots-Tag": "noindex",
    },
  });
}

export function registerJoinPage(router: Router): void {
  const html = joinPage();
  router.get("/join", () => answer(html, "text/html"));
  router.get("/join.js", () => answer(SCRIPT, "text/javascript"));
}

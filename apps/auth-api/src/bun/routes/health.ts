import { apiError, json } from "../http/responses";
import type { Router } from "../http/router";
import type { AccountServices } from "../services";

const SERVICE_NAME = "codebot-auth-api";
const WRITE_CHECK_INTERVAL_MS = 30_000;

export function registerHealthRoutes(router: Router, services: AccountServices): void {
  let lastWriteAt = 0;
  router.get("/health/live", () => json({ service: SERVICE_NAME, status: "ok" }));
  router.get("/health/ready", async () => {
    try {
      await services.database.prepare("SELECT 1 AS ready").first();
      // A sign-in must write, so a full or read-only disk is not ready. A failed write is tried again at the next check.
      const now = Date.now();
      if (now - lastWriteAt >= WRITE_CHECK_INTERVAL_MS) {
        await services.database
          .prepare(
            `INSERT INTO account_service_state(name, value, updated_at) VALUES ('ready_check', 'ok', ?)
             ON CONFLICT(name) DO UPDATE SET updated_at = excluded.updated_at`,
          )
          .bind(now)
          .run();
        lastWriteAt = now;
      }
      return json({ service: SERVICE_NAME, status: "ready" });
    } catch {
      return apiError(503, "service_not_ready", "The account service is not ready.");
    }
  });
  router.get("/.well-known/jwks.json", () =>
    Response.json(services.remote.publicJwks(), {
      headers: { "Cache-Control": "public, max-age=300", "X-Content-Type-Options": "nosniff" },
    }),
  );
}

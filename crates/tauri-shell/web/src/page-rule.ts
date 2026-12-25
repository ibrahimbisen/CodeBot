// The page rule of the app's windows (`Content-Security-Policy` in index.html and stopped.html): a window runs only the
// app's own files. A text of an agent, a web page or a file never becomes code in a window.
import type {} from "./tauri-global";

declare global {
  /** The settings of zod. It reads them when a module makes a schema. */
  var __zod_globalConfig: { jitless?: boolean } | undefined;
}

const REPORT_LIMIT = 20;

/** Call once per page, first: zod makes no code from text then, and the log tells what the rule stops. */
export function installPageRule(): void {
  globalThis.__zod_globalConfig = { jitless: true };
  let reports = 0;
  document.addEventListener("securitypolicyviolation", ({ blockedURI, effectiveDirective }) => {
    reports += 1;
    if (reports > REPORT_LIMIT) return;
    const blocked = { part: effectiveDirective, source: blockedURI.split(":", 1)[0] };
    void window.__TAURI__?.core.invoke("page_rule_blocked", blocked).catch(() => undefined);
  });
}

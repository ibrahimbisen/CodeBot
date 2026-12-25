import type { AppHandle } from "../server-connection-e2e/world";
import type { Step } from "./steps";

const PICTURE = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==";

export interface Answer {
  ok: boolean;
  text: string;
  shape: unknown;
  value: string;
  ms: number;
}

export const pageStep = (step: Step) => `async ({ server, picture, home }) => {
  const saved = ((window.joinedFeatures ??= {})[server] ??= home ? { home, folder: home + "/Plans" } : {});
  const started = Date.now();
  const tools = {
    picture: Uint8Array.from(atob(picture), (letter) => letter.charCodeAt(0)),
    id: () => crypto.randomUUID(),
    expect: (good, text) => { if (!good) throw new Error("wrong result: " + text); },
    loads: (url) => new Promise((done, failed) => {
      const image = new Image();
      image.onload = () => done();
      image.onerror = () => failed(new Error("the picture does not load: " + url));
      image.src = url;
    }),
    until: async (label, read, ok, ms = 40000) => {
      const end = Date.now() + ms;
      for (;;) {
        const value = await read();
        if (ok(value)) return value;
        if (Date.now() > end) throw new Error("no result: " + label + ": " + String(JSON.stringify(value)).slice(-500));
        await new Promise((done) => setTimeout(done, 250));
      }
    },
  };
  const named = (key) => (/[0-9a-f]{8}-[0-9a-f]{4}|^agent-/.test(key) ? "*" : key);
  const shape = (value, depth = 0) => {
    if (value === null || value === undefined) return null;
    if (Array.isArray(value)) return value.length > 0 && depth < 6 ? [shape(value[0], depth + 1)] : [];
    if (typeof value !== "object") return typeof value;
    return Object.fromEntries(Object.keys(value).sort().map((key) => [named(key), depth < 6 ? shape(value[key], depth + 1) : "object"]));
  };
  try {
    const value = await (${step.toString()})(window.codebot, server, saved, tools);
    const text = String(JSON.stringify(value)).slice(0, 6000);
    return { ok: true, text: "", shape: shape(value), value: text, ms: Date.now() - started };
  } catch (error) {
    return { ok: false, text: String(error?.message ?? error), shape: null, value: "", ms: Date.now() - started };
  }
}`;

export const watchPage = (app: AppHandle) =>
  app.call(`async () => {
    if (window.joinedErrors) return;
    window.joinedErrors = [];
    window.addEventListener("error", (event) => window.joinedErrors.push(String(event.message)));
    window.addEventListener("unhandledrejection", (event) => window.joinedErrors.push(String(event.reason)));
  }`);

export const pageErrors = (app: AppHandle) => app.call<string[]>(`async () => window.joinedErrors.splice(0)`);

export const runStep = (app: AppHandle, step: Step, server: string, home = "") =>
  app
    .call<Answer>(pageStep(step), { server, picture: PICTURE, home })
    .catch((error): Answer => ({ ok: false, text: String(error), shape: null, value: "", ms: 0 }));

export async function features(app: AppHandle, server: string): Promise<void> {
  for (const feature of ["routines", "channels"])
    await app.call(
      `async ({ feature, server }) => window.codebot.hostAdmin.setAdvancedFeature({ feature, enabled: true }, server)`,
      { feature, server },
    );
}

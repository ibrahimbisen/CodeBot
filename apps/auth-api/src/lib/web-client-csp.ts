import { CHAT_VISUAL_FRAME_SANDBOX, chatVisualFramePage } from "@codebot/contracts/chat-visual";
import { CODEBOT_SECURITY_HEADERS } from "./site-metadata";

export const WEB_CLIENT_PATH = "/app";
export const WEB_CLIENT_FRAME_PATH = "/app-frame";

export const WEB_CLIENT_START_SCRIPT = "globalThis.__zod_globalConfig={jitless:true}";

export function webClientHeaders(nonce: string | undefined, signalUrls: readonly string[]): Record<string, string> {
  const scripts = nonce ? `'self' 'nonce-${nonce}'` : "'self'";
  const signal = [...new Set(signalUrls.map((url) => new URL(url).origin))];
  return {
    "Cache-Control": "no-store",
    "X-Robots-Tag": "noindex, nofollow",
    "Referrer-Policy": "no-referrer",
    "Permissions-Policy": "camera=(), geolocation=(), microphone=(self), payment=(), usb=()",
    "X-Frame-Options": "DENY",
    "Content-Security-Policy": [
      "default-src 'self'",
      `script-src ${scripts}`,
      "worker-src 'self'",
      "style-src 'self' 'unsafe-inline'",
      "font-src 'self' data:",
      "img-src 'self' data: blob: https: http:",
      "media-src 'self' data: blob: https: http:",
      ["connect-src 'self' data: blob:", ...signal].join(" "),
      "frame-src 'self' blob:",
      "object-src 'none'",
      "base-uri 'none'",
      "form-action 'self'",
      "frame-ancestors 'none'",
    ].join("; "),
  };
}

export function webClientFrameResponse(): Response {
  return new Response(chatVisualFramePage(), {
    headers: {
      ...CODEBOT_SECURITY_HEADERS,
      "Cache-Control": "public, max-age=3600",
      "Content-Security-Policy": `sandbox ${CHAT_VISUAL_FRAME_SANDBOX}; frame-ancestors 'self'`,
      "Content-Type": "text/html; charset=utf-8",
      "Referrer-Policy": "no-referrer",
      "X-Robots-Tag": "noindex, nofollow",
    },
  });
}

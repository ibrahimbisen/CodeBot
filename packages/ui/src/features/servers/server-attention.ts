import { serverPlushHex } from "@codebot/brand/bloub-avatar";
import type { ServerAttentionChat, ServerSummary } from "@codebot/contracts/ipc";
import type { AppTranslate } from "@codebot/i18n";
import { createEffect, createSignal } from "solid-js";

export const SERVER_CARD_CHAT_LIMIT = 6;
const BADGE_LIMIT = 9;
const SAMPLE_SIZE = 24;
const MINIMUM_SATURATION = 40;

export interface ServerAttentionView {
  chats: ServerAttentionChat[];
  waiting: number;
  unread: number;
  working: boolean;
  muted: boolean;
}

export function serverAttentionView(
  server: Pick<ServerSummary, "active" | "state" | "attention" | "notificationsMuted">,
  unreachable = false,
): ServerAttentionView | null {
  const attention = server.attention;
  if (!attention || server.active || unreachable || server.state !== "online") return null;
  const waiting = attention.chats.filter((chat) => chat.waiting).length;
  return {
    chats: attention.chats,
    waiting,
    unread: attention.chats.length - waiting,
    working: attention.working,
    muted: server.notificationsMuted,
  };
}

export function serverBadgeText(view: ServerAttentionView): string {
  if (view.muted || view.chats.length === 0) return "";
  const count = view.waiting || view.unread;
  return count > BADGE_LIMIT ? `${BADGE_LIMIT}+` : String(count);
}

export function serverAttentionLabels(view: ServerAttentionView, t: AppTranslate): string[] {
  return [
    ...(view.unread ? [t("server.rail.newAnswers", { count: view.unread })] : []),
    ...(view.waiting ? [t("server.rail.needsYou", { count: view.waiting })] : []),
    ...(view.chats.length === 0 && view.working ? [t("server.rail.agentsWork")] : []),
  ];
}

export function needsDarkText(hex: string): boolean {
  const [red = 0, green = 0, blue = 0] = [1, 3, 5].map((start) => {
    const channel = Number.parseInt(hex.slice(start, start + 2), 16) / 255;
    return channel <= 0.04045 ? channel / 12.92 : ((channel + 0.055) / 1.055) ** 2.4;
  });
  return 0.2126 * red + 0.7152 * green + 0.0722 * blue > 0.18;
}

export function mainPictureColor(pixels: Uint8ClampedArray): string | null {
  const buckets = new Map<number, { weight: number; red: number; green: number; blue: number }>();
  for (let index = 0; index + 3 < pixels.length; index += 4) {
    const red = pixels[index] ?? 0;
    const green = pixels[index + 1] ?? 0;
    const blue = pixels[index + 2] ?? 0;
    const high = Math.max(red, green, blue);
    const spread = high - Math.min(red, green, blue);
    if ((pixels[index + 3] ?? 0) < 128 || spread < MINIMUM_SATURATION) continue;
    const step =
      high === red ? (green - blue) / spread : high === green ? 2 + (blue - red) / spread : 4 + (red - green) / spread;
    const key = Math.floor(((step + 6) % 6) * 2);
    const bucket = buckets.get(key) ?? { weight: 0, red: 0, green: 0, blue: 0 };
    bucket.weight += spread;
    bucket.red += red * spread;
    bucket.green += green * spread;
    bucket.blue += blue * spread;
    buckets.set(key, bucket);
  }
  const main = [...buckets.values()].sort((left, right) => right.weight - left.weight)[0];
  if (!main) return null;
  return `#${[main.red, main.green, main.blue]
    .map((total) =>
      Math.round(total / main.weight)
        .toString(16)
        .padStart(2, "0"),
    )
    .join("")}`;
}

async function readPictureColor(url: string): Promise<string | null> {
  const image = new Image();
  image.crossOrigin = "anonymous";
  image.src = url;
  await image.decode();
  const canvas = document.createElement("canvas");
  canvas.width = SAMPLE_SIZE;
  canvas.height = SAMPLE_SIZE;
  const context = canvas.getContext("2d");
  if (!context) return null;
  context.drawImage(image, 0, 0, SAMPLE_SIZE, SAMPLE_SIZE);
  return mainPictureColor(context.getImageData(0, 0, SAMPLE_SIZE, SAMPLE_SIZE).data);
}

const pictureColors = new Map<string, Promise<string | null>>();

function pictureColor(url: string): Promise<string | null> {
  const cached = pictureColors.get(url);
  if (cached) return cached;
  const result = readPictureColor(url).catch(() => null);
  pictureColors.set(url, result);
  return result;
}

export function createServerColor(
  server: () => Pick<ServerSummary, "id" | "logoUrl" | "appearance">,
): () => string | null {
  const [picture, setPicture] = createSignal<{ url: string; color: string | null } | null>(null);
  createEffect(
    () => server().logoUrl,
    (url) => {
      if (!url) return;
      let live = true;
      void pictureColor(url).then((color) => {
        if (live) setPicture({ url, color });
      });
      return () => {
        live = false;
      };
    },
  );
  return () => {
    const { id, logoUrl, appearance } = server();
    if (!logoUrl) return serverPlushHex(id, appearance?.color);
    const read = picture();
    return read?.url === logoUrl ? read.color : null;
  };
}

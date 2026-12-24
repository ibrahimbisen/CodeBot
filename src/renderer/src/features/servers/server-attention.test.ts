import {
  mainPictureColor,
  needsDarkText,
  serverAttentionView,
  serverBadgeText,
} from "@codebot/ui/features/servers/server-attention";
import { describe, expect, it } from "vitest";

const chat = (id: string, waiting = false) => ({ kind: "agent" as const, id, name: id, waiting });
const server = {
  active: false,
  state: "online" as const,
  notificationsMuted: false,
  attention: { chats: [chat("a", true), chat("b"), chat("c")], working: false },
};

describe("serverAttentionView", () => {
  it("shows the number of waiting chats first, else the unread ones, and 9+ for more", () => {
    const view = serverAttentionView(server);
    expect(view && [view.waiting, view.unread, serverBadgeText(view)]).toEqual([1, 2, "1"]);
    const many = Array.from({ length: 12 }, (_, index) => chat(String(index)));
    const full = serverAttentionView({ ...server, attention: { chats: many, working: false } });
    expect(full && serverBadgeText(full)).toBe("9+");
  });

  it("shows no mark for the open server or an offline one, and no number for a muted one", () => {
    expect(serverAttentionView({ ...server, active: true })).toBeNull();
    expect(serverAttentionView({ ...server, state: "offline" })).toBeNull();
    expect(serverAttentionView(server, true)).toBeNull();
    const muted = serverAttentionView({ ...server, notificationsMuted: true });
    expect(muted && serverBadgeText(muted)).toBe("");
  });
});

describe("server colors", () => {
  it("takes the main color of a picture and none from a grey one", () => {
    const pixels = (colors: number[][]) => new Uint8ClampedArray(colors.flat());
    expect(
      mainPictureColor(
        pixels([
          [255, 255, 255, 255],
          [10, 80, 220, 255],
          [10, 80, 220, 255],
          [200, 40, 40, 255],
        ]),
      ),
    ).toBe("#0a50dc");
    expect(mainPictureColor(pixels([[90, 92, 95, 255]]))).toBeNull();
  });

  it("chooses digits that can be read", () => {
    expect(needsDarkText("#f5a623")).toBe(true);
    expect(needsDarkText("#3b3fd0")).toBe(false);
  });
});

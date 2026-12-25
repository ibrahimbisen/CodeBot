import { afterAll, beforeAll, describe, expect, it, vi } from "vitest";

import { installPlayerCopies } from "./player-copies";

describe("players on Linux", () => {
  const FILE = "codebot-attachment://file/s1";
  const asked: string[] = [];
  const freed: string[] = [];
  const played: (string | null)[] = [];
  let answer = () => new Response(new Blob(["sound"]), { headers: { "content-length": "5" } });
  const webViewSees = Element.prototype.getAttribute;
  const realFetch = window.fetch;
  const players = HTMLMediaElement.prototype;
  const before = Object.getOwnPropertyDescriptors(players);

  beforeAll(() => {
    vi.spyOn(window.navigator, "userAgent", "get").mockReturnValue("Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/605");
    window.fetch = async (input) => {
      asked.push(String(input));
      return answer();
    };
    let copies = 0;
    window.URL.createObjectURL = () => {
      copies += 1;
      return `blob:copy-${copies}`;
    };
    window.URL.revokeObjectURL = (url) => void freed.push(url);
    players.play = async function () {
      played.push(webViewSees.call(this, "src"));
    };
    installPlayerCopies(window);
  });

  afterAll(() => {
    for (const name of ["setAttribute", "getAttribute", "removeAttribute"]) Reflect.deleteProperty(players, name);
    Object.defineProperties(players, before);
    window.fetch = realFetch;
    vi.restoreAllMocks();
  });

  it("play a copy, and the renderer reads the address of the app", async () => {
    const byProperty = document.createElement("audio");
    byProperty.preload = "none";
    byProperty.src = FILE;
    const byAttribute = document.createElement("video");
    byAttribute.setAttribute("src", FILE);
    await byProperty.play();
    await byAttribute.play();
    expect(played).toEqual(["blob:copy-1", "blob:copy-2"]);
    expect(byProperty.getAttribute("preload")).toBe("metadata");
    for (const player of [byProperty, byAttribute]) {
      expect([player.src, player.getAttribute("src")]).toEqual([FILE, FILE]);
      player.src = "https://example.com/a.mp3";
      expect(webViewSees.call(player, "src")).toBe("https://example.com/a.mp3");
      expect(player.src).toBe("https://example.com/a.mp3");
    }
    expect(freed).toEqual(["blob:copy-1", "blob:copy-2"]);
    expect(asked).toEqual([FILE, FILE]);
  });

  it("keep the last address when it changes before the copy is there", async () => {
    freed.length = 0;
    const player = document.createElement("audio");
    player.src = FILE;
    player.src = "codebot-attachment://file/s2";
    await player.play();
    expect(player.src).toBe("codebot-attachment://file/s2");
    expect(webViewSees.call(player, "src")).toBe("blob:copy-4");
    expect(freed).toEqual(["blob:copy-3"]);
    player.removeAttribute("src");
    expect([player.getAttribute("src"), player.src]).toEqual([null, ""]);
    expect(freed).toEqual(["blob:copy-3", "blob:copy-4"]);
  });

  it("get the address itself when the file is gone or too large, so that they show the error", async () => {
    for (const next of [
      () => new Response(null, { status: 404 }),
      () => new Response("x", { headers: { "content-length": String(65 * 1024 * 1024) } }),
    ]) {
      answer = next;
      const player = document.createElement("audio");
      player.src = FILE;
      await player.play();
      expect(webViewSees.call(player, "src")).toBe(FILE);
    }
  });

  it("leave pictures alone", () => {
    const image = document.createElement("img");
    image.src = FILE;
    expect(webViewSees.call(image, "src")).toBe(FILE);
  });
});

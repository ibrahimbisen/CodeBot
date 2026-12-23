import { afterAll, beforeAll, describe, expect, it, vi } from "vitest";

import { appAddress, installAppSchemes, webViewAddress } from "./app-schemes";

describe("app schemes on Windows", () => {
  const asked: string[] = [];
  const realFetch = window.fetch;
  /** What the web view gets: the read of before the install. */
  const webViewSees = Element.prototype.getAttribute;

  beforeAll(() => {
    vi.spyOn(window.navigator, "userAgent", "get").mockReturnValue("Mozilla/5.0 (Windows NT 10.0; Win64; x64)");
    window.fetch = (input) => {
      asked.push(input instanceof Request ? input.url : String(input));
      return Promise.resolve(new Response(null));
    };
    installAppSchemes(window);
  });

  afterAll(() => {
    window.fetch = realFetch;
    vi.restoreAllMocks();
  });

  it("maps each address to the form of WebView2 and back", () => {
    for (const [app, view] of [
      ["codebot-attachment://file/a1", "http://codebot-attachment.localhost/file/a1"],
      ["codebot-remote-attachment://srv%201/a1?size=3", "http://codebot-remote-attachment.localhost/srv%201/a1?size=3"],
      ["codebot-avatar://agent/a1?v=2", "http://codebot-avatar.localhost/agent/a1?v=2"],
      ["codebot-server-logo://local/logo?v=1", "http://codebot-server-logo.localhost/local/logo?v=1"],
    ] as const) {
      expect(webViewAddress(app)).toBe(view);
      expect(appAddress(view)).toBe(app);
    }
    for (const other of ["blob:http://tauri.localhost/1", "data:image/png;base64,AA==", "https://example.com/a.png"]) {
      expect(webViewAddress(other)).toBe(other);
      expect(appAddress(other)).toBe(other);
    }
  });

  it("gives elements the WebView2 form, and the renderer reads its own form back", () => {
    for (const tag of ["img", "video", "audio", "source", "iframe"] as const) {
      const set = document.createElement(tag);
      set.src = "codebot-attachment://file/a1";
      const attribute = document.createElement(tag);
      attribute.setAttribute("src", "codebot-attachment://file/a1");
      for (const element of [set, attribute]) {
        expect(webViewSees.call(element, "src")).toBe("http://codebot-attachment.localhost/file/a1");
        expect(element.src).toBe("codebot-attachment://file/a1");
        expect(element.getAttribute("src")).toBe("codebot-attachment://file/a1");
      }
    }
    const video = document.createElement("video");
    video.setAttribute("poster", "codebot-attachment://file/p1");
    expect(webViewSees.call(video, "poster")).toBe("http://codebot-attachment.localhost/file/p1");
  });

  it("leaves other attributes and addresses as they are", () => {
    const image = document.createElement("img");
    image.setAttribute("alt", "codebot-attachment://file/a1");
    image.src = "data:image/png;base64,AA==";
    expect(webViewSees.call(image, "alt")).toBe("codebot-attachment://file/a1");
    expect(image.getAttribute("src")).toBe("data:image/png;base64,AA==");
  });

  it("fetches the WebView2 form", async () => {
    await window.fetch("codebot-attachment://file/a1");
    await window.fetch(new URL("codebot-remote-attachment://srv/a1?open=1"));
    await window.fetch("https://example.com/a");
    expect(asked).toEqual([
      "http://codebot-attachment.localhost/file/a1",
      "http://codebot-remote-attachment.localhost/srv/a1?open=1",
      "https://example.com/a",
    ]);
  });
});

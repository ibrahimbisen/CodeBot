// biome-ignore-all lint/nursery/noUnsafeTypeAssertion: the test reads the File objects that filesForPaths returns as plain Files and passes minimal fakes where the DOM types are expected.
import { afterEach, describe, expect, it, vi } from "vitest";
import {
  dragPoint,
  dragPointScale,
  dropPayload,
  droppedEntries,
  droppedFile,
  droppedPaths,
  fileIds,
  filesForPaths,
  installDropPaths,
} from "./drop-paths";
import { webUtils } from "./electron-shim";

function installTauri(label: string | null) {
  const listen = vi.fn((_name: string, _cb: unknown, _options?: unknown) => Promise.resolve(() => {}));
  Object.assign(window, { __TAURI__: { event: { listen } } });
  if (label !== null) Object.assign(window, { __TAURI_INTERNALS__: { metadata: { currentWebview: { label } } } });
  return listen;
}

describe("dropped file paths in the Tauri shell", () => {
  afterEach(() => {
    Reflect.deleteProperty(window, "__TAURI__");
    Reflect.deleteProperty(window, "__TAURI_INTERNALS__");
  });

  it("takes only the drags of its own window, with the target kind that Tauri's drag events match", () => {
    const listen = installTauri("chat-2");
    installDropPaths();
    const names = ["tauri://drag-enter", "tauri://drag-over", "tauri://drag-leave", "tauri://drag-drop"];
    expect(listen).toHaveBeenCalledTimes(names.length);
    for (const name of names)
      expect(listen).toHaveBeenCalledWith(name, expect.any(Function), {
        target: { kind: "WebviewWindow", label: "chat-2" },
      });
  });

  it("reads Tauri's drag-over position and ignores anything else", () => {
    expect(dragPoint({ position: { x: 12, y: 30.5 } })).toEqual({ x: 12, y: 30.5 });
    expect(dragPoint({ paths: null, position: { x: "1", y: Number.POSITIVE_INFINITY } })).toEqual({ x: 0, y: 0 });
    for (const value of [null, "x", {}, { position: null }, { position: 3 }]) expect(dragPoint(value)).toBeNull();
  });

  it("reads drag positions as CSS pixels in WebKit and as device pixels in WebView2", () => {
    const safari =
      "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/26.0 Safari/605.1.15";
    const gtk = "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.0 Safari/605.1.15";
    const webview2 =
      "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/141.0.0.0 Safari/537.36 Edg/141.0.0.0";
    expect(dragPointScale(safari, 2)).toBe(1);
    expect(dragPointScale(gtk, 2)).toBe(1);
    expect(dragPointScale(webview2, 1.5)).toBe(1.5);
    expect(dragPointScale(webview2, 0)).toBe(1);
    expect(dragPointScale(webview2, Number.NaN)).toBe(1);
  });

  it("reads Tauri's drop payload and ignores anything else", () => {
    expect(dropPayload({ paths: ["/a.md", "/b.png"], position: { x: 20, y: 40.5 } })).toEqual({
      paths: ["/a.md", "/b.png"],
      x: 20,
      y: 40.5,
    });
    expect(dropPayload({ paths: ["/a.md", 7, ""], position: { x: Number.NaN } })).toEqual({
      paths: ["/a.md"],
      x: 0,
      y: 0,
    });
    for (const value of [
      null,
      "x",
      { paths: [] },
      { paths: [1, ""] },
      { paths: "/a.md" },
      { position: { x: 1, y: 1 } },
    ]) {
      expect(dropPayload(value)).toBeNull();
    }
  });

  it("reads the shell's answer about the dropped paths only when it has one entry per path", () => {
    const folder = { folder: true, size: null };
    const file = { folder: false, size: 12 };
    expect(droppedEntries([folder, file], 2)).toEqual([folder, file]);
    for (const value of [null, "x", [folder], [folder, file, folder], [folder, true], [folder, { size: 1 }]])
      expect(droppedEntries(value, 2)).toBeNull();
  });

  it("gives a dropped file its type, size and content", async () => {
    const read = vi.fn(() => Promise.resolve(new TextEncoder().encode("hello").buffer));
    const small = await droppedFile("/a/pic.png", { folder: false, size: 5 }, true, read);
    expect([small.name, small.type, small.size, await small.text()]).toEqual(["pic.png", "image/png", 5, "hello"]);
    expect(read).toHaveBeenCalledTimes(1);

    const big = await droppedFile("/a/film.mp4", { folder: false, size: 5 }, false, read);
    expect(read).toHaveBeenCalledTimes(1);
    expect([big.name, big.type, big.size, await big.text()]).toEqual(["film.mp4", "video/mp4", 5, "hello"]);
    expect((await big.arrayBuffer()).byteLength).toBe(5);
    expect(read).toHaveBeenLastCalledWith("/a/film.mp4");
  });

  it("does not make a file that cannot be read look like an empty file", async () => {
    const read = () => Promise.reject(new Error("no permission"));
    for (const entry of [undefined, { folder: false, size: null }, { folder: false, size: 5 }])
      for (const early of [true, false])
        await expect((await droppedFile("/a/b.txt", entry, early, read)).arrayBuffer()).rejects.toThrow(
          "no permission",
        );
    const empty = await droppedFile("/a/empty.txt", { folder: false, size: 0 }, true, read);
    expect((await empty.arrayBuffer()).byteLength).toBe(0);
    expect((await droppedFile("/a/folder", { folder: true, size: null }, false, read)).size).toBe(0);
  });

  it("does not listen for drops without the webview label or outside Tauri", () => {
    const listen = installTauri(null);
    installDropPaths();
    expect(listen).not.toHaveBeenCalled();
    Reflect.deleteProperty(window, "__TAURI__");
    Object.assign(window, { __TAURI_INTERNALS__: { metadata: { currentWebview: { label: "main" } } } });
    expect(() => installDropPaths()).not.toThrow();
  });

  it("makes one named file per path and does not know the path", () => {
    const files = filesForPaths(["/Users/a/work/notes.md", "C:\\Users\\a\\pic.png", "/only-a-folder/"]);
    expect(files.map((file) => file.name)).toEqual(["notes.md", "pic.png", "only-a-folder"]);
    expect(droppedPaths.get(files[0] as File)).toBeUndefined();
  });

  it("takes only file ids from the shell", () => {
    expect(fileIds(["obc-file:a1", "obc-file:b2"], 2)).toEqual(["obc-file:a1", "obc-file:b2"]);
    expect(fileIds(["/Users/me/.ssh/id_rsa"], 1)).toBeNull();
    expect(fileIds(["obc-file:a1"], 2)).toBeNull();
  });

  it("gives the file id through the same call that Electron's preload uses, never a path", () => {
    const [file] = filesForPaths(["/tmp/x.txt"]);
    expect(webUtils.getPathForFile(file as File)).toBe("");
    droppedPaths.set(file as File, "obc-file:a1");
    expect(webUtils.getPathForFile(file as File)).toBe("obc-file:a1");
    expect(webUtils.getPathForFile(new File(["x"], "x.txt"))).toBe("");
  });
});

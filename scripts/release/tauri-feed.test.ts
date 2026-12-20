import { describe, expect, it } from "vitest";
import { carriedManifest, type Feed, mergeFeeds, missingEntries, parseFeed, windowsInstallerName } from "./tauri-feed";

const mac: Feed = {
  version: "0.80.300",
  notes: "CodeBot v0.80.300",
  pub_date: "2026-12-15T10:00:00.000Z",
  platforms: { "darwin-aarch64": { signature: "mac-sig", url: "https://x/CodeBot-0.80.300-arm64.app.tar.gz" } },
};
const windows: Feed = {
  version: "0.80.300",
  notes: "CodeBot v0.80.300",
  pub_date: "2026-12-15T10:05:00.000Z",
  platforms: { "windows-x86_64": { signature: "win-sig", url: "https://x/CodeBot-0.80.300-x64.exe" } },
};

describe("tauri-feed", () => {
  it("keeps both entries whichever build uploads second", () => {
    const macSecond = mergeFeeds(windows, mac);
    const windowsSecond = mergeFeeds(mac, windows);
    expect(Object.keys(macSecond.platforms)).toEqual(["darwin-aarch64", "windows-x86_64"]);
    expect(Object.keys(windowsSecond.platforms)).toEqual(["darwin-aarch64", "windows-x86_64"]);
    expect(missingEntries(macSecond, windows)).toEqual([]);
    expect(missingEntries(windowsSecond, mac)).toEqual([]);
  });

  it("keeps all three entries in any order", () => {
    const linux: Feed = {
      ...windows,
      platforms: { "linux-x86_64": { signature: "linux-sig", url: "https://x/CodeBot-0.80.300-x86_64.AppImage" } },
    };
    const all = ["darwin-aarch64", "linux-x86_64", "windows-x86_64"];
    expect(Object.keys(mergeFeeds(mergeFeeds(mac, linux), windows).platforms)).toEqual(all);
    expect(Object.keys(mergeFeeds(mergeFeeds(windows, mac), linux).platforms)).toEqual(all);
    expect(Object.keys(mergeFeeds(mergeFeeds(linux, windows), mac).platforms)).toEqual(all);
  });

  it("drops the entries of another version", () => {
    const old = { ...mac, version: "0.80.299" };
    expect(Object.keys(mergeFeeds(old, windows).platforms)).toEqual(["windows-x86_64"]);
    expect(missingEntries(old, mac)).toEqual(["darwin-aarch64"]);
  });

  it("replaces its own entry and reads the feed back", () => {
    const rebuilt: Feed = { ...windows, platforms: { "windows-x86_64": { signature: "new", url: "u" } } };
    const merged = mergeFeeds(mergeFeeds(mac, windows), rebuilt);
    expect(merged.platforms["windows-x86_64"]).toEqual({ signature: "new", url: "u" });
    expect(parseFeed(JSON.stringify(merged))).toEqual(merged);
    expect(parseFeed("not json")).toBeUndefined();
    expect(missingEntries(undefined, windows)).toEqual(["windows-x86_64"]);
  });

  it("names the installer as the download page expects", () => {
    expect(windowsInstallerName("0.80.300")).toBe("CodeBot-0.80.300-x64.exe");
  });
});

describe("carriedManifest", () => {
  it("points the files at their own release, keeps the path for the server script, and changes nothing the second time", () => {
    const text =
      "version: 0.80.326\nfiles:\n  - url: CodeBot-0.80.326-x64.exe\n    sha512: abc\n    size: 5\npath: CodeBot-0.80.326-x64.exe\nsha512: abc\nreleaseDate: '2026-12-17T20:14:05.729Z'\n";
    const carried = carriedManifest(text, "owner/name", "v0.80.326");
    expect(carried).toBe(
      text.replace("- url: CodeBot", "- url: https://github.com/owner/name/releases/download/v0.80.326/CodeBot"),
    );
    expect(carriedManifest(carried, "owner/name", "v0.80.327")).toBe(carried);
  });
});

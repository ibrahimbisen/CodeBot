import { describe, expect, it } from "vitest";
import {
  archiveName,
  latestMacYml,
  releaseAssetUrl,
  sha512Base64,
  tauriLatestJson,
  zipName,
} from "./package-tauri-mac";
import { readUpdateManifest } from "./update-rollout";

// "hello" as the ZIP: its sha512 is fixed, so the output is checked against a fixture.
const HELLO_SHA512 = "m3HSJL1i83hdltRq0+o9czGb+8KJDKra4t/3JRlnPKcjI8PZm6XBHXx6zG4UuMXaDEZjR1wuXDre9G9zvN7AQw==";

describe("package-tauri-mac", () => {
  it("hashes like electron-builder (base64 sha512)", () => {
    expect(sha512Base64(new TextEncoder().encode("hello"))).toBe(HELLO_SHA512);
  });

  it("writes latest-mac.yml in electron-builder's format", () => {
    const yml = latestMacYml({
      version: "1.2.34",
      fileName: zipName("1.2.34"),
      sha512: HELLO_SHA512,
      size: 5,
      releaseDate: "2026-12-10T12:00:00.000Z",
    });
    expect(yml).toBe(
      [
        "version: 1.2.34",
        "files:",
        "  - url: OpenBot-Code-1.2.34-arm64.zip",
        `    sha512: ${HELLO_SHA512}`,
        "    size: 5",
        "path: OpenBot-Code-1.2.34-arm64.zip",
        `sha512: ${HELLO_SHA512}`,
        "releaseDate: '2026-12-10T12:00:00.000Z'",
        "",
      ].join("\n"),
    );
    const manifest = readUpdateManifest(yml);
    expect(manifest.version).toBe("1.2.34");
    expect(manifest.path).toBe("OpenBot-Code-1.2.34-arm64.zip");
    expect(manifest.files).toEqual([{ url: "OpenBot-Code-1.2.34-arm64.zip", sha512: HELLO_SHA512, size: 5 }]);
    expect(manifest.releaseDate).toBe("2026-12-10T12:00:00.000Z");
  });

  it("writes tauri-latest.json with the signature from the .sig file", () => {
    const json = tauriLatestJson({
      version: "1.2.34",
      notes: "Notes",
      pubDate: "2026-12-10T12:00:00.000Z",
      url: releaseAssetUrl("ibrahimbisen/CodeBot", "1.2.34", archiveName("1.2.34")),
      signature: "dW50cnVzdGVkIGNvbW1lbnQ6IHNpZw==\n",
    });
    expect(JSON.parse(json)).toEqual({
      version: "1.2.34",
      notes: "Notes",
      pub_date: "2026-12-10T12:00:00.000Z",
      platforms: {
        "darwin-aarch64": {
          signature: "dW50cnVzdGVkIGNvbW1lbnQ6IHNpZw==",
          url: "https://github.com/ibrahimbisen/CodeBot/releases/download/v1.2.34/OpenBot-Code-1.2.34-arm64.app.tar.gz",
        },
      },
    });
    expect(json.endsWith("}\n")).toBe(true);
  });
});

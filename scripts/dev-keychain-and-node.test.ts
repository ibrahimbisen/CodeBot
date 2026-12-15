import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { delimiter, join } from "node:path";
import { afterEach, describe, expect, it } from "vitest";
import { unreachableDevAppMessage } from "./dev-automation/cdp-client";
import { developmentKeychainArguments } from "./electron-spawn-env";
import { ensureSupportedNode, nodeMajor, unsupportedNodeMessage } from "./node-preflight";

describe("developmentKeychainArguments", () => {
  it("gives the mock Keychain on macOS only", () => {
    expect(developmentKeychainArguments("darwin", {})).toEqual(["--use-mock-keychain"]);
    expect(developmentKeychainArguments("linux", {})).toEqual([]);
    expect(developmentKeychainArguments("win32", {})).toEqual([]);
  });

  it("lets a developer opt in to the real Keychain", () => {
    expect(developmentKeychainArguments("darwin", { CODEBOT_DEV_SYSTEM_KEYCHAIN: "1" })).toEqual([]);
    expect(developmentKeychainArguments("darwin", { CODEBOT_DEV_SYSTEM_KEYCHAIN: "0" })).toEqual([
      "--use-mock-keychain",
    ]);
  });
});

describe("ensureSupportedNode", () => {
  const roots: string[] = [];
  afterEach(() => {
    for (const root of roots.splice(0)) rmSync(root, { recursive: true, force: true });
  });

  function fakeNode(folder: string): string {
    mkdirSync(folder, { recursive: true });
    writeFileSync(join(folder, "node"), "#!/bin/sh\n", { mode: 0o755 });
    return folder;
  }

  function setup() {
    const root = mkdtempSync(join(tmpdir(), "codebot-node-preflight-"));
    roots.push(root);
    writeFileSync(join(root, "package.json"), JSON.stringify({ engines: { node: ">=24.0.0" } }));
    const system = fakeNode(join(root, "system"));
    const versions = new Map<string, string>([[system, "v20.20.2"]]);
    return { root, system, versions, probe: (bin: string) => versions.get(bin) ?? null };
  }

  it("reads the major version", () => {
    expect(nodeMajor("v24.1.0")).toBe(24);
    expect(nodeMajor(null)).toBeNull();
  });

  it("keeps a new enough Node on PATH", () => {
    const { root, system, versions, probe } = setup();
    versions.set(system, "v24.2.0");
    const environment = { PATH: system };
    expect(ensureSupportedNode({ projectRoot: root, environment, home: root, platform: "darwin", probe })).toBeNull();
    expect(environment.PATH).toBe(system);
  });

  it("puts the newest managed Node first on PATH", () => {
    const { root, system, versions, probe } = setup();
    const older = fakeNode(join(root, ".nvm", "versions", "node", "v24.1.0", "bin"));
    const newer = fakeNode(join(root, ".nvm", "versions", "node", "v24.22.2", "bin"));
    const tooOld = fakeNode(join(root, ".nvm", "versions", "node", "v22.23.2", "bin"));
    versions.set(older, "v24.1.0").set(newer, "v24.22.2").set(tooOld, "v22.23.2");
    const environment: NodeJS.ProcessEnv = { PATH: system };
    const note = ensureSupportedNode({ projectRoot: root, environment, home: root, platform: "darwin", probe });
    expect(note).toContain("v24.22.2");
    expect(environment.PATH).toBe([newer, system].join(delimiter));
  });

  it("stops with the install advice when no Node is new enough", () => {
    const { root, system, probe } = setup();
    expect(() =>
      ensureSupportedNode({ projectRoot: root, environment: { PATH: system }, home: root, platform: "darwin", probe }),
    ).toThrow(unsupportedNodeMessage(24, "v20.20.2", system));
    expect(unsupportedNodeMessage(24, "v20.20.2", system)).toContain("nvm install 24");
  });
});

describe("unreachableDevAppMessage", () => {
  const refused = new TypeError("fetch failed");
  const timeout = Object.assign(new Error("timed out"), { name: "TimeoutError" });

  it("names a blocked startup when the app process runs", () => {
    const message = unreachableDevAppMessage(9333, refused, 42, () => true);
    expect(message).toContain("pid 42");
    expect(message).toContain("system dialog");
  });

  it("names a blocked startup when the port does not answer in time", () => {
    expect(unreachableDevAppMessage(9333, timeout, null)).toContain("system dialog");
  });

  it("says when the recorded app no longer runs", () => {
    expect(unreachableDevAppMessage(9333, refused, 42, () => false)).toContain("no longer runs");
  });

  it("keeps the advice to reuse the running instance", () => {
    expect(unreachableDevAppMessage(9333, refused, null)).toContain("No dev app answers");
  });
});

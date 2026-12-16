import { readdirSync, readFileSync } from "node:fs";
import { join } from "node:path";
import { describe, expect, it } from "vitest";
import { parse } from "yaml";
import { z } from "zod";
import {
  binaryFileName,
  builtBinaryPath,
  cargoBuildArgs,
  isWindowsTarget,
  RUST_SIDECARS,
  tauriSidecarFileName,
  VELMD,
  velmdSourcePath,
  velmTarget,
} from "./stage-rust-binaries";

const root = join(import.meta.dirname, "..");

describe("stage-rust-binaries", () => {
  it("adds .exe for Windows targets only", () => {
    expect(binaryFileName("codebot-core", "win32")).toBe("codebot-core.exe");
    expect(binaryFileName("codebot-core", "x86_64-pc-windows-msvc")).toBe("codebot-core.exe");
    expect(binaryFileName("codebot-core", "darwin")).toBe("codebot-core");
    expect(binaryFileName("codebot-core", "x86_64-unknown-linux-gnu")).toBe("codebot-core");
    expect(isWindowsTarget("aarch64-pc-windows-msvc")).toBe(true);
  });

  it("finds a cross build under the target triple", () => {
    expect(builtBinaryPath("/t", "release", "claude-host", undefined, "linux")).toBe("/t/release/claude-host");
    expect(builtBinaryPath("/t", "release", "claude-host", "x86_64-pc-windows-msvc", "darwin")).toBe(
      "/t/x86_64-pc-windows-msvc/release/claude-host.exe",
    );
  });

  it("builds every helper with one -p/--bin pair", () => {
    const args = cargoBuildArgs(RUST_SIDECARS, { profile: "release", triple: "x86_64-unknown-linux-gnu" });
    expect(args.slice(0, 4)).toEqual(["build", "--release", "--target", "x86_64-unknown-linux-gnu"]);
    expect(args.filter((value) => value === "-p")).toHaveLength(RUST_SIDECARS.length);
    expect(cargoBuildArgs(RUST_SIDECARS, { profile: "debug" })[1]).toBe("-p");
  });

  it("stages velmd only from a named source, for macOS and Windows", () => {
    expect(velmdSourcePath({}, "release", undefined, "darwin")).toBeNull();
    expect(velmdSourcePath({ binary: "/dl/velmd" }, "release", undefined, "darwin")).toBe("/dl/velmd");
    expect(velmdSourcePath({ velmDir: "/velm" }, "release", undefined, "darwin")).toBe("/velm/target/release/velmd");
    expect(velmdSourcePath({ velmDir: "/velm", targetDir: "/t" }, "debug", "x86_64-pc-windows-msvc", "darwin")).toBe(
      "/t/x86_64-pc-windows-msvc/debug/velmd.exe",
    );
    expect(cargoBuildArgs([VELMD], { profile: "release" })).toEqual([
      "build",
      "--release",
      "-p",
      "velmd",
      "--bin",
      "velmd",
    ]);
    expect(["darwin", "aarch64-apple-darwin", "win32", "aarch64-pc-windows-msvc"].map(velmTarget)).toEqual([
      true,
      true,
      true,
      true,
    ]);
    expect(["linux", "x86_64-unknown-linux-gnu"].map(velmTarget)).toEqual([false, false]);
  });

  it("names the Tauri copy the way bundle.externalBin finds it", () => {
    expect(tauriSidecarFileName("velmd", "aarch64-apple-darwin")).toBe("velmd-aarch64-apple-darwin");
    expect(tauriSidecarFileName("velmd", "x86_64-pc-windows-msvc")).toBe("velmd-x86_64-pc-windows-msvc.exe");
    const overlay = JSON.parse(readFileSync(join(root, "crates/tauri-shell/tauri.velm.conf.json"), "utf8"));
    expect(overlay.bundle.externalBin).toEqual(["../../build/tauri-bin/velmd"]);
  });

  it("stages the Velm web bundle in a release only when CODEBOT_VELM_RELEASE is set, from VELM_REF, before the renderer build", () => {
    const step = z.object({
      name: z.string(),
      if: z.string().optional(),
      run: z.string().optional(),
      with: z.object({ ref: z.string().optional() }).optional(),
    });
    const { jobs } = z
      .object({ jobs: z.record(z.string(), z.object({ steps: z.array(step).default([]) })) })
      .parse(parse(readFileSync(join(root, ".github/workflows/release.yml"), "utf8")));
    for (const [id, velm] of [
      ["build-macos", true],
      ["build-linux", false],
    ] as const) {
      const steps = jobs[id]?.steps ?? [];
      const names = steps.map((step) => step.name);
      const stage = names.indexOf("Stage the Velm web bundle");
      if (!velm) {
        expect(stage, `${id} has no Velm`).toBe(-1);
        continue;
      }
      expect(names.slice(stage - 3, stage + 2)).toEqual([
        "Check the Velm commit",
        "Check out Velm",
        "Build the Velm web client",
        "Stage the Velm web bundle",
        "Build the app",
      ]);
      for (const gated of steps.slice(stage - 3, stage + 1)) {
        expect(gated.if, `${id}: ${gated.name}`).toContain("vars.CODEBOT_VELM_RELEASE == '1'");
      }
      const [guard, checkout] = steps.slice(stage - 3, stage - 1);
      expect(guard?.if).toContain("vars.VELM_REF == ''");
      expect(guard?.run).toMatch(/exit 1\s*$/);
      expect(checkout?.with?.ref).toMatch(/^\$\{\{\s*vars\.VELM_REF\s*\}\}$/);
      expect(steps[stage]?.run).toBe("bun scripts/stage-velm-web.ts --source velm/web/dist --require");
    }
  });

  it("stages the prebuilt Velm build in the Windows job before the installer build", () => {
    const { jobs } = z
      .object({ jobs: z.record(z.string(), z.object({ steps: z.array(z.object({ name: z.string() })).default([]) })) })
      .parse(parse(readFileSync(join(root, ".github/workflows/release.yml"), "utf8")));
    const names = (jobs["build-windows"]?.steps ?? []).map((entry) => entry.name);
    const stage = names.indexOf("Check, unpack and stage Velm");
    expect(stage).toBeGreaterThan(names.indexOf("Download the Velm build"));
    expect(names.indexOf("Build the page of the shell")).toBeGreaterThan(stage);
    expect(names.indexOf("Build the installer")).toBeGreaterThan(stage);
  });

  it("builds the page of the Tauri shell after the Velm web bundle is staged (Vite copies the public folder at build time)", () => {
    const step = z.object({ name: z.string() });
    const { jobs } = z
      .object({ jobs: z.record(z.string(), z.object({ steps: z.array(step).default([]) })) })
      .parse(parse(readFileSync(join(root, ".github/workflows/release.yml"), "utf8")));
    const names = (jobs["build-macos-tauri"]?.steps ?? []).map((entry) => entry.name);
    expect(names).toContain("Stage Velm");
    expect(names.indexOf("Build the page of the shell")).toBeGreaterThan(names.indexOf("Stage Velm"));
    const local = readFileSync(join(root, "scripts/release/mac-local.sh"), "utf8");
    expect(local.indexOf("vite build --config crates/tauri-shell/web/vite.config.ts")).toBeGreaterThan(
      local.indexOf("scripts/stage-velm-web.ts"),
    );
  });

  it("lists each binary once", () => {
    const names = RUST_SIDECARS.map((sidecar) => sidecar.bin);
    expect(new Set(names).size).toBe(names.length);
  });

  it("names binaries that the crates define and the adapters look up", () => {
    const adapters = readdirSync(join(root, "src/main/rust-bridge"))
      .filter((name) => name.endsWith(".ts") && !name.endsWith(".test.ts"))
      .map((name) => readFileSync(join(root, "src/main/rust-bridge", name), "utf8"))
      .join("\n");
    for (const sidecar of RUST_SIDECARS) {
      const manifest = readFileSync(join(root, "crates", sidecar.crate.replace(/^codebot-/, ""), "Cargo.toml"), "utf8");
      expect(manifest, `${sidecar.crate} must define ${sidecar.bin}`).toMatch(
        new RegExp(`\\[\\[bin\\]\\]\\s*\\nname = "${sidecar.bin}"`),
      );
      expect(adapters, `no adapter looks up ${sidecar.bin}`).toContain(`"${sidecar.bin}`);
    }
  });
});

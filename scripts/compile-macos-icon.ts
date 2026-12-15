// Makes the macOS app icon of the Tauri app from the Icon Composer document build/icon-production.icon. Mac only
// (Xcode: actool, Icon Composer's ictool; swift, iconutil).
//
//   bun scripts/compile-macos-icon.ts
//
// Writes:
//   crates/tauri-shell/icons/Assets.car   the app icon "Icon" (CFBundleIconName in crates/tauri-shell/Info.plist): the
//                                         layered icon of macOS 26 and later, and flat images for macOS 13 to 15
//   crates/tauri-shell/icons/icon.icns    the 10 sizes from 16x16 to 512x512@2x (CFBundleIconFile)
//   build/icon-production.icns            the same file, for electron-builder
// Each icns size is rendered at its own pixel size (sharp small sizes) on the macOS icon grid: the rounded square
// is 824/1024 of the canvas, in the center, with the drop shadow of the template (scripts/macos-icon-frame.swift).
import { execFileSync } from "node:child_process";
import { copyFile, cp, mkdir, mkdtemp, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { createCodeBotLogger } from "@codebot/logging";

const logger = createCodeBotLogger("compile-macos-icon");
const sourcePath = resolve("build/icon-production.icon");
const catalogPath = resolve("crates/tauri-shell/icons/Assets.car");
const icnsPaths = [resolve("crates/tauri-shell/icons/icon.icns"), resolve("build/icon-production.icns")];
const framePath = resolve("scripts/macos-icon-frame.swift");
/** The margin of the macOS icon grid: 100 of 1024 on each side (an 824x824 rounded square). */
const MARGIN_RATIO = 100 / 1024;
const ICONSET_SIZES = [16, 32, 128, 256, 512] as const;
const iconComposerTool = join(
  execFileSync("xcode-select", ["--print-path"], { encoding: "utf8" }).trim(),
  "../Applications/Icon Composer.app/Contents/Executables/ictool",
);

const workPath = await mkdtemp(join(tmpdir(), "codebot-macos-icon-"));
try {
  const iconPath = join(workPath, "Icon.icon");
  await cp(sourcePath, iconPath, { recursive: true });
  await compileCatalog(iconPath);
  await writeIcns(iconPath);
  logger.info(`Wrote ${catalogPath} and ${icnsPaths.join(", ")}`);
} finally {
  await rm(workPath, { recursive: true, force: true });
}

async function compileCatalog(iconPath: string): Promise<void> {
  const outputPath = join(workPath, "out");
  await mkdir(outputPath);
  execFileSync(
    "xcrun",
    [
      "actool",
      iconPath,
      "--compile",
      outputPath,
      "--output-format",
      "human-readable-text",
      "--warnings",
      "--errors",
      "--output-partial-info-plist",
      join(outputPath, "assetcatalog_generated_info.plist"),
      "--app-icon",
      "Icon",
      "--include-all-app-icons",
      "--enable-on-demand-resources",
      "NO",
      "--development-region",
      "en",
      "--target-device",
      "mac",
      // The app supports macOS 13 (minimumSystemVersion): actool then adds the flat images that it reads.
      "--minimum-deployment-target",
      "13.0",
      "--platform",
      "macosx",
    ],
    { stdio: "inherit" },
  );
  await copyFile(join(outputPath, "Assets.car"), catalogPath);
}

/** The rounded square of the icon at `side` pixels, without margin. */
function renderTile(iconPath: string, side: number, outputPath: string): void {
  execFileSync(
    iconComposerTool,
    [
      iconPath,
      "--export-image",
      "--output-file",
      outputPath,
      "--platform",
      "macOS",
      "--rendition",
      "Default",
      "--width",
      String(side),
      "--height",
      String(side),
      "--scale",
      "1",
    ],
    { stdio: ["ignore", "pipe", "inherit"] },
  );
}

async function writeIcns(iconPath: string): Promise<void> {
  const iconsetPath = join(workPath, "icon.iconset");
  await mkdir(iconsetPath);
  for (const size of ICONSET_SIZES) {
    for (const scale of [1, 2]) {
      const pixels = size * scale;
      const side = pixels - 2 * Math.round(pixels * MARGIN_RATIO);
      const tilePath = join(workPath, `tile-${pixels}.png`);
      // Icon Composer draws its glass edge badly below about 60 pixels: those sizes are drawn 4 times larger and
      // scaled down.
      renderTile(iconPath, side < 60 ? side * 4 : side, tilePath);
      const name = scale === 1 ? `icon_${size}x${size}.png` : `icon_${size}x${size}@2x.png`;
      execFileSync("swift", [framePath, tilePath, String(pixels), String(side), join(iconsetPath, name)], {
        stdio: "inherit",
      });
    }
  }
  const [first, ...copies] = icnsPaths;
  if (!first) throw new Error("No icns path.");
  execFileSync("iconutil", ["--convert", "icns", "--output", first, iconsetPath]);
  for (const copy of copies) await copyFile(first, copy);
}

import { mkdir, readFile, writeFile } from "node:fs/promises";
import { join, resolve } from "node:path";
import { chromium, type Frame, type Page } from "playwright-core";

const storybook = process.env.CODEBOT_STORYBOOK_URL ?? "http://localhost:6006";
const root = resolve(import.meta.dirname, "..");
const out = join(root, ".codebot-build", "remote-desktop-fullscreen");
const picture = { width: 2560, height: 1440 };
const aims = [
  { x: 0.5, y: 0.5 },
  { x: 0.002, y: 0.002 },
  { x: 0.998, y: 0.998 },
  { x: 0.25, y: 0.001 },
];

const viewerSource = await readFile(join(root, "crates/host/src/remote_screen.rs"), "utf8");
const point = /^const point = \(event\) => \{$[\s\S]*?^\};$/m.exec(viewerSource)?.[0];
if (!point) throw new Error("The viewer page has no point function.");

const viewerPage = `<!doctype html><style>html,body{margin:0;width:100%;height:100%;overflow:hidden;background:#090b0c}
canvas{position:absolute;left:50%;top:50%;width:100vw;height:100vh;object-fit:contain;transform:translate(-50%,-50%)}</style>
<canvas width="${picture.width}" height="${picture.height}"></canvas><script>
const canvas = document.querySelector("canvas");
${point}
window.clicks = [];
canvas.addEventListener("pointerdown", (event) => window.clicks.push(point(event)));
const connected = { source: "codebot-moonlight", type: "viewer-state", sessionId: "storybook-remote-desktop", state: "connected" };
setInterval(() => parent.postMessage(connected, "*"), 100);
</script>`;

async function viewerFrame(page: Page): Promise<Frame> {
  const element = await page.waitForSelector("iframe.remote-desktop-viewer");
  const frame = await element.contentFrame();
  if (!frame) throw new Error("No viewer frame.");
  await frame.setContent(viewerPage);
  await page.waitForTimeout(500);
  await page.waitForSelector("iframe.remote-desktop-viewer:not(.remote-desktop-viewer-covered)");
  return frame;
}

async function measure(page: Page, frame: Frame, stage: string) {
  const box = await page.locator("iframe.remote-desktop-viewer").boundingBox();
  if (!box) throw new Error("No viewer box.");
  const scale = Math.min(box.width / picture.width, box.height / picture.height);
  const size = { width: picture.width * scale, height: picture.height * scale };
  const origin = { x: box.x + (box.width - size.width) / 2, y: box.y + (box.height - size.height) / 2 };
  let worst = 0;
  for (const aim of aims) {
    await frame.evaluate("window.clicks = []");
    await page.mouse.click(origin.x + aim.x * size.width, origin.y + aim.y * size.height);
    const got = await frame.evaluate<{ x: number; y: number } | undefined>("window.clicks[0]");
    if (!got) throw new Error(`${stage}: the click at ${aim.x}, ${aim.y} did not reach the remote picture.`);
    worst = Math.max(worst, Math.abs(got.x - aim.x) * size.width, Math.abs(got.y - aim.y) * size.height);
  }
  if (worst > 1.5) throw new Error(`${stage}: the pointer is ${worst.toFixed(1)} pixels off.`);
  return { stage, box, worstPixelError: Number(worst.toFixed(2)) };
}

await mkdir(out, { recursive: true });
const browser = await chromium.launch({ headless: true });
const results = [];
for (const theme of ["dark", "light"]) {
  const page = await browser.newPage({ viewport: { width: 1280, height: 720 } });
  const open = async (story: string) => {
    await page.goto(
      `${storybook}/iframe.html?id=team-remotedesktopworkspace--${story}&viewMode=story&globals=colorScheme:${theme}`,
    );
    await page.waitForSelector("iframe.remote-desktop-viewer:not(.remote-desktop-viewer-covered)");
    await page.waitForSelector(".remote-desktop-sound-button");
  };
  const shot = (name: string) => page.screenshot({ path: join(out, `${theme}-${name}.png`) });
  const pointer = (y: number | null) => page.evaluate(`window.storyRemoteFullscreen.onPointer(${y})`);
  const enter = () => page.getByRole("button", { name: "Full screen", exact: true }).click();
  const header = page.locator(".remote-desktop-header");

  await open("full-screen");
  await shot("1-normal-bar");
  await enter();
  await page.locator(".remote-desktop-fullscreen-hint").waitFor();
  await shot("2-hint");
  await page.locator(".remote-desktop-fullscreen-hint").waitFor({ state: "detached" });
  await header.waitFor({ state: "hidden" });
  await shot("3-bar-hidden");
  await pointer(0);
  await header.waitFor({ state: "visible" });
  await page.waitForTimeout(400);
  await shot("4-bar-shown");
  await page.getByRole("button", { name: "Stream settings" }).click();
  await page.getByRole("menuitem").first().waitFor();
  await pointer(null);
  await page.waitForTimeout(900);
  if (!(await header.isVisible())) throw new Error("The bar hid while its menu was open.");
  await shot("5-settings-menu");
  await page.keyboard.press("Escape");
  await header.waitFor({ state: "hidden" });

  for (const [story, name] of [
    ["full-screen-wide-picture", "6-wide-picture"],
    ["full-screen-narrow-picture", "7-narrow-picture"],
  ] as const) {
    await open(story);
    await enter();
    await page.locator(".remote-desktop-fullscreen-hint").waitFor({ state: "detached" });
    await shot(name);
  }

  await open("full-screen-mac-title-bar");
  await enter();
  await page.locator(".remote-desktop-fullscreen-hint").waitFor({ state: "detached" });
  const viewer = page.locator("iframe.remote-desktop-viewer");
  const picture = JSON.stringify(await viewer.boundingBox());
  const items = await page.evaluate<string[]>("window.storyRemoteBar");
  for (const id of ["stream", "exit", "back", "disconnect"])
    if (!items.includes(id)) throw new Error(`The title bar has no "${id}" button.`);
  const strip = (y: number | null, covered: number) =>
    page.evaluate(`window.storyRemoteFullscreen.onPointer(${y}, ${covered})`);
  const press = (id: string, covered: number) =>
    page.evaluate(`window.storyRemoteFullscreen.onAction("${id}", ${covered})`);
  for (const covered of [62, 32, 17]) {
    await strip(0, covered);
    await page.waitForTimeout(1200);
    if (await header.isVisible()) throw new Error(`A second bar shows with ${covered} px of title bar.`);
    await press("stream", covered);
    const menu = page.getByRole("menu").first();
    await menu.waitFor();
    await page.waitForTimeout(400);
    const top = (await menu.boundingBox())?.y ?? -1;
    if (Math.abs(top - covered - 4) > 3) throw new Error(`The menu is at ${top} px under a ${covered} px title bar.`);
    await shot(`8-menu-under-title-bar-${covered}`);
    await page.keyboard.press("Escape");
    await menu.waitFor({ state: "detached" });
    results.push({
      stage: `${theme} title bar ${covered}`,
      box: await viewer.boundingBox(),
      menuTop: top,
      worstPixelError: 0,
    });
  }
  await strip(null, 0);
  await strip(0, 0);
  await header.waitFor({ state: "visible" });
  await page.waitForTimeout(400);
  const headerTop = (await header.boundingBox())?.y;
  if (headerTop !== 0) throw new Error(`Without a title bar the bar is at ${headerTop} px.`);
  await shot("9-no-title-bar");
  await strip(0, 32);
  await header.waitFor({ state: "hidden" });
  if (JSON.stringify(await viewer.boundingBox()) !== picture) throw new Error("The remote picture moved.");
  await press("exit", 32);
  await page.locator(".remote-desktop-workspace-fullscreen").waitFor({ state: "detached" });

  await open("full-screen");
  const frame = await viewerFrame(page);
  results.push(await measure(page, frame, `${theme} normal`));
  await enter();
  await page.locator(".remote-desktop-workspace-fullscreen").waitFor();
  await header.waitFor({ state: "hidden" });
  results.push(await measure(page, frame, `${theme} full screen`));
  await page.setViewportSize({ width: 1024, height: 900 });
  results.push(await measure(page, frame, `${theme} full screen resized`));
  await pointer(0);
  await header.waitFor({ state: "visible" });
  await page.getByRole("button", { name: "Exit full screen" }).click();
  results.push(await measure(page, frame, `${theme} left`));
  await page.close();
}
await browser.close();
await writeFile(join(out, "report.json"), `${JSON.stringify(results, null, 2)}\n`);
process.stdout.write(`${results.map((entry) => `${entry.stage}: ${entry.worstPixelError} px`).join("\n")}\n`);

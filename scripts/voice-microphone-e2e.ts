import assert from "node:assert/strict";
import { mkdirSync, writeFileSync } from "node:fs";
import { resolve } from "node:path";
import { chromium, type Page, webkit } from "playwright-core";

declare global {
  interface Window {
    fake: { sound: boolean; connected: string[]; asked: string[] };
  }
}

const OUT = resolve(import.meta.dirname, "../.codebot-build/voice-microphone-e2e");
const storybook = process.argv.find((arg) => arg.startsWith("--storybook="))?.slice("--storybook=".length);
assert.ok(storybook, "Pass --storybook=<url> with the URL that `bun run storybook` reports.");

const FAKE_DEVICES = `
  const names = { builtin: "MacBook Pro Microphone", earpods: "EarPods Microphone" };
  window.fake = { sound: false, connected: ["builtin", "earpods"], asked: [] };
  const open = async (constraints) => {
    const wanted = constraints.audio?.deviceId?.exact;
    window.fake.asked.push(wanted ?? "default");
    if (wanted && !window.fake.connected.includes(wanted))
      throw Object.assign(new Error("gone"), { name: "OverconstrainedError" });
    const context = new AudioContext();
    await context.resume();
    const oscillator = context.createOscillator();
    const gain = context.createGain();
    gain.gain.value = window.fake.sound ? 0.3 : 0;
    const destination = context.createMediaStreamDestination();
    oscillator.connect(gain).connect(destination);
    oscillator.start();
    const [track] = destination.stream.getAudioTracks();
    Object.defineProperty(track, "label", { value: names[wanted ?? "builtin"] });
    return destination.stream;
  };
  const list = async () =>
    window.fake.connected.map((deviceId) => ({ kind: "audioinput", deviceId, label: names[deviceId] }));
  Object.defineProperty(MediaDevices.prototype, "getUserMedia", { configurable: true, value: open });
  Object.defineProperty(MediaDevices.prototype, "enumerateDevices", { configurable: true, value: list });
`;

const SILENT_TITLE = "CodeBot hears nothing from MacBook Pro Microphone";
const NOTHING_HEARD = "CodeBot heard nothing from MacBook Pro Microphone. No text was added.";

async function record(page: Page): Promise<void> {
  await page.locator(".dictation-button").first().click();
  await page.locator(".voice-recording-finish").first().waitFor();
}

async function finish(page: Page): Promise<void> {
  await page.locator(".voice-recording-finish").first().click();
  await page.locator(".dictation-button").first().waitFor();
}

const composerText = (page: Page) => page.locator(".conversation-composer, .composer").first().innerText();

async function run(page: Page, engine: string): Promise<string[]> {
  const passed: string[] = [];
  const asked = () => page.evaluate(() => window.fake.asked);
  await page.goto(`${storybook}/iframe.html?id=app--playground&viewMode=story`);
  await page.locator(".dictation-button").first().waitFor({ timeout: 90_000 });

  await record(page);
  await page.getByText(SILENT_TITLE).waitFor({ timeout: 15_000 });
  await page.screenshot({ path: resolve(OUT, `${engine}-silent.png`) });
  passed.push("a silent microphone is named after some seconds");
  assert.ok(!(await composerText(page)).includes("Mock voice"), "The live preview showed text for silence.");
  await finish(page);
  await page.getByText(NOTHING_HEARD).first().waitFor();
  assert.ok(!(await composerText(page)).includes("Mock voice transcript"), "Silence added text.");
  passed.push("silence adds no text");

  await page.getByRole("button", { name: "Choose microphone" }).click();
  const trigger = page.getByRole("button", { name: /^Microphone/ }).or(page.getByLabel("Microphone", { exact: true }));
  await trigger.first().click();
  await page.getByRole("option", { name: "EarPods Microphone" }).click();
  await page.getByText("EarPods Microphone").first().waitFor();
  await page.screenshot({ path: resolve(OUT, `${engine}-settings.png`) });
  passed.push("the notice opens the microphone choice");

  await page.reload();
  await page.locator(".dictation-button").first().waitFor({ timeout: 90_000 });
  await page.evaluate(() => {
    window.fake.sound = true;
  });
  await record(page);
  assert.equal((await asked()).at(-1), "earpods");
  await page.waitForTimeout(7_000);
  assert.equal(await page.getByText(/CodeBot hears nothing/).count(), 0, "Sound gave a silence notice.");
  await finish(page);
  await page.getByText("Mock voice transcript").first().waitFor();
  passed.push("the chosen microphone is remembered and its speech becomes text");

  await page.evaluate(() => {
    window.fake.connected = ["builtin"];
  });
  await record(page);
  assert.deepEqual((await asked()).slice(-2), ["earpods", "default"]);
  await finish(page);
  passed.push("a removed microphone falls back to the system default");
  return passed;
}

mkdirSync(OUT, { recursive: true });
const report: Record<string, { passed: string[]; error?: string }> = {};
for (const [engine, type] of [
  ["webkit", webkit],
  ["chromium", chromium],
] as const) {
  const browser = await type.launch(
    engine === "chromium"
      ? { args: ["--use-fake-device-for-media-stream", "--use-mock-keychain", "--mute-audio"] }
      : {},
  );
  const page = await browser.newPage({ viewport: { width: 1200, height: 800 } });
  await page.addInitScript(FAKE_DEVICES);
  try {
    report[engine] = { passed: await run(page, engine) };
  } catch (error) {
    await page.screenshot({ path: resolve(OUT, `${engine}-failure.png`) });
    report[engine] = { passed: [], error: String(error).slice(0, 1_500) };
  } finally {
    await browser.close();
  }
}
writeFileSync(resolve(OUT, "report.json"), `${JSON.stringify(report, null, 2)}\n`);
process.stdout.write(`${JSON.stringify(report, null, 2)}\n`);
if (Object.values(report).some((engine) => engine.error)) process.exitCode = 1;

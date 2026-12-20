import { mkdirSync, writeFileSync } from "node:fs";
import { resolve } from "node:path";
import { chromium, type Locator, type Page } from "playwright-core";

const OUT = resolve(import.meta.dirname, "../.codebot-build/bring-agent-clicks-e2e");
const arg = (name: string) => process.argv.find((entry) => entry.startsWith(`--${name}=`))?.slice(name.length + 3);
const storybook = arg("storybook");
if (!storybook) throw new Error("Pass --storybook=<url> with the URL that `bun run storybook` reports.");
const executablePath = arg("browser-executable");

interface Check {
  name: string;
  passed: boolean;
  detail?: string;
}

const checks: Check[] = [];

function check(name: string, passed: boolean, detail?: string): void {
  checks.push({ name, passed, ...(detail ? { detail } : {}) });
  process.stdout.write(`${passed ? "ok  " : "FAIL"} ${name}${detail ? ` (${detail})` : ""}\n`);
}

async function pressAt(page: Page, target: Locator): Promise<void> {
  await target.waitFor({ timeout: 30_000 });
  await (await target.elementHandle())?.waitForElementState("stable");
  const box = await target.boundingBox();
  if (!box) throw new Error("The target is not on the screen.");
  await page.mouse.click(box.x + box.width / 2, box.y + box.height / 2);
}

const settle = (page: Page) => page.waitForTimeout(400);

mkdirSync(OUT, { recursive: true });
const browser = await chromium.launch(executablePath ? { executablePath } : {});
try {
  const page = await browser.newPage({ viewport: { width: 1100, height: 800 } });
  const pageErrors: string[] = [];
  page.on("pageerror", (error) => pageErrors.push(error.message));
  const trigger = page.locator(".visiting-select .ui-select-trigger");
  const options = page.locator(".ui-select-content [role=option]");
  const confirm = page.getByRole("button", { name: "Bring agent", exact: true });
  const people = page.locator(".visiting-agents");
  const shot = (name: string) => page.screenshot({ path: resolve(OUT, `${name}.png`) });
  const open = async () => {
    await page.goto(`${storybook}/iframe.html?id=channels-guest-chat--chat-with-visiting-agents&viewMode=story`, {
      timeout: 180_000,
    });
    await page.locator(".group-people-button").first().waitFor({ timeout: 180_000 });
    await page.waitForTimeout(1_500);
    await pressAt(page, page.locator(".group-people-button").first());
    await pressAt(page, page.getByRole("button", { name: "Bring my agent", exact: true }));
    await trigger.waitFor();
    await settle(page);
  };

  await open();
  check("the button is off before a choice", await confirm.isDisabled());
  await pressAt(page, trigger);
  await settle(page);
  const count = await options.count();
  check("the list shows the agents", count >= 2, String(count));
  const onTop = await page.evaluate(() => {
    const item = document.querySelector(".ui-select-content [role=option]");
    const box = item?.getBoundingClientRect();
    return box
      ? item?.contains(document.elementFromPoint(box.x + box.width / 2, box.y + box.height / 2)) === true
      : false;
  });
  check("the list is in front of the window", onTop);
  await shot("list-open");
  const name = count > 0 ? (await options.first().innerText()).trim() : "";
  if (count > 0) await pressAt(page, options.first());
  await settle(page);
  const picked = (await trigger.innerText()).trim();
  check("a mouse click chooses the agent", picked === name, `${picked} / ${name}`);
  check("the button is on after the choice", await confirm.isEnabled());
  await page.getByPlaceholder("For example: I am free on Saturday after 14:00.").fill("I am free on Saturday.");
  await pressAt(page, confirm);
  await settle(page);
  const list = await people.innerText();
  check(
    "the agent is in the people list",
    name !== "" && list.toLowerCase().includes(name.toLowerCase()) && list.includes("0 of 40 answers today"),
    list,
  );
  await shot("brought");

  await open();
  await trigger.focus();
  await page.keyboard.press("Enter");
  await settle(page);
  await page.keyboard.press("ArrowDown");
  await page.keyboard.press("Enter");
  await settle(page);
  const byKeys = (await trigger.innerText()).trim();
  check("the keyboard chooses an agent", byKeys !== "" && byKeys !== "Choose an agent", byKeys);
  check("the keyboard choice switches the button on", await confirm.isEnabled());
  check("the page has no errors", pageErrors.length === 0, pageErrors.join(" | "));
} finally {
  await browser.close();
}

const failed = checks.filter((entry) => !entry.passed);
writeFileSync(resolve(OUT, "report.json"), `${JSON.stringify({ checks }, null, 2)}\n`);
process.stdout.write(`RESULT: ${failed.length === 0 ? "PASS" : "FAIL"} (${OUT})\n`);
process.exit(failed.length === 0 ? 0 : 1);

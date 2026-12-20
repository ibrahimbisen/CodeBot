import { mkdirSync, writeFileSync } from "node:fs";
import { resolve } from "node:path";
import { chromium, type Locator, type Page } from "playwright-core";

const arg = (name: string) => process.argv.find((entry) => entry.startsWith(`--${name}=`))?.slice(name.length + 3);
const OUT = resolve(arg("out") ?? resolve(import.meta.dirname, "../.codebot-build/bring-agent-clicks-e2e"));
const storybook = arg("storybook");
if (!storybook) throw new Error("Pass --storybook=<url> with the URL that `bun run storybook` reports.");
const executablePath = arg("browser-executable");
const LONG_NAME = "The assistant with a very long name";

interface Check {
  name: string;
  passed: boolean;
  detail?: string;
}

const checks: Check[] = [];

function check(name: string, passed: boolean, detail?: string): void {
  const short = detail?.replaceAll("\n", " / ").slice(0, 200);
  checks.push({ name, passed, ...(short ? { detail: short } : {}) });
  process.stdout.write(`${passed ? "ok  " : "FAIL"} ${name}${short ? ` (${short})` : ""}\n`);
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
  const dialog = page.locator(".visiting-dialog");
  const trigger = page.locator(".visiting-select .ui-select-trigger");
  const options = page.locator(".ui-select-content [role=option]");
  const confirm = page.getByRole("button", { name: "Bring agent", exact: true });
  const people = page.locator(".visiting-agents");
  const missing = page.locator(".visiting-missing");
  const shot = (name: string) => page.screenshot({ path: resolve(OUT, `${name}.png`) });
  const open = async (story: string, scheme = "dark") => {
    await page.goto(
      `${storybook}/iframe.html?id=channels-guest-chat--${story}&viewMode=story&globals=colorScheme:${scheme}`,
      { timeout: 180_000 },
    );
    await page.locator(".group-people-button").first().waitFor({ timeout: 180_000 });
    await page.waitForTimeout(1_500);
    await pressAt(page, page.locator(".group-people-button").first());
    await pressAt(page, page.getByRole("button", { name: "Bring my agent", exact: true }));
    await dialog.waitFor();
    await settle(page);
  };
  const inFront = () =>
    page.evaluate(() => {
      const item = document.querySelector(".ui-select-content [role=option]");
      const box = item?.getBoundingClientRect();
      return box
        ? item?.contains(document.elementFromPoint(box.x + box.width / 2, box.y + box.height / 2)) === true
        : false;
    });
  const inWindow = (target: Locator) =>
    target.evaluate((element) => {
      const box = element.getBoundingClientRect();
      return box.left >= 0 && box.top >= 0 && box.right <= window.innerWidth && box.bottom <= window.innerHeight;
    });

  for (const scheme of ["dark", "light"]) {
    await open("bring-mixed-agents", scheme);
    check(`${scheme}: the button is off before a choice`, await confirm.isDisabled());
    check(
      `${scheme}: the window says what is missing`,
      (await missing.innerText().catch(() => "")) === "Choose an agent first.",
    );
    await pressAt(page, trigger);
    await settle(page);
    const count = await options.count();
    check(`${scheme}: the list shows all agents`, count === 6, String(count));
    check(`${scheme}: the list is in front of the window`, await inFront());
    const list = count > 0 ? await page.locator(".ui-select-content").innerText() : "";
    check(
      `${scheme}: an agent that cannot come shows the reason`,
      ["it does not use Claude or Codex", "its name needs letters", "an agent with this name is in the chat"].every(
        (reason) => list.includes(reason),
      ),
      list,
    );
    const long = options.filter({ hasText: LONG_NAME });
    check(`${scheme}: a long name stays in the list`, (await long.count()) === 1 && (await inWindow(long)));
    await shot(`list-open-${scheme}`);
    if (count > 0) await pressAt(page, options.filter({ hasText: "Gem" }));
    await settle(page);
    check(
      `${scheme}: an agent that cannot come cannot be chosen`,
      (await trigger.innerText()).trim() === "Choose an agent",
    );
    if ((await options.count()) === 0) await pressAt(page, trigger);
    await settle(page);
    if ((await options.count()) > 0) await pressAt(page, options.filter({ hasText: "Atlas" }));
    await settle(page);
    const picked = (await trigger.innerText()).trim();
    check(`${scheme}: a mouse click chooses the agent`, picked === "Atlas", picked);
    check(`${scheme}: the button is on after the choice`, await confirm.isEnabled());
    check(`${scheme}: nothing is missing after the choice`, (await missing.count()) === 0);
    const number = page.locator(".visiting-limit");
    await number.fill("0");
    check(
      `${scheme}: a wrong number switches the button off and says why`,
      (await confirm.isDisabled()) && (await missing.innerText().catch(() => "")).includes("from 1 to 200"),
    );
    await number.fill("40");
    await page.getByPlaceholder("For example: I am free on Saturday after 14:00.").fill("I am free on Saturday.");
    await pressAt(page, confirm);
    await settle(page);
    const shown = await people.innerText();
    check(
      `${scheme}: the agent is in the people list`,
      shown.toLowerCase().includes("atlas") && shown.includes("0 of 40 answers today"),
      shown,
    );
    await shot(`brought-${scheme}`);
  }

  await open("bring-mixed-agents");
  await trigger.focus();
  await page.keyboard.press("Enter");
  await settle(page);
  await page.keyboard.press("ArrowDown");
  await page.keyboard.press("Enter");
  await settle(page);
  const byKeys = (await trigger.innerText()).trim();
  check("the keyboard chooses an agent", byKeys !== "" && byKeys !== "Choose an agent", byKeys);
  await page.keyboard.press("Tab");
  await page.keyboard.type("I am free on Sunday.");
  await page.keyboard.press("Tab");
  await page.keyboard.press("ControlOrMeta+a");
  await page.keyboard.type("20");
  await page.keyboard.press("Enter");
  await settle(page);
  check("the keyboard brings the agent", (await people.innerText()).includes("0 of 20 answers today"));

  await open("bring-one-agent");
  await pressAt(page, trigger);
  await settle(page);
  check("one agent: the list shows it", (await options.count()) === 1);
  if ((await options.count()) > 0) await pressAt(page, options.first());
  await settle(page);
  check("one agent: a click chooses it", await confirm.isEnabled());

  await page.setViewportSize({ width: 960, height: 460 });
  await open("bring-many-agents");
  check(
    "small window: the buttons can be reached",
    await confirm.evaluate((button) => {
      button.scrollIntoView({ block: "nearest" });
      const box = button.getBoundingClientRect();
      return box.top >= 0 && box.bottom <= window.innerHeight;
    }),
  );
  await trigger.scrollIntoViewIfNeeded();
  await pressAt(page, trigger);
  await settle(page);
  check("50 agents: the list shows all", (await options.count()) === 50, String(await options.count()));
  check("50 agents: the list stays in the small window", await inWindow(page.locator(".ui-select-content")));
  await shot("many-small-window");
  const last = options.filter({ hasText: /^Agent 49$/ });
  if ((await last.count()) > 0) {
    await last.scrollIntoViewIfNeeded();
    await pressAt(page, last);
  }
  await settle(page);
  check("50 agents: a click chooses an agent far down", (await trigger.innerText()).trim() === "Agent 49");
  await page.setViewportSize({ width: 1100, height: 800 });

  await open("bring-no-agents");
  const none = await dialog.innerText();
  check("no agents: the window says what to do", none.includes("Create an agent that uses Claude or Codex"), none);
  check("no agents: the button is off", await confirm.isDisabled());

  await open("bring-no-agent-can-come");
  const blocked = await dialog.innerText();
  check(
    "no agent can come: each agent shows its reason",
    blocked.includes("None of your agents can come") &&
      blocked.includes("it does not use Claude or Codex") &&
      blocked.includes("an agent with this name is in the chat"),
    blocked,
  );
  await shot("no-agent-can-come");

  await open("bring-when-mine-are-full");
  const full = await dialog.innerText();
  check("limit: the window says that 3 agents are the limit", full.includes("You have 3 agents in this chat"), full);
  check("limit: the button is off", await confirm.isDisabled());

  await open("bring-agents-load-slowly-then-fail");
  check("loading: the window says that the agents load", (await dialog.innerText()).includes("Your agents load…"));
  check("loading: it does not say that there are no agents", (await page.locator(".visiting-none").count()) === 0);
  await shot("loading");
  const retry = page.getByRole("button", { name: "Try again", exact: true });
  const loadFailed = await retry.waitFor({ timeout: 10_000 }).then(
    () => true,
    () => false,
  );
  const failedText = await dialog.innerText();
  check(
    "failed: the window says that the list did not load",
    loadFailed && failedText.includes("The list of your agents did not load.") && !failedText.includes("You have no"),
    failedText,
  );
  await shot("load-failed");
  if (loadFailed) {
    await pressAt(page, retry);
    await trigger.waitFor({ timeout: 10_000 }).catch(() => undefined);
    if ((await trigger.count()) > 0) await pressAt(page, trigger);
    await settle(page);
  }
  check("failed: Try again loads the agents", (await options.count()) === 6, String(await options.count()));

  await page.goto(`${storybook}/iframe.html?id=channels-guest-chat--bring-on-an-old-host&viewMode=story`, {
    timeout: 180_000,
  });
  await page.locator(".group-people-button").first().waitFor({ timeout: 180_000 });
  await page.waitForTimeout(1_500);
  await pressAt(page, page.locator(".group-people-button").first());
  const old = page.locator(".visiting-old");
  const oldText = await old.innerText({ timeout: 10_000 }).catch(() => "");
  check("old host: a text says why there is no button", oldText.includes("needs a newer version of CodeBot"), oldText);
  check("old host: no button", (await page.getByRole("button", { name: "Bring my agent", exact: true }).count()) === 0);
  await shot("old-host");

  check("the page has no errors", pageErrors.length === 0, pageErrors.join(" | "));
} finally {
  await browser.close();
}

const failed = checks.filter((entry) => !entry.passed);
writeFileSync(resolve(OUT, "report.json"), `${JSON.stringify({ checks }, null, 2)}\n`);
process.stdout.write(`RESULT: ${failed.length === 0 ? "PASS" : "FAIL"} (${OUT})\n`);
process.exit(failed.length === 0 ? 0 : 1);

import { randomBytes } from "node:crypto";
import { mkdir } from "node:fs/promises";
import { join } from "node:path";
import { type BrowserContextOptions, chromium } from "playwright-core";
import {
  type AccountService,
  api,
  Checks,
  closeAll,
  freePort,
  ROOT,
  registerHost,
  startAccountService,
  textField,
} from "./account-e2e-support";

const FOLDER = "account-join-page";
const PASSWORD = "e2e-own-password-7c1d";
const NASTY_NAME = `<img src=x>&{chat}`;
const NASTY = `<img src=x onerror="window.hacked=1">&{chat}`;
const MAC =
  "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.0 Safari/605.1.15";
const IPHONE =
  "Mozilla/5.0 (iPhone; CPU iPhone OS 18_0 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.0 Mobile/15E148 Safari/604.1";
const WINDOWS =
  "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/140.0.0.0 Safari/537.36";
const ANDROID =
  "Mozilla/5.0 (Linux; Android 15; Pixel 9) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/140.0.0.0 Mobile Safari/537.36";
const LINUX = "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/140.0.0.0 Safari/537.36";
const GOOD_TEXT = "Open in CodeBot";
const DEAD_TEXT = "This invitation does not work any more. Ask for a new one.";
const PHONE_TEXT = "This button needs the CodeBot app on this device.";
const COMPUTER_TEXT = "Get CodeBot";

const checks = new Checks();
const services: AccountService[] = [];

async function run(): Promise<void> {
  const service = await startAccountService({
    port: await freePort(),
    provider: null,
    clientId: "",
    clientSecret: "",
  });
  services.push(service);
  const { origin } = service;
  const signUp = async (email: string, name: string) =>
    textField(
      (await api(origin, "/v1/auth/password/sign-up", { body: { email, password: PASSWORD, name } })).body,
      "sessionToken",
    );
  const invitation = async (token: string, chatName: string) => {
    const host = await registerHost(origin, token, "Studio");
    const answer = await api(origin, `/v2/remote/hosts/${host.hostId}/chat-invitations`, {
      token,
      body: { chatKey: "chat", chatName, email: "guest@example.com" },
    });
    return { inviteId: textField(answer.body, "inviteId"), token: textField(answer.body, "token") };
  };
  const server = crypto.randomUUID();
  const fingerprint = randomBytes(32).toString("base64url");
  const link = (invite: string, extra = "") =>
    `${origin}/join#server=${server}&fingerprint=${fingerprint}&invite=${invite}${extra}`;

  const robin = await signUp("robin@example.com", "Robin Example");
  const good = await invitation(robin, "Design");
  const nasty = await invitation(await signUp("nasty@example.com", NASTY_NAME), NASTY);
  const noName = await invitation(await signUp("noname@example.com", ""), "Plans");

  for (const [path, type] of [
    ["/join", "text/html"],
    ["/join.js", "text/javascript"],
  ] as const) {
    const { headers, status } = await fetch(`${origin}${path}`);
    const policy = headers.get("Content-Security-Policy") ?? "";
    checks.add(
      `headers: ${path}`,
      status === 200 &&
        headers.get("Content-Type") === `${type}; charset=utf-8` &&
        headers.get("Referrer-Policy") === "no-referrer" &&
        headers.get("X-Robots-Tag") === "noindex" &&
        headers.get("Cache-Control") === "no-store" &&
        headers.get("X-Content-Type-Options") === "nosniff" &&
        headers.get("X-Frame-Options") === "DENY" &&
        policy.includes("default-src 'none'") &&
        policy.includes("script-src 'self'") &&
        policy.includes("connect-src 'self'") &&
        policy.includes("frame-ancestors 'none'"),
      Object.fromEntries(headers.entries()),
    );
  }
  const association = await fetch(`${origin}/.well-known/apple-app-site-association`);
  const applinks = (await association.text()).replaceAll(/\s/gu, "");
  checks.add(
    "iPhone: the file that lets the app open the link",
    association.status === 200 &&
      (association.headers.get("Content-Type") ?? "").startsWith("application/json") &&
      applinks.includes('"appID":"8A47NKRZSJ.run.codebot.mobile","paths":["/join"'),
    applinks,
  );
  const html = await (await fetch(`${origin}/join`)).text();
  checks.add("page: no inline script", !/<script(?![^>]*\bsrc=)/u.test(html) && !/\son\w+=/u.test(html));

  const folder = join(ROOT, ".codebot-build", FOLDER);
  await mkdir(folder, { recursive: true });
  const browser = await chromium.launch({ channel: "chrome", headless: true });
  try {
    const visit = async (
      address: string,
      options: BrowserContextOptions & { picture?: string; offline?: boolean; touchPoints?: number } = {},
    ) => {
      const { picture, offline, touchPoints, ...settings } = options;
      const context = await browser.newContext({ userAgent: MAC, ...settings });
      const page = await context.newPage();
      const errors: string[] = [];
      const requests: string[] = [];
      page.on("console", (message) => {
        if (message.type() === "error") errors.push(message.text());
      });
      page.on("pageerror", (error) => errors.push(error.message));
      page.on("request", (request) => requests.push(request.url()));
      if (touchPoints) {
        await page.addInitScript(`Object.defineProperty(navigator, "maxTouchPoints", { value: ${touchPoints} })`);
      }
      if (offline) await page.route("**/preview", (route) => route.abort());
      await page.goto(address, { waitUntil: "networkidle" });
      const seen = {
        text: await page.locator("main").innerText(),
        open: await page.locator("#open").getAttribute("href"),
        get: await page.locator("#computer a[target]").getAttribute("href"),
        elements: await page.locator("#invites *").evaluateAll((nodes) => nodes.map((node) => node.tagName)),
        hacked: await page.evaluate("window.hacked === 1"),
        wide: await page.evaluate("document.documentElement.scrollWidth > innerWidth"),
        errors,
        requests,
      };
      if (picture) await page.screenshot({ path: join(folder, `${picture}.png`) });
      await context.close();
      return seen;
    };

    const address = `codebot://join?${new URLSearchParams({ api: origin, server, fingerprint, invite: good.token })}`;
    for (const colorScheme of ["light", "dark"] as const) {
      for (const width of [390, 1280]) {
        const picture = `good-${colorScheme}-${width}`;
        const page = await visit(link(good.token), { colorScheme, viewport: { width, height: 800 }, picture });
        checks.add(
          `good link: names, button and download (${colorScheme}, ${width})`,
          page.text.includes("Robin Example invites you to Design.") &&
            page.text.includes(GOOD_TEXT) &&
            page.open === address &&
            page.get === "https://github.com/ibrahimbisen/CodeBot/releases/latest" &&
            !page.text.includes(DEAD_TEXT) &&
            !page.text.includes(PHONE_TEXT) &&
            !page.wide &&
            page.errors.length === 0,
          page,
        );
      }
    }
    const secret = await visit(link(good.token));
    checks.add(
      "good link: the secret is in no address of a request",
      secret.requests.length >= 3 && secret.requests.every((url) => !url.split("#")[0]?.includes(good.token)),
      secret.requests,
    );
    const foreign = await visit(link(good.token, "&api=https://evil.example&server=x"));
    checks.add("attack: an API address in the link is not used", foreign.open === address, foreign.open);

    const html2 = await visit(link(nasty.token), { viewport: { width: 390, height: 800 }, picture: "nasty-390" });
    checks.add(
      "attack: HTML in the names is text",
      html2.text.includes(`${NASTY_NAME} invites you to ${NASTY}.`) &&
        html2.elements.every((tag) => tag === "BDI") &&
        !html2.hacked &&
        !html2.wide,
      html2,
    );
    const fields = ["server", "fingerprint", "invite"].map((field) => {
      const values = new URLSearchParams({ server, fingerprint, invite: good.token });
      values.set(field, `"><img src=x onerror=window.hacked=1>`);
      return `${origin}/join#${values}`;
    });
    const broken = [...fields, `${origin}/join`, `${origin}/join#`, `${origin}/join#%E0%A4%A`, link("x".repeat(65))];
    for (const [index, url] of broken.entries()) {
      const page = await visit(url);
      checks.add(
        `broken link ${index + 1}: the dead text, no button, no call`,
        page.text.includes(DEAD_TEXT) &&
          !page.text.includes(GOOD_TEXT) &&
          page.open === null &&
          !page.hacked &&
          !page.requests.some((request) => request.endsWith("/preview")),
        page,
      );
    }

    const nameless = await visit(link(noName.token));
    checks.add(
      "no name: only the chat name",
      nameless.text.includes("Plans") && !nameless.text.includes("{"),
      nameless,
    );
    const offline = await visit(link(good.token), { offline: true });
    checks.add(
      "no answer of the service: the button without names",
      offline.open === address && offline.text.includes(GOOD_TEXT) && !offline.text.includes("{"),
      offline,
    );
    for (const [name, phone, options] of [
      ["iphone", true, { userAgent: IPHONE, hasTouch: true, isMobile: true, viewport: { width: 390, height: 800 } }],
      ["android", true, { userAgent: ANDROID, hasTouch: true, isMobile: true, viewport: { width: 390, height: 800 } }],
      ["ipad", true, { userAgent: MAC, touchPoints: 5 }],
      ["windows", false, { userAgent: WINDOWS }],
      ["linux", false, { userAgent: LINUX }],
    ] satisfies [string, boolean, BrowserContextOptions & { touchPoints?: number }][]) {
      const page = await visit(link(good.token), { ...options, picture: name });
      checks.add(
        `${name}: the button opens the app`,
        page.text.includes(GOOD_TEXT) &&
          page.open === address &&
          page.text.includes(PHONE_TEXT) === phone &&
          page.text.includes(COMPUTER_TEXT) === !phone,
        page,
      );
    }
    const studio = await registerHost(origin, robin, "Robin's server");
    const serverInvite = await api(origin, `/v2/remote/hosts/${studio.hostId}/invites`, {
      token: robin,
      body: { role: "admin" },
    });
    const serverPage = await visit(link(textField(serverInvite.body, "token")), { picture: "server" });
    checks.add(
      "server link: the page names the server, not a chat",
      serverPage.text.includes("You are invited to the server Robin's server.") &&
        !serverPage.text.includes("chat") &&
        serverPage.text.includes(GOOD_TEXT),
      serverPage,
    );
    await api(origin, `/v2/remote/invites/${good.inviteId}`, { token: robin, method: "DELETE" });
    const dead = await visit(link(good.token), { picture: "dead" });
    checks.add(
      "cancelled link: the dead text, no button",
      dead.text.includes(DEAD_TEXT) && !dead.text.includes(GOOD_TEXT) && !dead.text.includes("Robin"),
      dead,
    );
    checks.add("log: no secret", !service.logs.join("\n").includes(good.token));
  } finally {
    await browser.close();
  }
}

await checks.scenario("join page", run);
await closeAll({ services });
process.exit((await checks.writeReport(FOLDER)) ? 0 : 1);

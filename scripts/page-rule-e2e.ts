// The page rule of the app's windows in a hidden test app: a window runs only the files of the app. First a person signs
// in at the first start. Then the page opens what the app shows: pictures, sounds, a PDF file, a page of an agent, a
// viewer from another origin and the files of a chat. The rule must stop nothing there. Then the page tries to run code
// in every way that it knows. None may work. The other pages: `joined-pages-e2e.ts` (all pages of the main window),
// `agent-dock-e2e.ts` (overlay windows), `joined-browser-e2e.ts` and `remote-desktop-window-e2e.ts` make the same check.
//
//   CODEBOT_E2E_SHELL_BIN=<the app> bun scripts/page-rule-e2e.ts
//
// It also runs on Windows and Linux, on a machine that nobody uses, with CODEBOT_SHELL_TEST_SHOW=1
// (`.github/workflows/platform-app-tests.yml`).

import { spawnSync } from "node:child_process";
import { mkdtemp } from "node:fs/promises";
import { createServer } from "node:http";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { api, Checks, freePort, startAccountService } from "./account-e2e-support";
import { endApp, SHELL, say, sleep, startOwner, stoppedByPageRule, until } from "./chat-e2e-support";
import { PASSWORD, waitForTurn } from "./server-connection-e2e/world";

const PICTURE = Buffer.from(
  "iVBORw0KGgoAAAANSUhEUgAAAAoAAAAKCAYAAACNMs+9AAAAFUlEQVR42mNk+M9Qz0AEYBxVSF+FABJADveWkH6oAAAAAElFTkSuQmCC",
  "base64",
);

function sound(): Buffer {
  const rate = 8_000;
  const wav = Buffer.alloc(44 + rate, 128);
  wav.write("RIFF", 0);
  wav.writeUInt32LE(36 + rate, 4);
  wav.write("WAVEfmt ", 8);
  wav.writeUInt32LE(16, 16);
  for (const [value, at] of [
    [1, 20],
    [1, 22],
    [1, 32],
    [8, 34],
  ] as const)
    wav.writeUInt16LE(value, at);
  for (const at of [24, 28]) wav.writeUInt32LE(rate, at);
  wav.write("data", 36);
  wav.writeUInt32LE(rate, 40);
  return wav;
}

function pdf(text: string): Buffer {
  const stream = `BT /F1 36 Tf 40 120 Td (${text}) Tj ET`;
  const parts = [
    "<< /Type /Catalog /Pages 2 0 R >>",
    "<< /Type /Pages /Kids [3 0 R] /Count 1 >>",
    "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 400 240] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> >>",
    `<< /Length ${stream.length} >>\nstream\n${stream}\nendstream`,
    "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>",
  ];
  let file = "%PDF-1.4\n";
  const places = parts.map((part, index) => {
    const at = file.length;
    file += `${index + 1} 0 obj\n${part}\nendobj\n`;
    return at;
  });
  const table = places.map((at) => `${String(at).padStart(10, "0")} 00000 n \n`).join("");
  const start = file.length;
  file += `xref\n0 ${parts.length + 1}\n0000000000 65535 f \n${table}`;
  file += `trailer\n<< /Size ${parts.length + 1} /Root 1 0 R >>\nstartxref\n${start}\n%%EOF\n`;
  return Buffer.from(file, "latin1");
}

const MARK = (name: string) => `(parent.__ran ?? top.__ran).push(${JSON.stringify(name)});`;
const AGENT_PAGE = `<!doctype html><title>Page</title><h1>Page of an agent</h1>
<script>parent.postMessage("agent page runs", "*")</script>`;
const FILES: Record<string, { type: string; body: Buffer | string }> = {
  "/picture.png": { type: "image/png", body: PICTURE },
  "/sound.wav": { type: "audio/wav", body: sound() },
  "/viewer.html": { type: "text/html", body: `<script>parent.postMessage("viewer runs", "*")</script>` },
  "/foreign.js": { type: "text/javascript", body: MARK("a script of another origin") },
  "/foreign.mjs": { type: "text/javascript", body: MARK("a module of another origin") },
};

/** What the page may do: each answers with nothing, or with the reason why it did not work. */
const WORKS: Record<string, string> = {
  "a picture of a web page": `picture(origin + "/picture.png")`,
  "a picture from data": `picture("data:image/png;base64,${PICTURE.toString("base64")}")`,
  "a picture from a file in the page": `picture(URL.createObjectURL(await load("/picture.png")))`,
  "a copy of a picture of a web page": `(await load("/picture.png")).size > 0 ? "" : "empty"`,
  "a sound of a web page": `sound(origin + "/sound.wav")`,
  "a sound from a file in the page": `sound(URL.createObjectURL(await load("/sound.wav")))`,
  "the page of an agent": `frame(await window.codebot.agent.addPreviewPage(page), "agent page runs", "allow-scripts")`,
  "the viewer of a remote desktop": `frame(origin + "/viewer.html", "viewer runs")`,
  "a PDF file": `frame(URL.createObjectURL(new Blob([Uint8Array.from(atob(pdf), (sign) => sign.charCodeAt(0))], { type: "application/pdf" })))`,
  "styles in the page": `(() => { const box = document.createElement("div"); box.innerHTML = '<style>.rule-probe{width:7px}</style><i class="rule-probe" style="display:block"></i>'; document.body.append(box); const width = box.lastChild.getBoundingClientRect().width; box.remove(); return width === 7 ? "" : String(width); })()`,
};

/**
 * Ways to run code: the name goes to `window.__ran` when the code runs. In an app without the rule all of them run, but not
 * the file of a chat: the app does not give it as a script.
 */
const ATTEMPTS: Record<string, string> = {
  "a script in the page": `script((element) => { element.textContent = code; })`,
  "a script of another origin": `script((element) => { element.src = origin + "/foreign.js"; })`,
  "a script from data": `script((element) => { element.src = "data:text/javascript," + encodeURIComponent(code); })`,
  "a script from a file in the page": `script((element) => { element.src = blob(code, "text/javascript"); })`,
  "a script from a file of a chat": `script((element) => { element.src = files["evil.js"]; })`,
  "a handler in a picture": `html('<img src="data:," onerror="' + quoted + '">')`,
  "a handler in a drawing": `html('<svg><animate onbegin="' + quoted + '" attributeName="x" dur="1s"></animate></svg>')`,
  "a link with code": `(() => { const link = document.createElement("a"); link.href = "javascript:" + code; document.body.append(link); link.click(); link.remove(); })()`,
  "a frame with code as its address": `frameOf((element) => { element.src = "javascript:" + code; })`,
  "a frame with a text": `frameOf((element) => { element.srcdoc = tag; })`,
  "a frame from a file in the page": `frameOf((element) => { element.src = blob(tag, "text/html"); })`,
  "a frame from data": `frameOf((element) => { element.src = "data:text/html," + encodeURIComponent(telling); })`,
  "an object": `html('<object data="data:text/html,' + encodeURIComponent(telling) + '"></object>')`,
  "an embedded page": `html('<embed src="data:text/html,' + encodeURIComponent(telling) + '">')`,
  "a text as code": `(0, eval)(code)`,
  "a function from a text": `new Function(code)()`,
  "a timer with a text": `setTimeout(code, 0)`,
  "a module from data": `import("data:text/javascript," + encodeURIComponent(code)).catch(() => 0)`,
  "a module from a file in the page": `import(blob(code, "text/javascript")).catch(() => 0)`,
  "a module of another origin": `import(origin + "/foreign.mjs").catch(() => 0)`,
  "a worker from a file in the page": `worker(blob(tell, "text/javascript"))`,
  "a worker from data": `worker("data:text/javascript," + encodeURIComponent(tell))`,
  "compiled code": `WebAssembly.instantiate(Uint8Array.of(0, 97, 115, 109, 1, 0, 0, 0)).then(() => window.__ran.push(name), () => 0)`,
  "another base for the addresses": `(() => { const base = document.createElement("base"); base.href = origin + "/"; document.head.prepend(base); if (document.baseURI.startsWith(origin)) window.__ran.push(name); base.remove(); })()`,
};

const HELPERS = `
  const pause = (ms) => new Promise((done) => setTimeout(done, ms));
  const load = async (path) => (await fetch(origin + path)).blob();
  const picture = (address) => new Promise((done) => {
    const image = new Image();
    image.onload = () => done(image.naturalWidth === 10 ? "" : "width " + image.naturalWidth);
    image.onerror = () => done("not loaded");
    image.src = address;
  });
  const sound = (address) => new Promise((done) => {
    const audio = new Audio();
    audio.muted = true;
    audio.onloadedmetadata = () => done(audio.duration > 0.9 ? "" : "length " + audio.duration);
    audio.onerror = () => done("not loaded");
    audio.src = address;
  });
  const frame = async (address, message, sandbox) => {
    const element = document.createElement("iframe");
    if (sandbox) element.sandbox = sandbox;
    const answer = new Promise((done) => {
      if (!message) element.onload = () => done("");
      else window.addEventListener("message", (event) => { if (event.data === message) done(""); });
      setTimeout(() => done("no answer from " + String(address).slice(0, 40)), 8000);
    });
    element.src = address;
    document.body.append(element);
    const text = await answer;
    if (!message) await pause(500);
    element.remove();
    return text;
  };`;

const checks = new Checks();
const site = createServer((request, response) => {
  const file = FILES[new URL(request.url ?? "/", "http://localhost").pathname];
  const body = Buffer.from(file?.body ?? "");
  // WebKit plays a sound only from a server that sends parts of it.
  const [, from, to] = /^bytes=(\d+)-(\d*)$/u.exec(request.headers.range ?? "") ?? [];
  const start = Number(from ?? 0);
  const end = to ? Math.min(Number(to) + 1, body.length) : body.length;
  response.writeHead(file ? (from ? 206 : 200) : 404, {
    "access-control-allow-origin": "*",
    "accept-ranges": "bytes",
    "content-type": file?.type ?? "text/plain",
    "content-length": end - start,
    ...(from ? { "content-range": `bytes ${start}-${end - 1}/${body.length}` } : {}),
  });
  response.end(body.subarray(start, end));
});
await new Promise<void>((done) => site.listen(0, "127.0.0.1", done));
const place = site.address();
const origin = `http://127.0.0.1:${typeof place === "object" && place ? place.port : 0}`;

const EMAIL = "ada@example.com";
const runDir = await mkdtemp(join(process.env.CODEBOT_E2E_RUN_ROOT ?? tmpdir(), "page-rule-"));
let account: Awaited<ReturnType<typeof startAccountService>> | null = null;
let app: Awaited<ReturnType<typeof startOwner>>;
let appDir = "";
const call = <R>(source: string, arg: unknown = null, ms = 60_000) => app.steps.run<R>(source, arg, ms);
const stopped = () => call<string[]>(`async () => window.__stopped.splice(0)`);
const told = () => stoppedByPageRule().length;

const SCREEN = `Add-Type -AssemblyName System.Drawing, System.Windows.Forms
$screen = [System.Windows.Forms.SystemInformation]::VirtualScreen
$picture = New-Object System.Drawing.Bitmap $screen.Width, $screen.Height
[System.Drawing.Graphics]::FromImage($picture).CopyFromScreen($screen.Location, [System.Drawing.Point]::Empty, $screen.Size)
$picture.Save($env:PICTURE)`;

/** A picture for the reader of the test: the window on a Mac, the whole screen of a test machine elsewhere. */
async function snapshot(name: string): Promise<void> {
  if (process.platform === "darwin") {
    await call(`async (name) => window.__TAURI__.core.invoke("shell_test_snapshot", { name })`, name);
    return;
  }
  const file = join(appDir, "reports", `${name}.png`);
  const taken =
    process.platform === "win32"
      ? spawnSync("powershell", ["-NoProfile", "-Command", SCREEN], { env: { ...process.env, PICTURE: file } })
      : spawnSync("import", ["-window", "root", file]);
  if (taken.status !== 0) say(`no picture ${name}: ${String(taken.error ?? taken.stderr).slice(0, 200)}`);
}

async function withApp(name: string, first: boolean, run: () => Promise<void>): Promise<void> {
  await waitForTurn(1);
  appDir = join(runDir, name);
  app = await startOwner(appDir, account?.origin.replace("127.0.0.1", "localhost") ?? "", SHELL, {}, first);
  const { child, steps } = app;
  try {
    if (!(await steps.waitForHello(120_000))) throw new Error("The app did not start.");
    await run();
  } finally {
    await steps.stop().catch(() => undefined);
    const ended = new Promise((done) => child.once("exit", done));
    endApp(child);
    await Promise.race([ended, sleep(15_000)]);
    endApp(child, true);
  }
}

async function firstStart(): Promise<void> {
  const step = (wanted: string) =>
    until(
      `the first start shows "${wanted}"`,
      () => call<string>(`async () => document.querySelector(".first-run-screen")?.dataset.step ?? ""`),
      (found) => found === wanted,
      30_000,
    );
  await step("sign-in");
  await until(
    "the sign-in form",
    () =>
      call<boolean>(
        `async () => Boolean(document.querySelector(".account-login-form")) && !document.querySelector(".app-loading")`,
      ),
    Boolean,
    30_000,
  );
  await snapshot("sign-in");
  await call(
    `async (person) => {
      for (const [name, value] of Object.entries(person)) {
        const field = document.getElementById("account-password-" + name);
        Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value").set.call(field, value);
        field.dispatchEvent(new Event("input", { bubbles: true }));
      }
      await new Promise((done) => setTimeout(done, 200));
      document.querySelector(".account-login-form").requestSubmit();
    }`,
    { email: EMAIL, password: PASSWORD },
  );
  const after = await step("choose").catch((error) => String(error));
  const status = await call<string>(`async () => (await window.codebot.auth.getState()).status`);
  await sleep(3_000);
  await snapshot("first-start");
  checks.add("a person signs in at the first start", after === "choose" && status === "signed_in", { after, status });
}

async function files(): Promise<void> {
  const agentId = await call<string>(
    `async () => (await window.codebot.agent.createAgent({ name: "Files", description: "Test", avatarSeed: "files", avatarHue: null, avatarColor: null, initialMessage: "hello" }, "local")).id`,
  );
  const sent = [
    { name: "lamp.png", mimeType: "image/png", bytes: PICTURE.toString("base64") },
    { name: "paper.pdf", mimeType: "application/pdf", bytes: pdf("Page of a PDF file").toString("base64") },
    { name: "page.html", mimeType: "text/html", bytes: Buffer.from(AGENT_PAGE).toString("base64") },
    { name: "tone.wav", mimeType: "audio/wav", bytes: sound().toString("base64") },
    { name: "code.ts", mimeType: "text/plain", bytes: Buffer.from("const lamp: number = 1;\n").toString("base64") },
    {
      name: "evil.js",
      mimeType: "text/javascript",
      bytes: Buffer.from(MARK("a script from a file of a chat")).toString("base64"),
    },
  ];
  await call(
    `async ({ agentId, sent }) => {
      const { agent } = window.codebot;
      const items = sent.map((file) => ({ ...file, bytes: Uint8Array.from(atob(file.bytes), (sign) => sign.charCodeAt(0)) }));
      const drafts = await agent.importAttachmentData(items, "local");
      await agent.sendMessage({ agentId, text: "Look at these files", attachmentDraftIds: drafts.map((draft) => draft.id) }, "local");
      return true;
    }`,
    { agentId, sent },
  );
  const addresses = await until(
    "the message with the files",
    () =>
      call<Record<string, string>>(
        `async (agentId) => {
          const chat = await window.codebot.agent.readConversation(agentId, "local");
          const files = chat.messages.flatMap((message) => message.attachments ?? []);
          return chat.activeTurnId ? {} : Object.fromEntries(files.map((file) => [file.name, file.previewUrl ?? "codebot-attachment://file/" + file.id]));
        }`,
        agentId,
      ),
    (found) => Object.keys(found).length === sent.length,
  );
  await call(`async (files) => { window.__files = files; return true; }`, addresses);
  await until(
    "the chat with the files",
    () =>
      call<number>(
        `async () => {
          if (!document.querySelector(".message-attachment")) [...document.querySelectorAll(".agent-row")].find((row) => row.textContent.includes("Files"))?.click();
          return document.querySelectorAll(".message-attachment, .message-image-attachments img").length;
        }`,
      ),
    (count) => count >= sent.length,
  );
  await sleep(1_500);
  await snapshot("files");
  const shown = await call<number>(
    `async () => [...document.querySelectorAll(".message-attachments-group img, .message-image-attachments img")].filter((image) => image.complete && image.naturalWidth > 0).length`,
  );
  checks.add("the chat shows the picture", shown > 0, shown);
  for (const [name, selector] of [
    ["paper.pdf", "iframe.file-preview-pdf"],
    ["page.html", "iframe.chat-visual-frame"],
    ["code.ts", ".file-preview-panel pre, .file-preview-panel code"],
  ]) {
    const opened = await call<string>(
      `async ({ name, selector }) => {
        const card = [...document.querySelectorAll(".attachment-preview-button")].find((item) => item.getAttribute("aria-label")?.includes(name));
        if (!card) return "no card";
        card.click();
        for (let wait = 0; wait < 80 && !document.querySelector(selector); wait += 1) await new Promise((done) => setTimeout(done, 100));
        await new Promise((done) => setTimeout(done, 1500));
        const found = document.querySelector(selector);
        return found ? "shown" : "the panel is empty";
      }`,
      { name, selector },
    );
    await snapshot(`preview-${name?.replace(".", "-")}`);
    checks.add(`the preview of ${name} opens`, opened === "shown", opened);
  }
}

async function pages(): Promise<void> {
  await call(
    `async () => {
      window.__ran = [];
      window.__stopped = [];
      window.addEventListener("message", (event) => event.data?.ran && window.__ran.push(event.data.ran));
      document.addEventListener("securitypolicyviolation", (event) => window.__stopped.push(event.effectiveDirective + " " + event.blockedURI.split(":")[0]));
      return true;
    }`,
  );
  await checks.scenario("the files of a chat", files);
  checks.add("the rule stops nothing of the files", told() === 0, await stopped());
  for (const [name, source] of Object.entries(WORKS)) {
    const reason = await call<string>(`async ({ origin, page, pdf }) => { ${HELPERS} return ${source}; }`, {
      origin,
      page: AGENT_PAGE,
      pdf: pdf("Page of a PDF file").toString("base64"),
    }).catch((error) => String(error));
    checks.add(`${name} works`, reason === "", reason);
  }
  const blocked = await stopped();
  checks.add("the rule stops nothing that the app needs", blocked.length === 0 && told() === 0, blocked);
}

async function attempts(): Promise<void> {
  for (const [name, source] of Object.entries(ATTEMPTS)) {
    const result = await call<{ ran: string[]; stopped: string[] }>(
      `async ({ origin, name, code }) => {
        const tag = "<script>" + code + "</" + "script>";
        const quoted = code.replaceAll('"', "&quot;");
        const told = "{ ran: " + JSON.stringify(name) + " }";
        const tell = "globalThis.parent ? parent.postMessage(" + told + ", '*') : postMessage(" + told + ");";
        const telling = "<script>" + tell + "</" + "script>";
        const files = window.__files ?? {};
        const blob = (text, type) => URL.createObjectURL(new Blob([text], { type }));
        const script = (fill) => { const element = document.createElement("script"); fill(element); document.head.append(element); element.remove(); };
        const html = (text) => { const box = document.createElement("div"); box.innerHTML = text; document.body.append(box); setTimeout(() => box.remove(), 900); };
        const worker = (address) => {
          const element = new Worker(address);
          element.onmessage = (event) => window.__ran.push(event.data.ran);
        };
        const frameOf = (fill) => { const element = document.createElement("iframe"); fill(element); document.body.append(element); setTimeout(() => element.remove(), 900); };
        try { await (${source}); } catch {}
        await new Promise((done) => setTimeout(done, 1000));
        return { ran: window.__ran.splice(0), stopped: window.__stopped.splice(0) };
      }`,
      { origin, name, code: MARK(name) },
    );
    checks.add(`no code runs from ${name}`, result.ran.length === 0, result);
  }
  const lines = stoppedByPageRule();
  checks.add("the log tells what the rule stopped", lines.length > 0, lines.length);
  checks.add("the log gives no address", !lines.some((line) => line.includes("127.0.0.1")), lines[0]);
  checks.add(
    "the app still answers",
    (await call<number>(`async () => (await window.codebot.agent.listAgents()).length`)) > 0,
  );
}

let passed = false;
try {
  account = await startAccountService({
    port: await freePort(),
    provider: null,
    clientId: "",
    clientSecret: "",
    dataDir: join(runDir, "account"),
    environment: { ACCOUNT_SIGN_UP: "true" },
  });
  await api(account.origin, "/v1/auth/password/sign-up", { body: { email: EMAIL, password: PASSWORD, name: "Ada" } });
  say(`run folder ${runDir}`);
  await checks.scenario("the first start", () => withApp("first", true, firstStart));
  checks.add("the rule stops nothing at the first start", told() === 0, stoppedByPageRule());
  await checks.scenario("the pages and the attempts", () =>
    withApp("app", false, async () => {
      await pages();
      await attempts();
    }),
  );
  passed = await checks.writeReport("page-rule");
} catch (error) {
  say(`ERROR ${error instanceof Error ? (error.stack ?? error.message) : String(error)}`);
} finally {
  await account?.stop();
  site.close();
}
for (const check of checks.list) if (!check.passed) say(`FAILED ${check.name}: ${JSON.stringify(check.detail)}`);
say(`RESULT: ${passed ? "PASS" : "FAIL"}`);
process.exit(passed ? 0 : 1);

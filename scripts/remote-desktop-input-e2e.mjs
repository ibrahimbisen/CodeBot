import { execFileSync, spawn } from "node:child_process";
import { mkdirSync, writeFileSync } from "node:fs";
import { createRequire } from "node:module";
import path from "node:path";
import { fileURLToPath } from "node:url";

const require = createRequire(import.meta.url);
const { webkit } = require(process.env.PLAYWRIGHT_CORE ?? "playwright-core");
const root = path.resolve(fileURLToPath(new URL(".", import.meta.url)), "..");
const argument = (name, fallback) => {
  const index = process.argv.indexOf(`--${name}`);
  return index > 0 ? process.argv[index + 1] : fallback;
};
const hostBinary = argument(
  "host",
  path.join(process.env.CARGO_TARGET_DIR ?? path.join(root, "target"), "debug/examples/remote_input_host"),
);
const legacyRef = argument("legacy-ref", "");
const outFile = argument("out", path.join(root, ".codebot-build/remote-desktop-input-e2e/report.json"));

const probe = `
  window.__sent = [];
  window.__pointerEvents = 0;
  window.addEventListener("pointermove", () => { window.__pointerEvents += 1; }, true);
  window.__behind = false;
  const realSend = WebSocket.prototype.send;
  WebSocket.prototype.send = function (data) {
    window.__socket = this;
    if (typeof data === "string") { try { window.__sent.push(JSON.parse(data)); } catch {} }
    return realSend.call(this, data);
  };
  const realAmount = Object.getOwnPropertyDescriptor(WebSocket.prototype, "bufferedAmount");
  Object.defineProperty(WebSocket.prototype, "bufferedAmount", { get() { return window.__behind ? 1000000 : realAmount.get.call(this); } });
  window.__lock = null;
  Element.prototype.requestPointerLock = function () { window.__lock = this; document.dispatchEvent(new Event("pointerlockchange")); return Promise.resolve(); };
  Object.defineProperty(Document.prototype, "pointerLockElement", { get() { return window.__lock; } });
  Document.prototype.exitPointerLock = function () { window.__lock = null; document.dispatchEvent(new Event("pointerlockchange")); };
  window.__fromParent = (data) => window.dispatchEvent(new MessageEvent("message", { data: Object.assign({ source: "codebot-remote-desktop" }, data), source: window.parent }));
`;
const dropNewHostMessages = `
  const RealSocket = WebSocket;
  window.WebSocket = class extends RealSocket {
    set onmessage(handler) {
      super.onmessage = (event) => {
        if (typeof event.data === "string") {
          try { if (["input", "pointerShape", "pointerAt"].includes(JSON.parse(event.data).type)) return; } catch {}
        }
        handler(event);
      };
    }
  };
`;

const legacySource = (file) =>
  execFileSync("git", ["-C", root, "show", `${legacyRef}:crates/host/src/${file}`], {
    encoding: "utf8",
    maxBuffer: 1 << 26,
  });
const legacyHtml = () => {
  const source = legacySource("remote_screen.rs");
  const start = source.indexOf('const VIEWER_HTML: &str = r#"') + 'const VIEWER_HTML: &str = r#"'.length;
  return source.slice(start, source.indexOf('"#;', start));
};
const legacyHasInput = () => legacyHtml().includes("__VIEWER_INPUT__");

function legacyPage(sessionId) {
  const html = legacyHtml();
  return html
    .replace("__VIEWER_INPUT__", () => legacySource("remote_screen/viewer_input.js"))
    .replace("__SESSION_PATH__", JSON.stringify(`/v1/remote-screen/sessions/${sessionId}`))
    .replace("__SESSION_ID__", JSON.stringify(sessionId))
    .replace("__CLIPBOARD_PART__", "16000");
}

async function startHost(options) {
  const child = spawn(hostBinary, ["--seconds", "180", ...options], { stdio: ["ignore", "pipe", "inherit"] });
  const info = await new Promise((resolve, reject) => {
    let text = "";
    child.stdout.on("data", (chunk) => {
      text += chunk;
      const line = text.split("\n").find((entry) => entry.startsWith("READY "));
      if (line) resolve(JSON.parse(line.slice(6)));
    });
    child.on("exit", () => reject(new Error("the test host ended")));
  });
  const base = `http://127.0.0.1:${info.port}`;
  return {
    info,
    stop: () => child.kill(),
    state: async () => (await fetch(`${base}/inputs`)).json(),
    reset: async () => {
      await sleep(120);
      await fetch(`${base}/reset`);
    },
    pointer: async (value) => {
      await fetch(`${base}/pointer`, { method: "POST", body: JSON.stringify(value) });
    },
  };
}

const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));
async function until(what, test, ms = 4000) {
  const limit = Date.now() + ms;
  for (;;) {
    const value = await test();
    if (value) return value;
    if (Date.now() > limit) throw new Error(`not in time: ${what}`);
    await sleep(25);
  }
}
const expect = (condition, what) => {
  if (!condition) throw new Error(what);
};

async function openViewer(browser, host, session, { legacy = false, oldHost = false } = {}) {
  const context = await browser.newContext({ viewport: { width: 960, height: 540 }, deviceScaleFactor: 2 });
  const page = await context.newPage();
  await page.addInitScript(probe);
  if (oldHost) await page.addInitScript(dropNewHostMessages);
  if (legacy)
    await page.route(session.viewer, (route) =>
      route.fulfill({ status: 200, contentType: "text/html; charset=utf-8", body: legacyPage(session.id) }),
    );
  await page.goto(`${session.viewer}#${session.grant}`);
  await until(
    "the first picture",
    () => page.evaluate(() => document.querySelector("canvas.video-stream").width > 0),
    15000,
  );
  if (!legacy && !oldHost)
    await until("the abilities of the host", () =>
      page.evaluate(() => document.querySelector("canvas.video-stream").dataset.cursor !== undefined),
    );
  let tries = 0;
  if (process.env.E2E_NO_WARMUP) tries = -1;
  await until("a mouse move in the page", async () => {
    if (tries < 0) return true;
    tries += 1;
    await page.mouse.move(4 + tries, 4);
    return page.evaluate(() => window.__pointerEvents > 0);
  });
  if (tries > 1) console.log(`NOTE the browser gave the first ${tries - 1} mouse moves to no page`);
  const canvas = () =>
    page.evaluate(() => {
      const element = document.querySelector("canvas.video-stream");
      const rect = element.getBoundingClientRect();
      const ghost = document.getElementById("host-pointer");
      return {
        cursor: element.dataset.cursor ?? "",
        style: element.style.cursor,
        layout: element.dataset.layout ?? "",
        width: element.width,
        height: element.height,
        rect: { left: rect.left, top: rect.top, width: rect.width, height: rect.height },
        rendering: element.style.imageRendering,
        ghost: ghost
          ? { shown: ghost.dataset.shown === "1", x: Number(ghost.dataset.x), y: Number(ghost.dataset.y) }
          : null,
        hint:
          document.getElementById("input-hint")?.style.display === "block"
            ? document.getElementById("input-hint").textContent
            : "",
      };
    });
  const sent = (clear = false) =>
    page.evaluate((reset) => {
      const all = window.__sent.filter((message) => !["ack", "ping", "hello", "keyframe"].includes(message.type));
      if (reset) window.__sent = [];
      return all;
    }, clear);
  const fire = (kind, type, init, extra) =>
    page.evaluate(
      ([eventKind, eventType, eventInit, more]) => {
        const element = document.querySelector("canvas.video-stream");
        const base = Object.assign(
          { bubbles: true, cancelable: true, pointerId: 1, isPrimary: true, pointerType: "mouse" },
          eventInit,
        );
        const event =
          eventKind === "pointer"
            ? new PointerEvent(eventType, base)
            : eventKind === "wheel"
              ? new WheelEvent(eventType, base)
              : eventKind === "key"
                ? new KeyboardEvent(eventType, base)
                : new Event(eventType, base);
        for (const [name, value] of Object.entries(more || {})) Object.defineProperty(event, name, { value });
        const before = window.__sent.length;
        (eventKind === "key" ? document : element).dispatchEvent(event);
        return window.__sent.slice(before);
      },
      [kind, type, init, extra],
    );
  host.page = () =>
    page.evaluate(
      () =>
        `${window.__pointerEvents} moves seen, sent ${window.__sent
          .filter((message) => message.type === "pointer")
          .map((message) => message.action)
          .join(",")}`,
    );
  const parent = (data) => page.evaluate((message) => window.__fromParent(message), data);
  return { page, context, canvas, sent, fire, parent };
}

const isMove = (input) => input.type === "pointer" && input.action === "move";
async function inputs(host, count, what) {
  const enough = async () => {
    const state = await host.state();
    return state.inputs.filter((input) => !isMove(input)).length >= count ? state : null;
  };
  const state = await until(what, enough).catch(async (error) => {
    throw new Error(
      `${error.message}; the host has: ${brief((await host.state()).inputs)}${host.page ? `; the page: ${await host.page()}` : ""}`,
    );
  });
  return state.inputs;
}
async function lastMove(host, what) {
  return (
    await until(what, async () => {
      const state = await host.state();
      return state.inputs.some(isMove) ? state : null;
    })
  ).inputs
    .filter(isMove)
    .at(-1);
}
const brief = (list) =>
  list.map((input) => [input.action, input.button ?? input.key, input.modifiers].join(":")).join(" ");

const checks = {
  async "1 pointer: the viewer draws the shape of the host, and the video has no pointer"({ host, viewer }) {
    expect(
      (await host.state()).videos.every((shown) => shown === false),
      "the host put the pointer in the video",
    );
    await until("the picture of the pointer", async () => (await viewer.canvas()).cursor.startsWith("picture:"));
    expect((await viewer.canvas()).style.includes("url("), "the cursor of the canvas is not the picture of the host");
    await host.pointer({ shape: "text" });
    await until("the text shape", async () => (await viewer.canvas()).cursor === "text");
    await host.pointer({ visible: false });
    await until("the hidden pointer", async () => (await viewer.canvas()).cursor === "none");
    await host.pointer({ visible: true, shape: "arrow" });
    await until("the arrow again", async () => (await viewer.canvas()).cursor.startsWith("picture:"));
  },
  async "1 pointer: the viewer follows the host when another person moves the pointer"({ host, viewer }) {
    await viewer.page.mouse.move(300, 200);
    const mine = await lastMove(host, "my move");
    await host.pointer({ x: mine.x, y: mine.y });
    await sleep(700);
    expect(!(await viewer.canvas()).ghost.shown, "a second pointer shows for my own move");
    await host.pointer({ x: 0.9, y: 0.1 });
    const followed = await until("the pointer of the host", async () => {
      const state = await viewer.canvas();
      return state.ghost.shown ? state : null;
    });
    expect(
      Math.abs(followed.ghost.x - 0.9) < 0.001 && Math.abs(followed.ghost.y - 0.1) < 0.001,
      "the host pointer is at the wrong place",
    );
    await viewer.page.mouse.move(320, 210);
    await until("my own pointer again", async () => !(await viewer.canvas()).ghost.shown);
  },
  async "2 moves: a move goes out at once, and moves join only when the channel is behind"({ viewer }) {
    const now = await viewer.fire("pointer", "pointermove", { clientX: 200, clientY: 150 });
    expect(
      now.length === 1 && now[0].action === "move",
      `a move was not sent in the event itself (${now.length} messages)`,
    );
    await viewer.page.evaluate(() => {
      window.__behind = true;
    });
    await viewer.sent(true);
    for (let step = 0; step < 6; step += 1)
      await viewer.fire("pointer", "pointermove", { clientX: 210 + step * 10, clientY: 150 });
    expect((await viewer.sent()).length === 0, "moves were sent while the channel was behind");
    await viewer.page.evaluate(() => {
      window.__behind = false;
    });
    const joined = await until("the joined move", async () => {
      const all = await viewer.sent();
      return all.length > 0 ? all : null;
    });
    await sleep(60);
    const all = await viewer.sent();
    expect(all.length === 1 && joined[0].action === "move", `expected one joined move, got ${all.length}`);
    const area = (await viewer.canvas()).rect;
    const side = Math.min(area.width, area.height);
    expect(
      Math.abs(all[0].x - (260 - (area.left + (area.width - side) / 2)) / side) < 0.01,
      "the joined move is not the last position",
    );
  },
  async "3 buttons: two buttons are down together, with the middle button and a modifier"({ host, viewer }) {
    const mouse = viewer.page.mouse;
    await mouse.move(400, 300);
    await mouse.down({ button: "left" });
    await mouse.down({ button: "right" });
    await mouse.move(420, 310);
    await mouse.up({ button: "right" });
    await mouse.up({ button: "left" });
    await viewer.page.keyboard.down("Shift");
    await mouse.down({ button: "middle" });
    await mouse.move(450, 330);
    await mouse.up({ button: "middle" });
    await viewer.page.keyboard.up("Shift");
    const got = (await inputs(host, 8, "the chord")).filter(
      (input) => input.type === "pointer" && input.action !== "move",
    );
    expect(
      brief(got) === "down:left:0 down:right:0 up:right:0 up:left:0 down:middle:8 up:middle:8",
      `the host got: ${brief(got)}`,
    );
  },
  async "3 buttons: back and forward, a double click, and exact wheel steps"({ host, viewer }) {
    await viewer.fire("pointer", "pointermove", { clientX: 300, clientY: 300, buttons: 8 });
    await viewer.fire("pointer", "pointermove", { clientX: 300, clientY: 300, buttons: 0 });
    await viewer.fire("pointer", "pointermove", { clientX: 300, clientY: 300, buttons: 16 });
    await viewer.fire("pointer", "pointermove", { clientX: 300, clientY: 300, buttons: 0 });
    await viewer.page.mouse.dblclick(350, 250);
    await viewer.fire("wheel", "wheel", { clientX: 350, clientY: 250, deltaY: -3, deltaMode: 1 });
    await viewer.fire("wheel", "wheel", { clientX: 350, clientY: 250, deltaY: 0.5, deltaMode: 0 });
    const got = (await inputs(host, 10, "the buttons and the wheel")).filter((input) => input.action !== "move");
    expect(
      brief(got.slice(0, 4)) === "down:back:0 up:back:0 down:forward:0 up:forward:0",
      `the host got: ${brief(got)}`,
    );
    const presses = got
      .filter((input) => input.action === "down" && input.button === "left")
      .map((input) => input.clickCount);
    expect(presses.join() === "1,2", `the click counts are ${presses.join()}`);
    const wheels = got.filter((input) => input.action === "wheel");
    expect(wheels[0].stepY === -1 && wheels[0].deltaY === -48, `a wheel step is ${JSON.stringify(wheels[0])}`);
    expect(
      wheels[1].deltaY === 0.5 && wheels[1].stepY === undefined,
      `a smooth scroll is ${JSON.stringify(wheels[1])}`,
    );
  },
  async "3 buttons: no button and no key stays down after a lost focus or a cancelled press"({ host, viewer }) {
    await viewer.page.mouse.move(380, 280);
    await viewer.page.mouse.down({ button: "left" });
    await viewer.page.keyboard.down("a");
    await viewer.page.evaluate(() => window.dispatchEvent(new Event("blur")));
    let got = await inputs(host, 4, "the release after the lost focus");
    expect(
      brief(got.filter((input) => input.action === "up")) === "up:a:0 up:left:0",
      `after the lost focus the host got: ${brief(got)}`,
    );
    await viewer.page.mouse.up({ button: "left" });
    await viewer.page.keyboard.up("a");
    await host.reset();
    await viewer.fire("pointer", "pointerdown", { clientX: 380, clientY: 280, buttons: 4, button: 1 });
    await viewer.fire("pointer", "pointercancel", { clientX: 380, clientY: 280 });
    got = await inputs(host, 2, "the release after the cancel");
    expect(brief(got) === "down:middle:0 up:middle:0", `after the cancel the host got: ${brief(got)}`);
  },
  async "4 relative mouse: the pointer lock sends distances, and Esc ends it"({ host, viewer }) {
    await viewer.parent({ type: "pointer-lock" });
    expect((await viewer.canvas()).hint.includes("Click"), "no hint to click the screen");
    await viewer.fire("pointer", "pointerdown", { clientX: 300, clientY: 200, buttons: 1, button: 0 });
    expect(
      await viewer.page.evaluate(() => window.__lock === document.querySelector("canvas.video-stream")),
      "the pointer is not locked",
    );
    expect((await viewer.canvas()).hint.includes("Esc"), "no hint for the way out");
    await viewer.fire("pointer", "pointerup", { clientX: 300, clientY: 200, buttons: 0, button: 0 });
    await viewer.fire("pointer", "pointermove", { clientX: 300, clientY: 200 }, { movementX: 5, movementY: -3 });
    await viewer.fire(
      "pointer",
      "pointermove",
      { clientX: 300, clientY: 200, buttons: 4 },
      { movementX: 2.5, movementY: 0.5 },
    );
    await viewer.fire(
      "pointer",
      "pointermove",
      { clientX: 300, clientY: 200, buttons: 0 },
      { movementX: 0.5, movementY: 0.5 },
    );
    const got = await inputs(host, 5, "the relative moves");
    expect(
      got.every((input) => input.action !== "down" || input.button === "middle"),
      "the click that locks the pointer went to the host",
    );
    const moves = got.filter((input) => input.action === "moveBy").map((input) => `${input.deltaX},${input.deltaY}`);
    expect(moves.join(" ") === "5,-3 2,0 1,1", `the relative moves are ${moves.join(" ")}`);
    await host.reset();
    await viewer.page.keyboard.press("Escape");
    expect(await viewer.page.evaluate(() => window.__lock === null), "Esc did not release the pointer");
    await viewer.page.keyboard.press("b");
    const after = await inputs(host, 2, "a key after the release");
    expect(
      after.every((input) => input.key === "b"),
      "Esc went to the host",
    );
  },
  async "5 pinch: a pinch is Ctrl and the wheel on a Windows host"({ host, viewer }) {
    await viewer.page.mouse.move(480, 270);
    await host.reset();
    await viewer.fire("other", "gesturestart", {}, { scale: 1, clientX: 480, clientY: 270 });
    await viewer.fire("other", "gesturechange", {}, { scale: 1.2, clientX: 480, clientY: 270 });
    await viewer.fire("other", "gesturechange", {}, { scale: 1.5, clientX: 480, clientY: 270 });
    await viewer.fire("other", "gestureend", {}, { scale: 1.5, clientX: 480, clientY: 270 });
    const got = await inputs(host, 2, "the zoom");
    expect(
      got.length === 2 && got.every((input) => input.action === "wheel" && input.modifiers === 2 && input.deltaY < 0),
      `the host got: ${JSON.stringify(got)}`,
    );
    expect(
      Math.abs(got[0].deltaY + got[1].deltaY + Math.log(1.5) * 400) < 0.01,
      "the wheel distance is not the size of the pinch",
    );
  },
  async "6 keys: Command is Control and Option is Alt on a Windows host"({ host, viewer }) {
    const keyboard = viewer.page.keyboard;
    await keyboard.down("Meta");
    await keyboard.press("c");
    await keyboard.up("Meta");
    let got = await inputs(host, 4, "the copy shortcut");
    expect(
      brief(got) === "down:Control:2 down:c:2 up:c:2 up:Control:0" &&
        got[0].code === "ControlLeft" &&
        got[1].code === "KeyC",
      `Command and C gave: ${brief(got)}`,
    );
    await host.reset();
    await viewer.fire("key", "keydown", { key: "Dead", code: "KeyE", altKey: true });
    await viewer.fire("key", "keyup", { key: "Dead", code: "KeyE", altKey: true });
    await viewer.fire("key", "keydown", { key: "@", code: "KeyL", altKey: true });
    await viewer.fire("key", "keyup", { key: "@", code: "KeyL", altKey: true });
    got = await inputs(host, 4, "Option and a letter");
    expect(brief(got) === "down:e:1 up:e:1 down:@:1 up:@:1", `Option and a key gave: ${brief(got)}`);
  },
  async "6 keys: the switch Use Mac shortcuts, the Windows key, F-keys, Delete and Ctrl+Alt+Del"({ host, viewer }) {
    await viewer.parent({ type: "input-options", macShortcuts: false });
    await viewer.page.keyboard.down("Meta");
    await viewer.page.keyboard.up("Meta");
    let got = await inputs(host, 2, "Command as the Windows key");
    expect(
      brief(got) === "down:Meta:4 up:Meta:0" && got[0].code === "MetaRight",
      `with the switch off, Command gave: ${brief(got)} ${got[0].code}`,
    );
    await viewer.parent({ type: "input-options", macShortcuts: true });
    await host.reset();
    for (const key of ["windows", "F5", "Delete", "secure-attention", "KeyA"])
      await viewer.parent({ type: "key", key });
    got = await inputs(host, 7, "the keys of the menu");
    expect(
      brief(got) === "down:Meta:4 up:Meta:0 down:F5:0 up:F5:0 down:Delete:0 up:Delete:0 secureAttention::",
      `the menu keys gave: ${brief(got)}`,
    );
    expect(got[0].code === "MetaRight", "the Windows key has the wrong code");
  },
  async "7 sharp picture: the actual size mode shows one picture pixel on one screen pixel"({ host, viewer }) {
    await viewer.parent({ type: "input-options", actualSize: true });
    const state = await until("the actual size", async () => {
      const now = await viewer.canvas();
      return now.layout === "actual" ? now : null;
    });
    expect(
      state.rect.width === state.width / 2 && state.rect.height === state.height / 2,
      `the canvas is ${state.rect.width} wide for ${state.width} pixels at 2 pixels a point`,
    );
    expect(
      state.rendering === "pixelated" && Number.isInteger(state.rect.left * 2) && Number.isInteger(state.rect.top * 2),
      "the picture is not on whole screen pixels",
    );
    await viewer.page.mouse.move(state.rect.left + state.rect.width / 2, state.rect.top + state.rect.height / 2);
    const at = await lastMove(host, "a move in the actual size");
    expect(Math.abs(at.x - 0.5) < 0.01 && Math.abs(at.y - 0.5) < 0.01, `the middle of the picture is ${at.x}, ${at.y}`);
    await viewer.parent({ type: "input-options", actualSize: false });
    await until("the fitted size", async () => (await viewer.canvas()).layout === "fit");
  },
  async "9 copy: a copy that the frame may not write goes to the window until it is written"({ viewer }) {
    await viewer.page.evaluate(() => {
      window.__writes = [];
      window.__toWindow = [];
      Object.defineProperty(navigator, "clipboard", {
        configurable: true,
        value: {
          writeText: (text) => {
            window.__writes.push(text);
            return Promise.reject(new Error("refused"));
          },
        },
      });
      window.addEventListener("message", (event) => {
        if (event.data?.type === "viewer-copied") window.__toWindow.push(event.data.text);
      });
    });
    await viewer.page.mouse.move(300, 300);
    await viewer.page.evaluate(() => {
      for (const [part, text] of ["from the ", "host"].entries()) {
        window.__socket.dispatchEvent(
          new MessageEvent("message", {
            data: JSON.stringify({ type: "clipboard", id: "c1", part, last: part === 1, text }),
          }),
        );
      }
    });
    await until("the copy for the window", async () =>
      (await viewer.page.evaluate(() => window.__toWindow.join("|"))) === "from the host" ? true : null,
    );
    await viewer.page.evaluate(() => window.__fromParent({ type: "copy-written", text: "from the host" }));
    await viewer.page.mouse.down();
    await viewer.page.mouse.up();
    await sleep(200);
    const writes = await viewer.page.evaluate(() => window.__writes.length);
    expect(writes === 1, `the viewer wrote the copy ${writes} times`);
  },
  async "8 watch only: a viewer that may only watch sends no input"({ host, viewer }) {
    await viewer.parent({ type: "input-options", control: false });
    await viewer.sent(true);
    await viewer.page.mouse.move(300, 300);
    await viewer.page.mouse.down();
    await viewer.page.mouse.up();
    await viewer.page.mouse.wheel(0, 100);
    await viewer.page.keyboard.press("a");
    await viewer.fire("other", "gesturechange", {}, { scale: 1.3, clientX: 300, clientY: 300 });
    for (const key of ["windows", "Delete", "secure-attention"]) await viewer.parent({ type: "key", key });
    await viewer.parent({ type: "pointer-lock" });
    await viewer.fire("pointer", "pointerdown", { clientX: 300, clientY: 200, buttons: 1, button: 0 });
    await sleep(200);
    const out = (await viewer.sent()).filter((message) =>
      ["pointer", "key", "text", "clipboard"].includes(message.type),
    );
    expect(out.length === 0, `the viewer sent: ${JSON.stringify(out)}`);
    expect((await host.state()).inputs.length === 0, "input reached the host");
    expect(await viewer.page.evaluate(() => window.__lock === null), "the pointer was locked");
    await viewer.parent({ type: "input-options", control: true });
  },
};

async function runChecks(browser, results, label, hostOptions, viewerOptions, names) {
  const host = await startHost(hostOptions);
  try {
    const viewer = await openViewer(browser, host, host.info.sessions[0], viewerOptions);
    for (const name of names) {
      await host.reset();
      await viewer.sent(true);
      try {
        await checks[name]({ host, viewer });
        results.push({ run: label, check: name, pass: true });
      } catch (error) {
        results.push({ run: label, check: name, pass: false, detail: String(error.message ?? error) });
        await viewer.page
          .evaluate(() => {
            window.__behind = false;
            window.__lock = null;
          })
          .catch(() => undefined);
        await viewer.page.mouse.up().catch(() => undefined);
      }
    }
    await viewer.context.close();
    const released = await until("the release after the viewer closed", async () =>
      (await host.state()).released >= 1 ? true : null,
    ).catch(() => false);
    results.push({
      run: label,
      check: "3 buttons: the host releases all input when the connection drops",
      pass: released === true,
    });
  } finally {
    host.stop();
  }
}

async function single(results, label, check, body) {
  try {
    await body();
    results.push({ run: label, check, pass: true });
  } catch (error) {
    results.push({ run: label, check, pass: false, detail: String(error.message ?? error) });
  }
}

const browser = await webkit.launch({ headless: true });
const results = [];
const before = [];
const all = Object.keys(checks);
try {
  await runChecks(
    browser,
    results,
    "new viewer, new Windows host",
    ["--platform", "win32", "--secure-attention", "1"],
    {},
    all,
  );

  const mac = await startHost(["--platform", "darwin"]);
  try {
    const viewer = await openViewer(browser, mac, mac.info.sessions[0]);
    await single(results, "new viewer, new Mac host", "5 pinch: a pinch is a pinch on a Mac host", async () => {
      await viewer.page.mouse.move(480, 270);
      await mac.reset();
      await viewer.fire("other", "gesturestart", {}, { scale: 1, clientX: 480, clientY: 270 });
      await viewer.fire("other", "gesturechange", {}, { scale: 1.25, clientX: 480, clientY: 270 });
      await viewer.fire("other", "gestureend", {}, { scale: 1.25, clientX: 480, clientY: 270 });
      const got = await inputs(mac, 3, "the pinch");
      expect(
        got.map((input) => `${input.action}:${input.phase}:${input.scale}`).join(" ") ===
          "pinch:start:1 pinch:change:1.25 pinch:end:1",
        `the host got: ${JSON.stringify(got)}`,
      );
    });
    await single(results, "new viewer, new Mac host", "6 keys: Command stays Command on a Mac host", async () => {
      await mac.reset();
      await viewer.page.keyboard.down("Meta");
      await viewer.page.keyboard.press("c");
      await viewer.page.keyboard.up("Meta");
      const got = await inputs(mac, 4, "the copy shortcut");
      expect(
        brief(got) === "down:Meta:4 down:c:4 up:c:4 up:Meta:0" && got[0].code === "MetaLeft",
        `Command and C gave: ${brief(got)}`,
      );
    });
    await viewer.context.close();
  } finally {
    mac.stop();
  }

  const pair = await startHost(["--platform", "win32", "--sessions", "2"]);
  try {
    const first = await openViewer(browser, pair, pair.info.sessions[0]);
    const second = await openViewer(browser, pair, pair.info.sessions[1]);
    await single(
      results,
      "two new viewers",
      "1 pointer: each viewer has its own pointer and sees the moves of the other one",
      async () => {
        await second.page.mouse.move(200, 200);
        await sleep(500);
        await pair.reset();
        await first.page.mouse.move(600, 400);
        const mine = await lastMove(pair, "the move of the first viewer");
        await pair.pointer({ x: mine.x, y: mine.y });
        await until("the pointer of the first viewer in the second one", async () => {
          const state = await second.canvas();
          return (
            state.ghost.shown && Math.abs(state.ghost.x - mine.x) < 0.001 && Math.abs(state.ghost.y - mine.y) < 0.001
          );
        });
        await sleep(500);
        expect(!(await first.canvas()).ghost.shown, "the first viewer shows a second pointer for its own move");
        expect((await pair.state()).videos.join() === "false,false", "a video has the pointer in it");
      },
    );
    await first.context.close();
    await second.context.close();
  } finally {
    pair.stop();
  }

  const old = await startHost(["--platform", "darwin", "--abilities", "none"]);
  try {
    const viewer = await openViewer(browser, old, old.info.sessions[0], { oldHost: true });
    await single(
      results,
      "new viewer, old host",
      "compatibility: the old input works and no new message is sent",
      async () => {
        await viewer.page.mouse.move(300, 200);
        await viewer.page.mouse.down();
        await viewer.page.mouse.up();
        await viewer.page.keyboard.press("a");
        await viewer.fire("pointer", "pointermove", { clientX: 300, clientY: 300, buttons: 8 });
        await viewer.fire("pointer", "pointermove", { clientX: 300, clientY: 300, buttons: 0 });
        await viewer.fire("other", "gesturechange", {}, { scale: 1.3, clientX: 300, clientY: 300 });
        await viewer.parent({ type: "pointer-lock" });
        await viewer.fire("wheel", "wheel", { clientX: 350, clientY: 250, deltaY: -3, deltaMode: 1 });
        const got = (await inputs(old, 5, "the old input")).filter((input) => input.action !== "move");
        expect(brief(got) === "down:left:0 up:left:0 down:a:0 up:a:0 wheel:left:0", `the host got: ${brief(got)}`);
        const sent = await viewer.sent();
        expect(
          sent.every(
            (message) =>
              ["move", "down", "up", "wheel"].includes(message.action) &&
              message.stepY === undefined &&
              !["back", "forward"].includes(message.button),
          ),
          `the viewer sent a new message: ${JSON.stringify(sent)}`,
        );
        const state = await viewer.canvas();
        expect(state.cursor === "" || state.cursor === "default", "the viewer changed its pointer without the host");
        expect((await old.state()).videos.join() === "true", "the pointer is not in the video");
      },
    );
    await viewer.context.close();
  } finally {
    old.stop();
  }

  if (legacyRef && legacyHasInput()) {
    await runChecks(
      browser,
      results,
      `old viewer (${legacyRef}), new Windows host`,
      ["--platform", "win32", "--secure-attention", "1"],
      { legacy: true },
      all,
    );
  } else if (legacyRef) {
    const host = await startHost(["--platform", "darwin"]);
    try {
      const viewer = await openViewer(browser, host, host.info.sessions[0], { legacy: true });
      await single(
        results,
        `old viewer (${legacyRef}), new host`,
        "compatibility: the old viewer works as before",
        async () => {
          await viewer.page.mouse.move(300, 200);
          await viewer.page.mouse.down();
          await viewer.page.mouse.up();
          await viewer.page.keyboard.press("a");
          await viewer.page.mouse.wheel(0, 40);
          const got = (await inputs(host, 5, "the old input")).filter((input) => input.action !== "move");
          expect(brief(got) === "down:left:0 up:left:0 down:a:0 up:a:0 wheel:left:0", `the host got: ${brief(got)}`);
          expect((await host.state()).videos.join() === "true", "the pointer is not in the video of the old viewer");
        },
      );
      await viewer.context.close();
    } finally {
      host.stop();
    }
    await runChecks(
      browser,
      before,
      `before (${legacyRef})`,
      ["--platform", "win32", "--secure-attention", "1"],
      { legacy: true },
      all,
    );
  }
} finally {
  await browser.close();
}

const failed = results.filter((result) => !result.pass);
const fixes = before.filter((result) => all.includes(result.check));
const report = {
  at: new Date().toISOString(),
  passed: results.length - failed.length,
  failed: failed.length,
  results,
  before: before.length
    ? {
        ref: legacyRef,
        failedAsExpected: fixes.filter((result) => !result.pass).length,
        passedAlready: fixes.filter((result) => result.pass).map((result) => result.check),
        results: before,
      }
    : null,
};
mkdirSync(path.dirname(outFile), { recursive: true });
writeFileSync(outFile, `${JSON.stringify(report, null, 2)}\n`);
for (const result of results)
  console.log(
    `${result.pass ? "PASS" : "FAIL"}  [${result.run}] ${result.check}${result.pass ? "" : `\n      ${result.detail ?? ""}`}`,
  );
for (const result of fixes)
  console.log(
    `BEFORE ${result.pass ? "passed already" : "failed"}  ${result.check}${result.pass ? "" : `\n      ${result.detail ?? ""}`}`,
  );
console.log(`${report.passed} passed, ${report.failed} failed; report: ${outFile}`);
process.exit(failed.length > 0 ? 1 : 0);

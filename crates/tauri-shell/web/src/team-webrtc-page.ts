// The hidden Team WebRTC page in Tauri (Electron: `team-webrtc.html` with the preload `src/preload/team-webrtc.ts`).
//
// The page code `src/renderer/src/features/team/team-webrtc.ts` is unchanged: it waits for a `MessagePort` that comes
// with the window message "codebot-team-webrtc-port". Electron's preload gets that port from the main process. Here
// this file makes a `MessageChannel`, gives the page one port, and joins the other port to the shell
// (crates/tauri-shell/src/team_webrtc.rs):
//
// - shell -> page: a Tauri channel that the command `team_webrtc_port` opens; each message is one frame;
// - page -> shell: the command `team_webrtc_post` with the frame as the raw request body.
//
// The frames: `team-webrtc-frames.ts`.
import "../../../../src/renderer/src/features/team/team-webrtc";
import type { DynamicRecord } from "../../../../packages/contracts/src/runtime-values";
import type { TauriGlobal } from "./tauri-global";
import { decodeAnswer, decodeFrame, encodeFrame, frameBytes } from "./team-webrtc-frames";

const PORT_MESSAGE = "codebot-team-webrtc-port";
const READ_RETRY_MS = 250;
const READ_AGAIN_MS = 10_000;
const SHELL_CHECK_MS = 10_000;
const SHELL_SILENT_MS = 100_000;
const SLEPT_MS = 30_000;

/** Tauri's globals as far as this page uses them (`app.withGlobalTauri`). */
type PageTauri = {
  core: Pick<TauriGlobal["core"], "invoke"> & { Channel: NonNullable<TauriGlobal["core"]["Channel"]> };
};

/** Joins a new channel's `port1` to the shell and hands `port2` to the page code. */
export async function connectPage(tauri: PageTauri, target: Window): Promise<void> {
  const { port1, port2 } = new MessageChannel();
  let sequence = 0;
  const shell = watchShell(() => port1.postMessage({ type: "close", commandId: "shell-silent" }));
  port1.onmessage = (event: MessageEvent) => {
    if (shell.silent()) return;
    const frame = encodeFrame(event.data, sequence);
    sequence += 1;
    // A failed post means the shell dropped the page; the bridge's liveness check then stops it.
    void tauri.core.invoke("team_webrtc_post", frame).catch(() => undefined);
  };
  port1.start();
  const reader = createReader(tauri, (message) => {
    if (shell.silent()) return;
    shell.heard();
    port1.postMessage(message, message.data instanceof ArrayBuffer ? [message.data] : []);
  });
  const channel = new tauri.core.Channel();
  channel.onmessage = (message) => {
    const bytes = frameBytes(message);
    if (!bytes || bytes.length === 0 || !reader.take(bytes)) reader.read();
  };
  await tauri.core.invoke("team_webrtc_port", { channel });
  reader.read();
  target.postMessage(PORT_MESSAGE, "*", [port2]);
}

function watchShell(closeConnections: () => void) {
  let heardAt = Date.now();
  let checkedAt = heardAt;
  let silent = false;
  const timer = setInterval(() => {
    const now = Date.now();
    if (now - checkedAt > SLEPT_MS) heardAt = now;
    checkedAt = now;
    if (now - heardAt <= SHELL_SILENT_MS) return;
    clearInterval(timer);
    closeConnections();
    silent = true;
  }, SHELL_CHECK_MS);
  return {
    heard: () => {
      heardAt = Date.now();
    },
    silent: () => silent,
  };
}

function createReader(tauri: PageTauri, deliver: (message: DynamicRecord) => void) {
  let expected = 0;
  let reading = false;
  let signalled = false;
  let turn = 0;
  let timer = 0;

  const take = (bytes: Uint8Array): boolean => {
    const frame = decodeFrame(bytes);
    if (!frame || frame.sequence === null || frame.sequence > expected) return false;
    if (frame.sequence === expected) {
      expected += 1;
      deliver(frame.message);
    }
    return true;
  };

  const readAfter = (delay: number): void => {
    clearTimeout(timer);
    timer = window.setTimeout(start, delay);
  };

  const start = (): void => {
    turn += 1;
    void answer(turn);
  };

  const answer = async (current: number): Promise<void> => {
    reading = true;
    signalled = false;
    readAfter(READ_AGAIN_MS);
    let complete = false;
    let more = false;
    try {
      const bytes = frameBytes(await tauri.core.invoke("team_webrtc_read", { from: expected }));
      if (!bytes || bytes.length === 0) throw new Error("The answer of the app is empty.");
      const batch = decodeAnswer(bytes);
      complete = batch.frames.every(take);
      more = batch.more;
    } catch {
      complete = false;
    }
    if (current !== turn) return;
    reading = false;
    if (!complete) readAfter(READ_RETRY_MS);
    else if (more || signalled) start();
  };

  const read = (): void => {
    if (reading) signalled = true;
    else start();
  };

  return { take, read };
}

const tauri = typeof window === "undefined" ? undefined : window.__TAURI__;
const Channel = tauri?.core.Channel;
if (tauri && Channel) void connectPage({ core: { invoke: tauri.core.invoke, Channel } }, window);

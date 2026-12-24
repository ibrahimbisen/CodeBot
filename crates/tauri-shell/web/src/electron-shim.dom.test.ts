import { afterEach, describe, expect, it, vi } from "vitest";
import { isDynamicRecord } from "../../../../packages/contracts/src/runtime-values";
import { errorReference, normalizeMessage } from "../../../../packages/user-errors/src/reference";
import { decodeBrowserLiveViewEvent } from "../../../../src/preload/browser-decoding";
import { LIVE_VIEW_EVENT, type TauriChannel } from "./browser-live-view";
import { BIG_IMPORT_BYTES, ipcRenderer, remoteMethodError } from "./electron-shim";
import { decodeBytes, encodeBytes } from "./ipc-bytes";

type EventCallback = (event: { payload: unknown }) => void;
type Invoke = (cmd: string, args?: unknown, options?: unknown) => Promise<unknown>;

/** The shim subscribes to `codebot://ipc` once per page, so the callback it gave stays valid for every later test. */
let callback: EventCallback | undefined;

/**
 * Tauri's globals as a webview has them: the API object and the internals with this webview's label. `keep: false` for
 * a fresh copy of the shim, which must not take the callback of the page's shim away from the other tests.
 */
function installTauri(invoke: Invoke, label: string | null = "main", keep = true) {
  const listen = vi.fn((name: string, cb: EventCallback, _options?: unknown) => {
    expect(name).toBe("codebot://ipc");
    if (keep) callback = cb;
    return Promise.resolve(() => {});
  });
  Object.assign(window, { __TAURI__: { core: { invoke }, event: { listen } } });
  if (label !== null) Object.assign(window, { __TAURI_INTERNALS__: { metadata: { currentWebview: { label } } } });
  return { emit: (payload: unknown) => callback?.({ payload }), listen };
}

/** A new copy of the shim, which has not subscribed yet. */
async function freshShim(): Promise<typeof import("./electron-shim")> {
  vi.resetModules();
  return import("./electron-shim");
}

const SAVE = { name: "Plan – Q3 #2.png", mime: "image/png", bytes: new Uint8Array([137, 80, 78, 71]) };

describe("the Electron shim of the Tauri shell", () => {
  afterEach(() => {
    Reflect.deleteProperty(window, "__TAURI__");
    Reflect.deleteProperty(window, "__TAURI_INTERNALS__");
  });

  it("sends every invoke to ipc_invoke with the channel and all arguments", async () => {
    const invoke = vi.fn(() => Promise.resolve({ ok: true }));
    installTauri(invoke);
    await expect(ipcRenderer.invoke("explorer:list", { serverId: "local" }, 2)).resolves.toEqual({ ok: true });
    expect(invoke).toHaveBeenCalledWith("ipc_invoke", { channel: "explorer:list", args: [{ serverId: "local" }, 2] });
  });

  it("gives a dropped file the id that the shell made for it, without a call to a channel", async () => {
    const invoke = vi.fn(() => Promise.reject("channel not implemented in the Rust shell: app:grant-file"));
    installTauri(invoke);
    await expect(ipcRenderer.invoke("app:grant-file", "obc-file:1a2b")).resolves.toBe("obc-file:1a2b");
    expect(invoke).not.toHaveBeenCalled();
  });

  it("rejects like Electron, so the renderer's error text rules keep working", async () => {
    installTauri(() => Promise.reject("serverId is required."));
    const error = await ipcRenderer.invoke("storage:get-machine-load", {}).catch((e: unknown) => e);
    if (!(error instanceof Error)) throw new Error("the shim must reject with an Error");
    expect(error.message).toBe("Error invoking remote method 'storage:get-machine-load': Error: serverId is required.");
    expect(normalizeMessage(error)).toBe("serverId is required.");
    expect(remoteMethodError("a:b", new Error("x")).message).toBe("Error invoking remote method 'a:b': Error: x");
    expect(remoteMethodError("browser:open", "TypeError: Invalid URL").message).toBe(
      "Error invoking remote method 'browser:open': TypeError: Invalid URL",
    );
    expect(remoteMethodError("auth:sign-in", "SyntaxError: Unexpected token").message).toBe(
      "Error invoking remote method 'auth:sign-in': SyntaxError: Unexpected token",
    );
    expect(remoteMethodError("a:b", "Not a TypeError: x").message).toBe(
      "Error invoking remote method 'a:b': Error: Not a TypeError: x",
    );
    expect(remoteMethodError("a:b", { code: 1 }).message).toBe(
      "Error invoking remote method 'a:b': Error: {\"code\":1}",
    );
  });

  it("keeps the reference of an error, as Electron's withReference sends it", async () => {
    installTauri(() => Promise.reject("Error[ref:errno/EACCES]: permission denied, open '/x'"));
    const error = await ipcRenderer.invoke("explorer:write", {}).catch((e: unknown) => e);
    if (!(error instanceof Error)) throw new Error("the shim must reject with an Error");
    expect(error.message).toBe(
      "Error invoking remote method 'explorer:write': Error[ref:errno/EACCES]: permission denied, open '/x'",
    );
    expect(errorReference(error)).toBe("errno/EACCES");
    expect(normalizeMessage(error)).toBe("permission denied, open '/x'");
    expect(remoteMethodError("a:b", "Error[ref:bad ref]: x").message).toBe(
      "Error invoking remote method 'a:b': Error: Error[ref:bad ref]: x",
    );
  });

  it("carries the velm group: calls to ipc_invoke, and the three events to their listeners", async () => {
    const invoke = vi.fn(() => Promise.resolve({ state: "disabled" }));
    const { emit } = installTauri(invoke);
    await ipcRenderer.invoke("velm:status");
    expect(invoke).toHaveBeenCalledWith("ipc_invoke", { channel: "velm:status", args: [] });
    const seen: [string, unknown][] = [];
    const channels = ["velm:changed", "velm:open-requested", "velm:flush-requested"];
    const listeners = channels.map((channel) => {
      const listener = (_event: unknown, value: unknown) => seen.push([channel, value]);
      ipcRenderer.on(channel, listener);
      return listener;
    });
    emit({ channel: "velm:changed", value: { state: "running" } });
    emit({ channel: "velm:open-requested", value: { id: "plan", title: "Plan" } });
    emit({ channel: "velm:flush-requested", value: { id: 1 } });
    channels.forEach((channel, index) => {
      const listener = listeners[index];
      if (listener) ipcRenderer.removeListener(channel, listener);
    });
    expect(seen).toEqual([
      ["velm:changed", { state: "running" }],
      ["velm:open-requested", { id: "plan", title: "Plan" }],
      ["velm:flush-requested", { id: 1 }],
    ]);
  });

  it("sends bytes as {$bytes: base64} and gives them back as a Uint8Array, as Electron's structured clone keeps them", async () => {
    const audio = new Uint8Array([0, 1, 2, 253, 254, 255]);
    const pcm = { $bytes: "AAEC/f7/" };
    const invoke = vi.fn<Invoke>(() => Promise.resolve({ pcm, sampleRate: 24_000, list: [pcm, { $bytes: 1 }] }));
    const { emit } = installTauri(invoke);
    const answer = await ipcRenderer.invoke("voice:transcribe", { audio, nested: [audio.buffer] }, "text");
    expect(invoke).toHaveBeenCalledWith("ipc_invoke", {
      channel: "voice:transcribe",
      args: [{ audio: pcm, nested: [pcm] }, "text"],
    });
    expect(answer).toEqual({ pcm: audio, sampleRate: 24_000, list: [audio, { $bytes: 1 }] });
    if (!isDynamicRecord(answer)) throw new Error("the answer must be a record");
    expect(answer.pcm).toBeInstanceOf(Uint8Array);
    // Only the `$bytes` key alone with valid base64 is bytes; anything else stays as it came.
    for (const kept of [{ $bytes: "AQI=", name: "x" }, { $bytes: "not base64!" }, { bytes: "AQI=" }]) {
      invoke.mockResolvedValueOnce(kept);
      await expect(ipcRenderer.invoke("auth:update-avatar", {})).resolves.toEqual(kept);
    }
    // A large payload (more than one chunk) goes and comes back unchanged.
    const large = Uint8Array.from({ length: 70_000 }, (_, index) => index % 256);
    invoke.mockImplementationOnce((_cmd, input) =>
      Promise.resolve(isDynamicRecord(input) && Array.isArray(input.args) ? input.args[0] : null),
    );
    const echoed = await ipcRenderer.invoke("voice:append-stream", { pcm: large });
    expect(echoed).toEqual({ pcm: large });
    // Events too.
    const seen: unknown[] = [];
    const listener = (_event: unknown, value: unknown) => seen.push(value);
    ipcRenderer.on("voice:stream-transcript", listener);
    emit({ channel: "voice:stream-transcript", value: { chunk: pcm, text: "hi" } });
    ipcRenderer.removeListener("voice:stream-transcript", listener);
    expect(seen).toEqual([{ chunk: audio, text: "hi" }]);
  });

  it("encodes and decodes bytes without the native base64 methods (web views before Safari 18.2)", () => {
    const native = [
      [Uint8Array.prototype, "toBase64"],
      [Uint8Array, "fromBase64"],
    ] as const;
    const saved = native.map(([owner, name]) => Object.getOwnPropertyDescriptor(owner, name));
    for (const [owner, name] of native) Reflect.deleteProperty(owner, name);
    try {
      const bytes = Uint8Array.from({ length: 20_000 }, (_, index) => (index * 7) % 256);
      const encoded = encodeBytes({ bytes });
      expect(encoded).toEqual({ bytes: { $bytes: Buffer.from(bytes).toString("base64") } });
      expect(decodeBytes(encoded)).toEqual({ bytes });
      expect(decodeBytes({ $bytes: "not base64!" })).toEqual({ $bytes: "not base64!" });
      const untouched = { list: [1, "a", null], deep: { text: "x" } };
      expect(encodeBytes(untouched)).toEqual(untouched);
      expect(decodeBytes(untouched)).toEqual(untouched);
    } finally {
      native.forEach(([owner, name], index) => {
        const descriptor = saved[index];
        if (descriptor) Object.defineProperty(owner, name, descriptor);
      });
    }
  });

  it("encodes the arguments by the rules of JSON.stringify, which Tauri's invoke applies", () => {
    const when = new Date(Date.UTC(2026, 11, 10, 9, 30));
    const input = {
      when,
      gone: undefined,
      run: () => 1,
      list: [undefined, () => 1, Number.NaN, Number.POSITIVE_INFINITY, 2],
      boxed: [Object(7), Object("x"), Object(false)],
      nested: { toJSON: (key: string) => `json of ${key}` },
    };
    const expected = JSON.parse(JSON.stringify(input));
    expect(encodeBytes(input)).toEqual(expected);
    expect(JSON.stringify(encodeBytes(input))).toBe(JSON.stringify(input));
    expect(encodeBytes(undefined)).toBeNull();
    expect(() => encodeBytes({ size: 1n })).toThrow(TypeError);
    const cycle: { self?: object } = {};
    cycle.self = cycle;
    expect(() => encodeBytes(cycle)).toThrow("Converting circular structure to JSON");
    const shared = { text: "twice" };
    expect(encodeBytes([shared, shared])).toEqual([shared, shared]);
  });

  it("hands a live view frame to its listeners with the image as a Uint8Array, as the preload decoder wants", async () => {
    const channels: TauriChannel[] = [];
    class Channel implements TauriChannel {
      onmessage: (message: unknown) => void = () => undefined;
      constructor() {
        channels.push(this);
      }
    }
    const invoke = vi.fn<Invoke>(() => Promise.resolve(null));
    installTauri(invoke, "main", false);
    const tauri = window.__TAURI__;
    if (tauri) tauri.core.Channel = Channel;
    const shim = await freshShim();
    const seen: unknown[] = [];
    shim.ipcRenderer.on(LIVE_VIEW_EVENT, (_event, value) => seen.push(value));
    expect(channels).toHaveLength(2);
    const header = new TextEncoder().encode(
      JSON.stringify({ type: "frame", tabId: "t", sequence: 1, width: 2, height: 1 }),
    );
    const frame = new Uint8Array(8 + header.length + 3);
    frame.set([0x43, 0x42, 0x46, 0x31]);
    new DataView(frame.buffer).setUint32(4, header.length, true);
    frame.set(header, 8);
    frame.set([255, 216, 255], 8 + header.length);
    channels[1]?.onmessage(frame.buffer);
    const image = new Uint8Array([255, 216, 255]);
    expect(seen).toEqual([{ type: "frame", tabId: "t", sequence: 1, width: 2, height: 1, image }]);
    const [delivered] = seen;
    if (!isDynamicRecord(delivered)) throw new Error("the frame must be a record");
    expect(delivered.image).toBeInstanceOf(Uint8Array);
    expect(decodeBrowserLiveViewEvent(delivered)).toEqual(delivered);
  });

  it("keeps a __proto__ key as a key both ways, never as the prototype", () => {
    const sent = JSON.parse('{"__proto__":{"polluted":true},"bytes":{"__proto__":1}}');
    const wire = encodeBytes(sent);
    expect(JSON.stringify(wire)).toBe('{"__proto__":{"polluted":true},"bytes":{"__proto__":1}}');
    expect(Object.getPrototypeOf(wire)).toBe(Object.prototype);
    const answer = decodeBytes(JSON.parse('{"__proto__":{"$bytes":"AQI="}}'));
    expect(Object.getPrototypeOf(answer)).toBe(Object.prototype);
    if (!isDynamicRecord(answer)) throw new Error("the answer must be a record");
    expect(Object.hasOwn(answer, "__proto__")).toBe(true);
    expect(Object.getOwnPropertyDescriptor(answer, "__proto__")?.value).toEqual(new Uint8Array([1, 2]));
    expect(Object.hasOwn({}, "polluted")).toBe(false);
  });

  it("listens with its own webview as the target, so events sent to another window never arrive (QA-5)", async () => {
    const { listen } = installTauri(() => Promise.resolve(null), "chat-1", false);
    const shim = await freshShim();
    shim.ipcRenderer.on("velm:changed", () => {});
    shim.ipcRenderer.on("explorer:changed", () => {});
    expect(listen).toHaveBeenCalledTimes(1);
    expect(listen).toHaveBeenCalledWith("codebot://ipc", expect.any(Function), { target: "chat-1" });
  });

  it("does not listen at all when the webview label is missing", async () => {
    const { listen } = installTauri(() => Promise.resolve(null), null, false);
    const shim = await freshShim();
    expect(() => shim.ipcRenderer.on("velm:changed", () => {})).toThrow("Tauri webview label is missing");
    expect(listen).not.toHaveBeenCalled();
  });

  it("sends a big pasted file to attachment_import_data as a raw body, not as one base64 frame", async () => {
    const answer = [{ id: "a1", name: "image.png", size: BIG_IMPORT_BYTES + 1 }];
    const invoke = vi.fn<Invoke>(() => Promise.resolve(answer));
    installTauri(invoke);
    const big = new Uint8Array(BIG_IMPORT_BYTES + 1).fill(7);
    const small = new Uint8Array([1, 2, 3]);
    const input = {
      serverId: "local",
      payload: [
        { name: "image.png", mimeType: "image/png", bytes: big },
        { name: "b.png", mimeType: "image/png", bytes: small },
      ],
    };
    await expect(ipcRenderer.invoke("agent:import-attachment-data", input)).resolves.toEqual(answer);
    expect(invoke).toHaveBeenCalledTimes(1);
    const [command, body, options] = invoke.mock.calls[0] ?? [];
    expect(command).toBe("attachment_import_data");
    if (!(body instanceof Uint8Array)) throw new Error("the body must be the raw bytes");
    expect(body.length).toBe(big.length + small.length);
    expect(body.subarray(big.length)).toEqual(small);
    expect(options).toEqual({ headers: { "x-codebot-import": expect.any(String) } });
    const header =
      isDynamicRecord(options) && isDynamicRecord(options.headers) ? options.headers["x-codebot-import"] : "";
    expect(JSON.parse(decodeURIComponent(String(header)))).toEqual({
      serverId: "local",
      files: [
        { name: "image.png", mimeType: "image/png", size: big.length },
        { name: "b.png", mimeType: "image/png", size: 3 },
      ],
    });
  });

  it("sends a big chosen file to attachment_import_data too, and a dropped file by its id", async () => {
    const answer = [{ id: "a1", name: "film.mov", size: BIG_IMPORT_BYTES + 1 }];
    const invoke = vi.fn<Invoke>(() => Promise.resolve(answer));
    installTauri(invoke);
    const bytes = new Uint8Array(BIG_IMPORT_BYTES + 1).fill(7);
    const film = { name: "film.mov", mimeType: "video/quicktime", bytes };
    const chosen = { serverId: "server-2", payload: { paths: [], data: [film], requestId: "r1" } };
    await expect(ipcRenderer.invoke("agent:import-attachments", chosen)).resolves.toEqual(answer);
    const [command, body, options] = invoke.mock.calls[0] ?? [];
    expect(command).toBe("attachment_import_data");
    if (!(body instanceof Uint8Array)) throw new Error("the body must be the raw bytes");
    expect(body.length).toBe(bytes.length);
    const header =
      isDynamicRecord(options) && isDynamicRecord(options.headers) ? options.headers["x-codebot-import"] : "";
    expect(JSON.parse(decodeURIComponent(String(header)))).toEqual({
      serverId: "server-2",
      files: [{ name: "film.mov", mimeType: "video/quicktime", size: bytes.length }],
    });
    const dropped = { serverId: "local", payload: { paths: ["obc-file:1"], data: [], requestId: "r2" } };
    await ipcRenderer.invoke("agent:import-attachments", dropped);
    expect(invoke).toHaveBeenLastCalledWith("ipc_invoke", {
      channel: "agent:import-attachments",
      args: encodeBytes([dropped]),
    });
  });

  it("keeps a small pasted file in the one app call", async () => {
    const invoke = vi.fn<Invoke>(() => Promise.resolve([]));
    installTauri(invoke);
    const input = {
      serverId: "local",
      payload: [{ name: "a.png", mimeType: "image/png", bytes: new Uint8Array([1]) }],
    };
    await ipcRenderer.invoke("agent:import-attachment-data", input);
    expect(invoke).toHaveBeenCalledWith("ipc_invoke", {
      channel: "agent:import-attachment-data",
      args: encodeBytes([input]),
    });
  });

  it("sends velm:save-file to velm_save_file: the bytes as the raw body, the name and MIME type in headers", async () => {
    const invoke = vi.fn<Invoke>(() => Promise.resolve({ saved: true }));
    installTauri(invoke);
    await expect(ipcRenderer.invoke("velm:save-file", SAVE)).resolves.toEqual({ saved: true });
    expect(invoke).toHaveBeenCalledTimes(1);
    expect(invoke).toHaveBeenCalledWith("velm_save_file", SAVE.bytes, {
      headers: { "x-velm-name": "Plan%20%E2%80%93%20Q3%20%232.png", "x-velm-mime": "image/png" },
    });
    expect(invoke.mock.calls[0]?.[1]).toBe(SAVE.bytes);
    expect(decodeURIComponent("Plan%20%E2%80%93%20Q3%20%232.png")).toBe(SAVE.name);
  });

  it("refuses a bad velm:save-file before Tauri sees it, and rejects like Electron when the save fails", async () => {
    const invoke = vi.fn<Invoke>(() => Promise.reject("Permission denied (os error 13)"));
    installTauri(invoke);
    const invalid = "Error invoking remote method 'velm:save-file': Error: Velm file to save is invalid.";
    for (const input of [
      undefined,
      { ...SAVE, name: "../plan.png" },
      { ...SAVE, name: ".plan.png" },
      { ...SAVE, name: "\uD800.png" },
      { ...SAVE, mime: "image/png; charset=x" },
      { ...SAVE, mime: "bild/png\u00e9" },
      { ...SAVE, bytes: [137, 80, 78, 71] },
    ]) {
      await expect(ipcRenderer.invoke("velm:save-file", input)).rejects.toThrow(invalid);
    }
    expect(invoke).not.toHaveBeenCalled();
    await expect(ipcRenderer.invoke("velm:save-file", SAVE)).rejects.toThrow(
      "Error invoking remote method 'velm:save-file': Error: Permission denied (os error 13)",
    );
  });

  it("delivers codebot://ipc events to the listeners of their channel until they are removed", () => {
    const { emit } = installTauri(() => Promise.resolve(null));
    const seen: unknown[] = [];
    const listener = (_event: unknown, value: unknown) => seen.push(value);
    ipcRenderer.on("update:event", listener);
    emit({ channel: "update:event", value: { state: "idle" } });
    emit({ channel: "explorer:changed", value: "other channel" });
    ipcRenderer.removeListener("update:event", listener);
    emit({ channel: "update:event", value: "after removal" });
    expect(seen).toEqual([{ state: "idle" }]);
  });
});

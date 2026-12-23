import { z } from "zod";

interface CommandArgs {
  serverId?: string;
  name?: string;
  width?: number;
  height?: number;
}

interface TauriBridge {
  core: { invoke: (command: string, args?: CommandArgs) => Promise<unknown> };
  event: {
    listen: (
      name: string,
      callback: (event: { payload: unknown }) => void,
      options: { target: string },
    ) => Promise<() => void>;
  };
}

interface TauriWindow {
  __TAURI__?: TauriBridge;
  __TAURI_INTERNALS__?: { metadata?: { currentWebview?: { label?: string } } };
}

export interface RemoteWindowHost {
  open: (serverId: string, name: string) => Promise<"ready" | "focused">;
  start: (serverId: string) => Promise<void>;
  focus: (serverId: string) => Promise<boolean>;
  onReturn: (listener: (serverId: string) => void) => () => void;
}

export interface RemoteWindowSelf {
  ready: () => Promise<void>;
  fit: (width: number, height: number) => void;
  moveBack: () => Promise<void>;
  close: () => Promise<void>;
  onCloseRequest: (listener: () => void) => () => void;
}

const openedSchema = z.enum(["ready", "focused"]);
const returnSchema = z.object({ serverId: z.string().min(1) });

function bridge() {
  const tauriWindow: TauriWindow & Window = window;
  const tauri = tauriWindow.__TAURI__;
  if (!tauri) return undefined;
  const label = tauriWindow.__TAURI_INTERNALS__?.metadata?.currentWebview?.label ?? "main";
  const listen = (name: string, callback: (payload: unknown) => void) => {
    const listening = tauri.event.listen(name, ({ payload }) => callback(payload), { target: label });
    return () => void listening.then((unlisten) => unlisten()).catch(() => undefined);
  };
  return { label, invoke: tauri.core.invoke, listen };
}

export function tauriRemoteWindowHost(): RemoteWindowHost | undefined {
  const tauri = typeof window === "undefined" ? undefined : bridge();
  if (tauri?.label !== "main") return undefined;
  return {
    open: async (serverId, name) =>
      openedSchema.parse(await tauri.invoke("shell_remote_window_open", { serverId, name })),
    start: async (serverId) => {
      await tauri.invoke("shell_remote_window_start", { serverId });
    },
    focus: async (serverId) =>
      (await tauri.invoke("shell_remote_window_focus", { serverId }).catch(() => false)) === true,
    onReturn: (listener) =>
      tauri.listen("codebot://remote-window-return", (payload) => {
        const returned = returnSchema.safeParse(payload);
        if (returned.success) listener(returned.data.serverId);
      }),
  };
}

export function tauriRemoteWindowSelf(): RemoteWindowSelf | undefined {
  const tauri = bridge();
  if (!tauri) return undefined;
  const call = async (command: string, args?: CommandArgs) => {
    await tauri.invoke(command, args);
  };
  return {
    ready: () => call("shell_remote_window_ready"),
    fit: (width, height) => void call("shell_remote_window_fit", { width, height }).catch(() => undefined),
    moveBack: () => call("shell_remote_window_return"),
    close: () => call("shell_remote_window_close"),
    onCloseRequest: (listener) => tauri.listen("codebot://remote-window-close", listener),
  };
}

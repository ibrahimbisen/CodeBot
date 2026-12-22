import type { RemoteFullscreenPort } from "@codebot/ui/features/remote-desktop/remote-fullscreen";
import { z } from "zod";

interface TauriBridge {
  core: { invoke: (command: string, args: Record<string, boolean>) => Promise<unknown> };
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

const stateSchema = z.object({ on: z.boolean() });
const pointerSchema = z.object({ y: z.number().nullable(), height: z.number().positive() });

export function tauriRemoteFullscreen(platform: "darwin" | "win32" | "linux"): RemoteFullscreenPort | undefined {
  const tauriWindow: TauriWindow & Window = window;
  const tauri = tauriWindow.__TAURI__;
  if (!tauri) return undefined;
  const target = tauriWindow.__TAURI_INTERNALS__?.metadata?.currentWebview?.label ?? "main";
  const invoke = (command: string, args: Record<string, boolean>) =>
    void tauri.core.invoke(command, args).catch(() => undefined);
  return {
    shortcut: platform === "darwin" ? "⌃⌘F" : "F11",
    setSession: (open) => invoke("shell_remote_fullscreen_session", { open }),
    setFullscreen: (on) => invoke("shell_remote_fullscreen_set", { on }),
    subscribe: (listeners) => {
      const listening = [
        tauri.event.listen(
          "codebot://remote-fullscreen",
          ({ payload }) => {
            const state = stateSchema.safeParse(payload);
            if (state.success) listeners.onChange(state.data.on);
          },
          { target },
        ),
        tauri.event.listen("codebot://remote-fullscreen-toggle", () => listeners.onToggle(), { target }),
        tauri.event.listen(
          "codebot://remote-fullscreen-pointer",
          ({ payload }) => {
            const pointer = pointerSchema.safeParse(payload);
            if (!pointer.success) return;
            const { y, height } = pointer.data;
            listeners.onPointer(y === null ? null : (y * window.innerHeight) / height);
          },
          { target },
        ),
      ];
      return () => {
        for (const listener of listening) void listener.then((unlisten) => unlisten()).catch(() => undefined);
      };
    },
  };
}

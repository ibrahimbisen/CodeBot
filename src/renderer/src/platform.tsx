import type { AppInfo } from "@codebot/contracts/ipc";
import { createSignal, flush, onSettled } from "solid-js";
import { appPort } from "./app-port";
import type { AppProps } from "./app-providers";
import { setDrawsOnCpu } from "./motion-preference";
import { createSimpleContext } from "./simple-context";

const CPU_DRAWING_CHECK_MS = 10_000;

const Platform = createSimpleContext({
  name: "Platform",
  init: (props: AppProps & { appInfo?: AppInfo }) => {
    const [appInfo, setAppInfo] = createSignal<AppInfo | null>(props.appInfo ?? null);
    const [appFocused, setAppFocused] = createSignal(document.hasFocus());
    let infoFromHost = false;
    let appFrame: HTMLDivElement | undefined;
    let cpuDrawingCheck: number | undefined;

    const checkCpuDrawingAfterFirstFrames = () => {
      cpuDrawingCheck = window.setTimeout(() => {
        void appPort()
          .getAppInfo()
          .then((info) => {
            if (info.softwareRendering) setDrawsOnCpu(true);
          })
          .catch(() => {});
      }, CPU_DRAWING_CHECK_MS);
    };

    onSettled(() => {
      const handleBlur = () => flush(() => setAppFocused(false));
      const handleFocus = () => flush(() => setAppFocused(true));
      window.addEventListener("blur", handleBlur);
      window.addEventListener("focus", handleFocus);
      if (!props.appInfo)
        void appPort()
          .getAppInfo()
          .then((info) => {
            infoFromHost = true;
            if (info.softwareRendering) setDrawsOnCpu(true);
            else if (info.platform === "linux") checkCpuDrawingAfterFirstFrames();
            setAppInfo(info);
          })
          .catch(() =>
            setAppInfo({
              name: "CodeBot",
              version: "unavailable",
              platform: "darwin",
              variant: "production",
            }),
          );
      return () => {
        window.clearTimeout(cpuDrawingCheck);
        window.removeEventListener("blur", handleBlur);
        window.removeEventListener("focus", handleFocus);
      };
    });

    return {
      appInfo,
      appFocused,
      appInfoLoadedFromHost: () => infoFromHost,
      landingPreview: props.landingPreview === true,
      peopleEnabled: props.peopleEnabled === true,
      chatWindow: props.chatWindow ?? null,
      appFrame: () => appFrame,
      setAppFrameElement: (element: HTMLDivElement) => {
        appFrame = element;
      },
    };
  },
});

export const PlatformProvider = Platform.provider;
export const usePlatform = Platform.use;

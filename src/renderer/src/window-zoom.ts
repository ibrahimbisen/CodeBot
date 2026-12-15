import { appPort } from "./app-port";

export function syncWindowZoom(): void {
  const root = document.documentElement;
  // WebKit (the Tauri shell) gives no outer size: outerWidth is 0. There the page zoom is the interface size.
  let interfaceZoom = 1;
  const update = () => {
    const ratio =
      window.innerWidth > 0 && window.outerWidth > 0 ? window.outerWidth / window.innerWidth : interfaceZoom;
    const zoom = Number.isFinite(ratio) && ratio >= 0.5 && ratio <= 2 ? ratio : 1;
    root.style.setProperty("--window-zoom", zoom.toFixed(3));
  };
  update();
  window.addEventListener("resize", update);
  const port = appPort();
  if (window.outerWidth > 0 || !port) return;
  const useInterfaceSize = (percent: number) => {
    interfaceZoom = percent > 0 ? percent / 100 : 1;
    update();
  };
  void port
    .getAppInterfaceSizePreference()
    .then((preference) => useInterfaceSize(preference.percent))
    .catch(() => undefined);
  port.onAppInterfaceSizePreference((preference) => useInterfaceSize(preference.percent));
}

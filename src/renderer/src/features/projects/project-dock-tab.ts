import type { DockviewPanelApi, ITabRenderer, TabPartInitParameters } from "dockview-core";

const SVG_NAMESPACE = "http://www.w3.org/2000/svg";
const CLOSE_PATH =
  "M2.1 27.3L0 25.2L11.55 13.65L0 2.1L2.1 0L13.65 11.55L25.2 0L27.3 2.1L15.75 13.65L27.3 25.2L25.2 27.3L13.65 15.75L2.1 27.3Z";

function closeIcon(): SVGSVGElement {
  const icon = document.createElementNS(SVG_NAMESPACE, "svg");
  icon.setAttributeNS(null, "height", "11");
  icon.setAttributeNS(null, "width", "11");
  icon.setAttributeNS(null, "viewBox", "0 0 28 28");
  icon.setAttributeNS(null, "aria-hidden", "false");
  icon.setAttributeNS(null, "focusable", "false");
  icon.classList.add("dv-svg");
  const path = document.createElementNS(SVG_NAMESPACE, "path");
  path.setAttributeNS(null, "d", CLOSE_PATH);
  icon.appendChild(path);
  return icon;
}

export function createDockTab(onClose: (api: DockviewPanelApi) => void): ITabRenderer {
  const element = document.createElement("div");
  element.className = "dv-default-tab";
  const content = document.createElement("div");
  content.className = "dv-default-tab-content";
  const action = document.createElement("div");
  action.className = "dv-default-tab-action";
  action.appendChild(closeIcon());
  element.append(content, action);
  let stopTitle: { dispose: () => void } | undefined;
  return {
    element,
    init(parameters: TabPartInitParameters) {
      content.textContent = parameters.title;
      stopTitle = parameters.api.onDidTitleChange((event) => {
        content.textContent = event.title;
      });
      action.addEventListener("pointerdown", (event) => event.preventDefault());
      action.addEventListener("click", (event) => {
        if (event.defaultPrevented) return;
        event.preventDefault();
        onClose(parameters.api);
      });
    },
    dispose() {
      stopTitle?.dispose();
    },
  };
}

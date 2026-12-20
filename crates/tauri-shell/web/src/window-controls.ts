import { isDynamicRecord } from "@codebot/contracts/runtime-values";
import { translateFor } from "@codebot/i18n";

import "./window-controls.css";
import { webviewLabel } from "./tauri-global";

type CaptionAction = "minimize" | "maximize" | "close";

interface MaximizePlace {
  x: number;
  y: number;
  width: number;
  height: number;
}

interface WindowFrame {
  maximized: boolean;
  fullscreen: boolean;
  focused: boolean;
}

const SVG = "http://www.w3.org/2000/svg";
const ICON_PATHS: Record<CaptionAction | "restore", string> = {
  minimize: "M0 5.5h10",
  maximize: "M0.5 0.5h9v9h-9z",
  restore: "M2.5 2.5v-2h7v7h-2M0.5 2.5h7v7h-7z",
  close: "M0.5 0.5l9 9M9.5 0.5l-9 9",
};
const GLYPHS: Record<CaptionAction | "restore", string> = {
  minimize: "\uE921",
  maximize: "\uE922",
  restore: "\uE923",
  close: "\uE8BB",
};

export function captionStyle(search: string): string | null {
  const style = new URLSearchParams(search).get("captionStyle");
  return style === "a" || style === "b" || style === "c" ? style : null;
}

export function ownsCaption(search: string): boolean {
  return new URLSearchParams(search).get("caption") === "windows";
}

function flag(value: unknown, key: string): boolean | undefined {
  if (!isDynamicRecord(value)) return undefined;
  const found = value[key];
  return typeof found === "boolean" ? found : undefined;
}

function frameOf(value: unknown): WindowFrame | null {
  const maximized = flag(value, "maximized");
  const fullscreen = flag(value, "fullscreen");
  const focused = flag(value, "focused");
  if (maximized === undefined || fullscreen === undefined || focused === undefined) return null;
  return { maximized, fullscreen, focused };
}

function icon(document: Document, name: CaptionAction | "restore"): SVGSVGElement {
  const svg = document.createElementNS(SVG, "svg");
  svg.setAttribute("viewBox", "0 0 10 10");
  svg.setAttribute("aria-hidden", "true");
  svg.dataset.captionIcon = name;
  const path = document.createElementNS(SVG, "path");
  path.setAttribute("d", ICON_PATHS[name]);
  svg.append(path);
  return svg;
}

function glyph(document: Document, name: CaptionAction | "restore"): HTMLSpanElement {
  const span = document.createElement("span");
  span.className = "window-caption-glyph";
  span.setAttribute("aria-hidden", "true");
  span.dataset.captionIcon = name;
  span.textContent = GLYPHS[name];
  return span;
}

export function installWindowControls(target: Window = window): void {
  if (!ownsCaption(target.location.search)) return;
  const document = target.document;
  const root = document.documentElement;
  if (root.dataset.codebotCaption) return;
  const t = translateFor("en");
  const tauri = target.__TAURI__;
  const invoke = (command: string, args?: MaximizePlace | { action: CaptionAction }) =>
    void tauri?.core.invoke(command, args ?? {}).catch(() => undefined);

  const bar = document.createElement("div");
  bar.className = "window-caption";
  bar.setAttribute("data-tauri-drag-region", "");
  const title = document.createElement("span");
  title.className = "window-caption-title";
  title.textContent = t("window.title");
  const buttons = document.createElement("div");
  buttons.className = "window-caption-buttons";

  const button = (action: CaptionAction, label: string, icons: (CaptionAction | "restore")[]) => {
    const element = document.createElement("button");
    element.type = "button";
    element.className = "window-caption-button";
    element.dataset.caption = action;
    element.tabIndex = -1;
    element.setAttribute("aria-label", label);
    for (const name of icons) element.append(icon(document, name), glyph(document, name));
    element.addEventListener("click", () => invoke("shell_window_control", { action }));
    buttons.append(element);
    return element;
  };
  button("minimize", t("window.minimize"), ["minimize"]);
  const maximize = button("maximize", t("window.maximize"), ["maximize", "restore"]);
  button("close", t("window.close"), ["close"]);
  bar.append(title, buttons);

  bar.addEventListener("contextmenu", (event) => {
    event.preventDefault();
    event.stopPropagation();
    invoke("shell_window_menu");
  });

  let placed = "";
  const placeMaximize = () => {
    const rect = maximize.getBoundingClientRect();
    const scale = target.devicePixelRatio || 1;
    const place: MaximizePlace = {
      x: Math.round(rect.left * scale),
      y: Math.round(rect.top * scale),
      width: Math.round(rect.width * scale),
      height: Math.round(rect.height * scale),
    };
    const key = `${place.x},${place.y},${place.width},${place.height}`;
    if (key === placed) return;
    placed = key;
    invoke("shell_window_maximize_place", place);
  };

  const apply = (frame: WindowFrame) => {
    root.toggleAttribute("data-codebot-caption-maximized", frame.maximized);
    root.toggleAttribute("data-codebot-caption-fullscreen", frame.fullscreen);
    root.toggleAttribute("data-codebot-caption-inactive", !frame.focused);
    maximize.setAttribute("aria-label", frame.maximized ? t("window.restore") : t("window.maximize"));
    target.requestAnimationFrame(placeMaximize);
  };

  root.dataset.codebotCaption = "windows";
  const style = captionStyle(target.location.search);
  if (style) root.dataset.codebotCaptionStyle = style;
  document.body.prepend(bar);

  void document.fonts
    ?.load('10px "CodeBot Caption Icons"', GLYPHS.close)
    .then((faces) => root.toggleAttribute("data-codebot-caption-font", faces.length > 0))
    .catch(() => undefined);

  target.addEventListener("resize", () => {
    placed = "";
    placeMaximize();
  });
  if (typeof ResizeObserver === "function") new ResizeObserver(placeMaximize).observe(maximize);
  target.requestAnimationFrame(placeMaximize);

  if (!tauri) return;
  const label = webviewLabel() ?? "main";
  void tauri.core
    .invoke("shell_window_frame")
    .then((value) => {
      const frame = frameOf(value);
      if (frame) apply(frame);
    })
    .catch(() => undefined);
  void tauri.event.listen(
    "codebot://window-frame",
    (event) => {
      const frame = frameOf(event.payload);
      if (frame) apply(frame);
    },
    { target: label },
  );
  void tauri.event.listen(
    "codebot://window-maximize-pointer",
    (event) => {
      maximize.toggleAttribute("data-caption-hover", flag(event.payload, "hover") === true);
      maximize.toggleAttribute("data-caption-pressed", flag(event.payload, "pressed") === true);
    },
    { target: label },
  );
}

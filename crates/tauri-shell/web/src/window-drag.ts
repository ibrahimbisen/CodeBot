// Window dragging for the Tauri shell. Electron uses the CSS property `-webkit-app-region`; WebKit ignores it, so
// the Vite build mirrors it into `--codebot-app-region` (see vite.config.ts) and this handler reads that.
// An element can also opt in with the standard Tauri attribute `data-tauri-drag-region`.
//
// Electron makes the whole box of a `drag` element a drag area, minus the boxes of `no-drag` elements. The renderer
// CSS resets every element to `initial` (`app-shell.css`), so the custom property does not inherit: the empty child
// boxes of a title bar (a flex filler, a tab strip's free space) have no value of their own. The handler therefore
// walks up from the pressed element to the nearest element that says `drag` or `no-drag`, as Electron's box
// geometry does. Buttons, links, fields, tabs and menus never start a drag.
// A double click asks the shell (`shell_title_double_click`), which does what the macOS setting
// "Double-click a window's title bar to" says.

import type {} from "./tauri-global";

const INTERACTIVE =
  "button, a[href], input, textarea, select, label, summary, [contenteditable=''], [contenteditable='true'], " +
  "[role='button'], [role='tab'], [role='link'], [role='menuitem'], [role='option'], [role='checkbox'], " +
  "[role='switch'], [role='slider'], [role='textbox'], [role='combobox'], [role='menu'], [role='listbox'], " +
  "[role='dialog'], [data-popper-positioner]";

function region(element: Element): string {
  if (element.hasAttribute("data-tauri-drag-region")) return "drag";
  return getComputedStyle(element).getPropertyValue("--codebot-app-region").trim();
}

export function isDragTarget(target: Element): boolean {
  if (target.closest(INTERACTIVE)) return false;
  for (let element: Element | null = target; element; element = element.parentElement) {
    const value = region(element);
    if (value === "drag") return true;
    if (value === "no-drag") return false;
  }
  return false;
}

export function installWindowDrag(): void {
  const tauri = window.__TAURI__;
  if (!tauri) return;
  const call = (cmd: string, args: { label?: null }) => void tauri.core.invoke(cmd, args).catch(() => undefined);
  window.addEventListener(
    "mousedown",
    (event) => {
      if (event.button !== 0 || event.defaultPrevented || !(event.target instanceof Element)) return;
      if (!isDragTarget(event.target)) return;
      if (event.detail === 2) call("shell_title_double_click", {});
      else if (event.detail === 1) call("plugin:window|start_dragging", { label: null });
    },
    true,
  );
}

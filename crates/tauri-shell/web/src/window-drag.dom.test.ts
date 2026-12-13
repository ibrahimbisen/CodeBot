import { afterEach, describe, expect, it, vi } from "vitest";
import { installWindowDrag } from "./window-drag";

function install(): ReturnType<typeof vi.fn> {
  const invoke = vi.fn(() => Promise.resolve(null));
  Object.assign(window, { __TAURI__: { core: { invoke } } });
  installWindowDrag();
  return invoke;
}

function press(target: Element, detail = 1): void {
  target.dispatchEvent(new MouseEvent("mousedown", { bubbles: true, cancelable: true, button: 0, detail }));
}

describe("window drag in the Tauri shell", () => {
  afterEach(() => {
    document.body.replaceChildren();
    Reflect.deleteProperty(window, "__TAURI__");
  });

  it("does nothing outside Tauri", () => {
    Reflect.deleteProperty(window, "__TAURI__");
    expect(() => installWindowDrag()).not.toThrow();
  });

  it("starts a drag from a bar marked with data-tauri-drag-region", () => {
    const invoke = install();
    const bar = document.createElement("div");
    bar.setAttribute("data-tauri-drag-region", "");
    document.body.append(bar);
    press(bar);
    expect(invoke).toHaveBeenCalledWith("plugin:window|start_dragging", { label: null });
  });

  it("asks the shell on a double click (the macOS title bar setting)", () => {
    const invoke = install();
    const bar = document.createElement("div");
    bar.setAttribute("data-tauri-drag-region", "");
    document.body.append(bar);
    press(bar, 2);
    expect(invoke).toHaveBeenCalledWith("shell_title_double_click", {});
  });

  it("does not drag from a button inside the bar", () => {
    const invoke = install();
    const bar = document.createElement("div");
    bar.setAttribute("data-tauri-drag-region", "");
    const button = document.createElement("button");
    bar.append(button);
    document.body.append(bar);
    press(button);
    expect(invoke).not.toHaveBeenCalled();
  });

  it("follows the app region that the Vite build mirrors into a custom property", () => {
    const invoke = install();
    const bar = document.createElement("header");
    bar.style.setProperty("--codebot-app-region", "drag");
    const control = document.createElement("span");
    control.style.setProperty("--codebot-app-region", "no-drag");
    bar.append(control);
    document.body.append(bar);
    press(control);
    expect(invoke).not.toHaveBeenCalled();
    press(bar);
    expect(invoke).toHaveBeenCalledTimes(1);
  });

  it("drags from an empty child box of a drag bar that resets the region to initial", () => {
    const invoke = install();
    const bar = document.createElement("header");
    bar.style.setProperty("--codebot-app-region", "drag");
    const group = document.createElement("div");
    group.style.setProperty("--codebot-app-region", "initial");
    const tab = document.createElement("div");
    tab.setAttribute("role", "tab");
    group.append(tab);
    bar.append(group);
    document.body.append(bar);
    press(tab);
    expect(invoke).not.toHaveBeenCalled();
    press(group);
    expect(invoke).toHaveBeenCalledWith("plugin:window|start_dragging", { label: null });
  });

  it("ignores other mouse buttons and prevented events", () => {
    const invoke = install();
    const bar = document.createElement("div");
    bar.setAttribute("data-tauri-drag-region", "");
    document.body.append(bar);
    bar.dispatchEvent(new MouseEvent("mousedown", { bubbles: true, button: 2 }));
    expect(invoke).not.toHaveBeenCalled();
  });
});

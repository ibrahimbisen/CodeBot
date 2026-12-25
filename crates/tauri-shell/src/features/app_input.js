(() => {
  if (window.top !== window || Object.prototype.hasOwnProperty.call(window, "__codebotAppInput")) return;
  Object.defineProperty(window, "__codebotAppInput", { value: true });
  const mac = __CODEBOT_MAC__;
  const trusted = (event) => event.isTrusted;
  const send = (value) => {
    const internals = window.__TAURI_INTERNALS__;
    if (!internals) return;
    Promise.resolve(internals.invoke("ipc_invoke", { channel: "shell:app-input", args: [value] })).catch(() => undefined);
  };
  // Linux: a Wayland desktop without GNOME tells no idle time, so the shell counts the input in its own windows.
  if (__CODEBOT_REPORTS_INPUT__) {
    let reportedAt = 0;
    let pointer = "";
    const report = (event) => {
      if (!trusted(event)) return;
      // A page that scrolls under a still pointer also gets moves.
      if (event.type === "pointermove") {
        const at = `${event.screenX},${event.screenY}`;
        if (at === pointer) return;
        pointer = at;
      }
      if (Date.now() - reportedAt < 5000) return;
      reportedAt = Date.now();
      send({ kind: "input" });
    };
    for (const type of ["keydown", "pointerdown", "pointermove", "wheel"]) window.addEventListener(type, report, true);
  }
  const inputOf = (event) => ({
    type: event.type === "keydown" ? "keyDown" : "keyUp",
    key: event.key ?? "",
    control: event.ctrlKey,
    meta: event.metaKey,
    alt: event.altKey,
    shift: event.shiftKey,
  });
  const isToggleDevToolsShortcut = (input) => {
    if (input.type !== "keyDown") return false;
    const key = input.key.toLowerCase();
    if (key === "f12") return !input.control && !input.meta && !input.alt && !input.shift;
    return key === "i" && (input.control || input.meta) && input.alt !== input.shift;
  };
  const interfaceSizeShortcut = (input) => {
    if (input.type !== "keyDown" || input.alt) return null;
    if (!(mac ? input.meta && !input.control : input.control && !input.meta)) return null;
    if (input.key === "=" || input.key === "+") return "larger";
    if (input.key === "-") return "smaller";
    return input.key === "0" ? "default" : null;
  };
  const isSelectAllShortcut = (input) =>
    input.type === "keyDown" &&
    input.key.toLowerCase() === "a" &&
    (input.control || input.meta) &&
    !input.alt &&
    !input.shift;
  const ownsKeys = (element) => element?.closest?.(".terminal-host, .browser-live-view") != null;
  const selectAll = (input) => {
    const active = document.activeElement;
    if (active instanceof HTMLInputElement || active instanceof HTMLTextAreaElement) {
      active.select();
      return;
    }
    if (active instanceof HTMLCanvasElement) {
      const key = { key: "a", code: "KeyA", ctrlKey: input.control, metaKey: input.meta, bubbles: true };
      active.dispatchEvent(new KeyboardEvent("keydown", key));
      return;
    }
    if (!(active instanceof HTMLElement) || !active.isContentEditable) return;
    const range = document.createRange();
    range.selectNodeContents(active);
    const selection = window.getSelection();
    selection?.removeAllRanges();
    selection?.addRange(range);
  };
  const MENU_ITEMS = { w: "window-close-tab", r: "view-reload" };
  const menuItemShortcut = (event) => {
    if (event.type !== "keydown" || event.repeat || event.altKey) return null;
    if (mac ? !event.metaKey || event.ctrlKey : !event.ctrlKey || event.metaKey) return null;
    const key = event.key.toLowerCase();
    const letter = /^[a-z]$/.test(key) ? key : String(event.code).replace(/^Key/, "").toLowerCase();
    if (event.shiftKey) return !mac && letter === "w" ? "window-close" : null;
    if (!mac && letter !== "w") return null;
    return MENU_ITEMS[letter] ?? null;
  };
  const focusOf = () => {
    const active = document.activeElement;
    if (!(active instanceof HTMLIFrameElement)) return "page";
    return active.classList.contains("remote-desktop-viewer") ? "remote" : "frame";
  };
  let reportedFocus = null;
  const reportFocus = () => {
    setTimeout(() => {
      const focus = focusOf();
      if (focus === reportedFocus || !window.__TAURI_INTERNALS__) return;
      reportedFocus = focus;
      send({ kind: "focus", focus });
    }, 0);
  };
  for (const type of ["focus", "blur", "focusin", "focusout", "DOMContentLoaded"])
    window.addEventListener(type, reportFocus, true);
  let inspectElementModifierPressed = false;
  const take = (event) => {
    event.preventDefault();
    event.stopImmediatePropagation();
  };
  const onKey = (event) => {
    if (!trusted(event)) return;
    const input = inputOf(event);
    if (input.key.toLowerCase() === "shift") inspectElementModifierPressed = input.type === "keyDown";
    if (isToggleDevToolsShortcut(input)) {
      take(event);
      send({ kind: "devtools" });
      return;
    }
    const step = interfaceSizeShortcut(input);
    if (step) {
      take(event);
      send({ kind: "interface-size", step });
      return;
    }
    if (isSelectAllShortcut(input) && !ownsKeys(document.activeElement)) {
      take(event);
      selectAll(input);
      return;
    }
    // macOS: the terminal has its own selection, and ⌘A does not come back to the Edit menu from here.
    const terminal = document.activeElement?.closest?.(".terminal-host");
    if (mac && terminal && input.meta && !input.control && isSelectAllShortcut(input)) {
      take(event);
      terminal.dispatchEvent(new CustomEvent("codebot-terminal-command", { detail: "selectAll" }));
      return;
    }
    const item = menuItemShortcut(event);
    if (item)
      setTimeout(() => {
        if (!event.defaultPrevented) send({ kind: "menu", id: item });
      }, 0);
  };
  window.addEventListener("keydown", onKey, true);
  window.addEventListener("keyup", onKey, true);
  // macOS: the key monitor of the app gives ⌘Z to the page first, and WebKit does not give it on to the menu. So a
  // text field undoes here, after the page had its chance.
  const undoCommand = (event) => {
    if (!mac || !trusted(event) || !event.metaKey || event.ctrlKey || event.altKey) return null;
    const key = event.key.toLowerCase();
    const letter = /^[a-z]$/.test(key) ? key : String(event.code).replace(/^Key/, "").toLowerCase();
    if (letter === "z") return event.shiftKey ? "redo" : "undo";
    return letter === "y" && !event.shiftKey ? "redo" : null;
  };
  window.addEventListener("keydown", (event) => {
    const command = undoCommand(event);
    const active = document.activeElement;
    if (!command || event.defaultPrevented || !editableOf(active) || ownsKeys(active)) return;
    event.preventDefault();
    document.execCommand(command);
  });
  window.addEventListener("blur", () => {
    inspectElementModifierPressed = false;
  });
  const TEXT_INPUTS = new Set(["", "text", "search", "url", "tel", "email", "password", "number"]);
  const elementOf = (event) => {
    const path = typeof event.composedPath === "function" ? event.composedPath() : [];
    const first = path.find((node) => node instanceof Element) ?? event.target;
    return first instanceof Element ? first : null;
  };
  const editableOf = (element) => {
    if (!element) return null;
    if (element instanceof HTMLTextAreaElement) return element.readOnly || element.disabled ? null : element;
    if (element instanceof HTMLInputElement) {
      const type = (element.getAttribute("type") ?? "").toLowerCase();
      return TEXT_INPUTS.has(type) && !element.readOnly && !element.disabled ? element : null;
    }
    return element instanceof HTMLElement && element.isContentEditable ? element : null;
  };
  const selectedText = (editable) => {
    if (editable instanceof HTMLInputElement || editable instanceof HTMLTextAreaElement) {
      try {
        const start = editable.selectionStart ?? 0;
        const end = editable.selectionEnd ?? 0;
        return editable.value.slice(start, end);
      } catch {
        return "";
      }
    }
    return window.getSelection()?.toString() ?? "";
  };
  const enabled = (command, fallback) => {
    try {
      return document.queryCommandSupported(command) ? document.queryCommandEnabled(command) : fallback;
    } catch {
      return fallback;
    }
  };
  let contextImage = null;
  let contextTerminal = null;
  const paramsOf = (event) => {
    const element = elementOf(event);
    const editable = editableOf(element);
    const link = element?.closest("a[href], area[href]") ?? null;
    const image = element instanceof HTMLImageElement ? element : null;
    const selectionText = selectedText(editable);
    const hasSelection = selectionText.length > 0;
    contextImage = image;
    contextTerminal = element?.closest(".terminal-host") ?? null;
    return {
      terminal: contextTerminal !== null,
      selectionText,
      isEditable: editable !== null,
      spellcheck:
        editable instanceof HTMLElement
          ? (editable.spellcheck ?? editable.closest("[spellcheck]")?.getAttribute("spellcheck") !== "false")
          : false,
      linkURL: link && "href" in link ? String(link.href) : "",
      mediaType: image ? "image" : "none",
      hasImageContents: image !== null && image.complete && image.naturalWidth > 0,
      editFlags: {
        canUndo: editable !== null && enabled("undo", true),
        canRedo: editable !== null && enabled("redo", true),
        canCut: editable !== null && hasSelection,
        canCopy: hasSelection,
        canPaste: editable !== null,
        canDelete: editable !== null && hasSelection,
        canSelectAll: editable !== null,
      },
    };
  };
  let pending = null;
  const showLater = (menu) => {
    if (menu.scheduled) return;
    menu.scheduled = true;
    menu.suppress();
    setTimeout(() => {
      if (pending === menu) pending = null;
      if (menu.pagePrevented) return;
      // Asked late: a right click can select the word under the pointer.
      if (menu.params.terminal)
        menu.params.editFlags.canCopy = contextTerminal?.codebotHasSelection?.() === true;
      send({ kind: "context-menu", params: menu.params });
    }, 0);
  };
  window.addEventListener(
    "contextmenu",
    (event) => {
      pending = null;
      if (!trusted(event) || inspectElementModifierPressed) return;
      const native = {
        preventDefault: event.preventDefault,
        stopPropagation: event.stopPropagation,
        stopImmediatePropagation: event.stopImmediatePropagation,
      };
      const menu = {
        event,
        params: paramsOf(event),
        pagePrevented: false,
        scheduled: false,
        suppress: () => native.preventDefault.call(event),
      };
      pending = menu;
      const patch = (name, work) =>
        Object.defineProperty(event, name, {
          configurable: true,
          value() {
            work();
            return native[name].call(event);
          },
        });
      patch("preventDefault", () => {
        menu.pagePrevented = true;
      });
      patch("stopPropagation", () => showLater(menu));
      patch("stopImmediatePropagation", () => showLater(menu));
    },
    true,
  );
  window.addEventListener("contextmenu", (event) => {
    const menu = pending;
    if (!menu || menu.event !== event || menu.pagePrevented) return;
    showLater(menu);
  });
  const pngUrl = (source, width, height) => {
    const canvas = document.createElement("canvas");
    canvas.width = width;
    canvas.height = height;
    canvas.getContext("2d")?.drawImage(source, 0, 0, width, height);
    return canvas.toDataURL("image/png");
  };
  const readableImage = async (image) => {
    try {
      const response = await fetch(image.currentSrc);
      return response.ok ? await createImageBitmap(await response.blob()) : null;
    } catch {
      return null;
    }
  };
  Object.defineProperty(window, "__codebotCopyContextImage", {
    async value() {
      const image = contextImage;
      if (!image || !image.complete || image.naturalWidth === 0) return;
      const { naturalWidth: width, naturalHeight: height } = image;
      const file = await readableImage(image);
      let data = null;
      try {
        data = pngUrl(file ?? image, width, height);
      } catch {}
      send({ kind: "context-image", data });
    },
  });
  let contextPage = null;
  window.addEventListener("codebot-page-menu", (event) => {
    contextPage = event.target;
    const { items, link, image } = event.detail;
    send({ kind: "context-menu", params: { pageItems: items, linkURL: link ?? "", imageURL: image ?? "" } });
  });
  Object.defineProperty(window, "__codebotPageSelectAll", {
    value() {
      contextPage?.dispatchEvent(new CustomEvent("codebot-page-select-all"));
    },
  });
  Object.defineProperty(window, "__codebotTerminalCommand", {
    value(command) {
      contextTerminal?.dispatchEvent(new CustomEvent("codebot-terminal-command", { detail: String(command) }));
    },
  });
  const ask = (kind, more) =>
    Promise.resolve(
      window.__TAURI_INTERNALS__?.invoke("ipc_invoke", { channel: "shell:app-input", args: [{ kind, ...more }] }),
    );
  Object.defineProperty(window, "__codebotWriteClipboard", { value: (text) => ask("write-text", { text: String(text) }) });
  // The paths of the files (or of a saved picture) on the clipboard: the page itself gets no path.
  Object.defineProperty(window, "__codebotClipboardFiles", { value: () => ask("clipboard-files") });
  Object.defineProperty(window, "__codebotTerminalPaste", { value: () => send({ kind: "terminal-paste" }) });
  Object.defineProperty(window, "__codebotReplaceMisspelling", {
    value(word) {
      document.execCommand("insertText", false, String(word));
    },
  });
})();

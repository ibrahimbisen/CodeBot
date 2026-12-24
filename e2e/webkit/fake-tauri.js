(() => {
  const listeners = [];
  const invokes = [];
  const answers = {
    shell_drop_entries: (args) =>
      args.paths.map((path) => (/\.[^/]+$/u.test(path) ? { folder: false, size: 5 } : { folder: true, size: null })),
    shell_drop_read: () => new TextEncoder().encode("hello").buffer,
    shell_pick_color: () => "#336699",
  };
  window.__TAURI_INTERNALS__ = { metadata: { currentWebview: { label: "main" }, currentWindow: { label: "main" } } };
  window.__TAURI__ = {
    core: {
      invoke: (cmd, args) => {
        invokes.push({ cmd, args });
        return Promise.resolve(answers[cmd]?.(args) ?? null);
      },
    },
    event: {
      listen: (name, callback, options) => {
        const entry = { name, callback, target: options?.target ?? null };
        listeners.push(entry);
        return Promise.resolve(() => listeners.splice(listeners.indexOf(entry), 1));
      },
    },
  };
  window.__fakeTauri = {
    invokes,
    answers,
    targets: (name) => listeners.filter((entry) => entry.name === name).map((entry) => entry.target),
    // As Tauri's `emit_to_window(label)` (the drag events): only listeners whose target is that window, a web view
    // window of that label, or any target get the event; a bare label (`AnyLabel`) does not (tauri 2.13).
    emitToWindow: (name, payload, label = "main") => {
      const takes = (target) =>
        target?.kind === "Any" ||
        ((target?.kind === "Window" || target?.kind === "WebviewWindow") && target.label === label);
      for (const entry of listeners.filter((item) => item.name === name && takes(item.target)))
        entry.callback({ event: name, id: 0, payload });
    },
  };
})();

void (async () => {
  const w = window.__walk;
  const shots = [];
  const only = window.__runner.walk ?? new URLSearchParams(location.search).get("walk");
  const wanted = (name) => !only || only.split(",").some((part) => name.startsWith(part));

  const button = (text, root) => w.find("button, [role=button], a[href]", text, root);
  const need = async (selector, text, what, timeout = 8_000) =>
    w.waitFor(() => w.find(selector, text), timeout, what ?? `${selector} ${String(text ?? "")}`);
  const needButton = (text, timeout) => need("button, [role=button], a[href]", text, `button ${String(text)}`, timeout);
  const MENU_ITEMS = "[role=menuitem], [role=menuitemradio], [role=menuitemcheckbox], [role=option]";
  const menuItem = async (text) => {
    try {
      return await need(MENU_ITEMS, text, `menu item ${String(text)}`, 5_000);
    } catch (error) {
      const shown = w
        .all(MENU_ITEMS)
        .filter(w.visible)
        .map((item) => w.label(item));
      throw new Error(`${error.message}; visible items: ${JSON.stringify(shown).slice(0, 400)}`);
    }
  };
  const openLayer = () =>
    w.all("[role=dialog], [role=menu], [role=listbox], [data-popper-positioner] > *, [role=tooltip]").filter(w.visible);

  async function closeLayers() {
    for (let attempt = 0; attempt < 4 && openLayer().length > 0; attempt += 1) {
      await w.key(document.activeElement ?? document.body, "Escape", { code: "Escape", wait: 250 });
    }
  }

  async function home() {
    await closeLayers();
    const agents = button("Agents");
    if (agents) await w.click(agents, { wait: 400 });
    const chief = w.find("button", /^Chief, /u);
    if (chief) await w.click(chief, { wait: 500 });
    await closeLayers();
    const mainChat = button("Open main chat");
    if (mainChat) await w.click(mainChat, { wait: 500 });
    const close = button("Close side panel");
    if (close) await w.click(close, { wait: 700 });
  }

  async function screen(name, action, options = {}) {
    if (!wanted(name)) return;
    const record = await w.step(name, async () => {
      if (options.home !== false) await home();
      await action();
      await w.shot(name, { wait: options.wait ?? 450 });
      shots.push(name);
    });
    if (!record.ok) {
      try {
        await w.shot(`${name}.failed`, { layout: false });
      } catch {}
    }
    if (options.after) {
      try {
        await options.after();
      } catch {}
    }
  }

  async function contextMenu(element) {
    const rect = element.getBoundingClientRect();
    element.dispatchEvent(
      new MouseEvent("contextmenu", {
        bubbles: true,
        cancelable: true,
        composed: true,
        button: 2,
        buttons: 2,
        clientX: rect.left + rect.width / 2,
        clientY: rect.top + rect.height / 2,
        view: window,
      }),
    );
    await w.settle(400);
  }

  async function railPage(label, check) {
    await w.click(await needButton(label), { wait: 700 });
    if (check) await w.waitFor(check, 8_000, `${label} page content`);
  }

  await w.waitFor(() => window.codebot?.agent?.listAgents, 30_000, "codebot api");
  const agents = await window.codebot.agent.listAgents();
  const first = agents[0]?.name;
  const projectBar = () => w.find("button", "Collapse the project bar");
  await w.waitFor(
    () => projectBar() || (first && document.body.textContent.includes(first)),
    30_000,
    "first agent or the project bar",
  );
  await w.settle(1_200);

  async function check(name, action) {
    if (!wanted(name)) return;
    await w.step(name, action);
  }

  await check("check-engine-flag", async () => {
    const flag = document.documentElement.dataset.codebotEngine ?? null;
    const want = w.webkit ? "webkit" : null;
    if (flag !== want) throw new Error(`data-codebot-engine is ${flag}, expected ${want}`);
  });

  await check("check-ime-enter", async () => {
    const field = document.createElement("input");
    document.body.append(field);
    const seen = [];
    field.addEventListener("keydown", (event) => seen.push({ key: event.key, composing: event.isComposing }));
    field.dispatchEvent(
      new KeyboardEvent("keydown", { key: "Enter", code: "Enter", keyCode: 229, bubbles: true, cancelable: true }),
    );
    field.dispatchEvent(
      new KeyboardEvent("keydown", { key: "Enter", code: "Enter", keyCode: 13, bubbles: true, cancelable: true }),
    );
    field.remove();
    const [ime, plain] = seen;
    if (ime?.key !== "Process" || ime.composing !== true)
      throw new Error(`IME Enter reached handlers as ${JSON.stringify(ime)}`);
    if (plain?.key !== "Enter" || plain.composing !== false)
      throw new Error(`plain Enter changed: ${JSON.stringify(plain)}`);
  });

  await check("check-side-panel-reveal", async () => {
    await home();
    await w.click(await needButton("Agents"), { wait: 400 });
    await w.click(await w.waitFor(() => w.find("button", /^Chief, /u), 5_000, "Chief row"), { wait: 500 });
    for (const name of ["Preview AGENTS.md", "Preview start-types.d.ts"]) {
      await w.click(await needButton(name), { wait: 1_200 });
      const header = await w.waitFor(
        () => w.find(".conversation-panel > .side-panel-header"),
        5_000,
        "side panel header",
      );
      const panel = header.parentElement.getBoundingClientRect();
      const box = header.getBoundingClientRect();
      if (Math.abs(box.right - panel.right) > 1)
        throw new Error(`side panel header sits at ${box.left}-${box.right}, panel ends at ${panel.right}`);
      const scrolled = w.all(".app-frame-panes").find((element) => element.scrollLeft !== 0);
      if (scrolled) throw new Error(`.app-frame-panes scrolled to ${scrolled.scrollLeft}`);
    }
    const close = button("Close side panel");
    if (close) await w.click(close, { wait: 600 });
  });

  await check("check-file-drag", async () => {
    const tauri = window.__fakeTauri;
    if (!tauri && w.shell)
      w.skip("replays Tauri's drag events through the stand-in global; the shell runs check-shell-drop");
    if (!tauri) throw new Error("the fake Tauri global is missing");
    for (const name of ["tauri://drag-enter", "tauri://drag-over", "tauri://drag-leave", "tauri://drag-drop"]) {
      const targets = tauri.targets(name);
      if (targets.length !== 1 || targets[0]?.kind !== "WebviewWindow" || targets[0]?.label !== "main")
        throw new Error(`${name} listeners have targets ${JSON.stringify(targets)}`);
    }
    await home();
    const panel = await w.waitFor(() => w.find(".conversation-panel"), 5_000, "conversation panel");
    const box = panel.getBoundingClientRect();
    const scale = w.host === "webkit" ? 1 : window.devicePixelRatio;
    const at = (x, y) => ({ x: x * scale, y: y * scale });
    const inside = { x: box.left + box.width / 2, y: box.top + box.height / 2 };
    const outside = { x: Math.max(4, box.left - 120), y: inside.y };
    if (panel.contains(document.elementFromPoint(outside.x, outside.y)))
      throw new Error("no point outside the chat to drag over");
    const active = () => panel.classList.contains("conversation-drop-active");
    const seen = [];
    const record = (event) =>
      seen.push({
        type: event.type,
        inPanel: panel.contains(event.target),
        names: [...(event.dataTransfer?.files ?? [])].map((file) => file.name).join(),
        sizes: [...(event.dataTransfer?.files ?? [])].map((file) => file.size).join(),
        kinds: [...(event.dataTransfer?.items ?? [])].map((item) => item.kind).join(),
        folders:
          event.type === "drop"
            ? [...(event.dataTransfer?.items ?? [])].map((item) => String(item.webkitGetAsEntry()?.isDirectory)).join()
            : "",
      });
    const types = ["dragenter", "dragover", "dragleave", "drop"];
    for (const type of types) window.addEventListener(type, record, true);
    try {
      const paths = ["/tmp/codebot-drag/notes.md", "/tmp/codebot-drag/pic.png"];
      tauri.emitToWindow("tauri://drag-enter", { paths, position: at(outside.x, outside.y) });
      await w.frame();
      if (active()) throw new Error("the drop overlay showed while the files were over the sidebar");
      tauri.emitToWindow("tauri://drag-over", { position: at(inside.x, inside.y) });
      await w.frame();
      if (!active()) throw new Error("the drop overlay did not show while the files were over the chat");
      tauri.emitToWindow("tauri://drag-leave", null);
      await w.frame();
      if (active()) throw new Error("the drop overlay stayed after the files left the window");
      tauri.emitToWindow("tauri://drag-enter", { paths, position: at(inside.x, inside.y) });
      await w.frame();
      tauri.emitToWindow("tauri://drag-over", { position: at(inside.x + 6, inside.y + 6) });
      await w.frame();
      if (!active()) throw new Error("the drop overlay did not show when the files entered over the chat");
      tauri.emitToWindow("tauri://drag-drop", { paths, position: at(inside.x + 6, inside.y + 6) });
      await w.settle(300);
      const drops = seen.filter((event) => event.type === "drop");
      if (
        drops.length !== 1 ||
        !drops[0].inPanel ||
        drops[0].names !== "notes.md,pic.png" ||
        drops[0].sizes !== "5,5" ||
        drops[0].kinds !== "file,file"
      )
        throw new Error(`drop events: ${JSON.stringify(drops)}`);
      if (active()) throw new Error("the drop overlay stayed after the drop");
      if (!seen.some((event) => event.type === "dragover" && event.inPanel))
        throw new Error("no dragover reached the chat");
      if (drops[0].folders !== "false,false") throw new Error(`dropped files read as folders: ${drops[0].folders}`);
      const mixed = ["/tmp/codebot-drag/project", "/tmp/codebot-drag/notes.md"];
      tauri.emitToWindow("tauri://drag-enter", { paths: mixed, position: at(inside.x, inside.y) });
      await w.frame();
      tauri.emitToWindow("tauri://drag-drop", { paths: mixed, position: at(inside.x, inside.y) });
      await w.settle(300);
      const folderDrop = seen.filter((event) => event.type === "drop")[1];
      if (folderDrop?.names !== "project,notes.md" || folderDrop.folders !== "true,false")
        throw new Error(`a folder drop reads as ${JSON.stringify(folderDrop)}`);
      const asked = tauri.invokes.filter((entry) => entry.cmd === "shell_drop_entries");
      if (asked.length !== 2 || asked[1].args.paths.join() !== mixed.join())
        throw new Error(`folder questions to the shell: ${JSON.stringify(asked)}`);
      if (active()) throw new Error("the drop overlay stayed after the folder drop");
    } finally {
      for (const type of types) window.removeEventListener(type, record, true);
    }
  });

  await check("check-sidebar-row-drag", async () => {
    await home();
    const rows = () => w.all(".sidebar-agent-item[data-chat-id]").filter(w.visible);
    const order = () => rows().map((row) => row.dataset.chatId);
    const rowOf = (id) => rows().find((row) => row.dataset.chatId === id);
    const before = order();
    if (before.length < 2) throw new Error(`the sidebar has ${before.length} chat rows`);
    const moved = before[0];
    const last = before.at(-1);
    if (rowOf(moved).getAttribute("draggable") !== "true")
      throw new Error(`the first chat row is not draggable: ${rowOf(moved).getAttribute("draggable")}`);
    const middle = (element, share) => {
      const box = element.getBoundingClientRect();
      return { x: box.left + box.width / 2, y: box.top + box.height * share };
    };
    const drag = async (targetId, share, name) => {
      const data = new DataTransfer();
      const fire = (element, type, point) =>
        element.dispatchEvent(
          new DragEvent(type, {
            bubbles: true,
            cancelable: true,
            composed: true,
            clientX: point.x,
            clientY: point.y,
            dataTransfer: data,
            view: window,
          }),
        );
      const under = (point) => document.elementFromPoint(point.x, point.y) ?? document.body;
      const source = rowOf(moved);
      const start = middle(source, 0.5);
      fire(source, "dragstart", start);
      if (data.getData("text/plain") !== `codebot-chat:${moved}`)
        throw new Error(`the row's drag carries ${JSON.stringify(data.getData("text/plain"))}`);
      fire(under(start), "dragover", start);
      await w.settle(450);
      if (!source.classList.contains("sidebar-agent-item-dragging"))
        throw new Error("the dragged row is not marked as dragging");
      let end = middle(rowOf(targetId), share);
      let accepted = false;
      for (let index = 1; index <= 6; index += 1) {
        const point = { x: start.x, y: start.y + ((end.y - start.y) * index) / 6 };
        accepted = !fire(under(point), "dragover", point);
        await w.frame();
      }
      await w.settle(350);
      end = middle(rowOf(targetId), share);
      accepted = !fire(under(end), "dragover", end);
      await w.settle(250);
      if (!accepted) throw new Error("the sidebar did not accept the dragover");
      if (name) await w.shot(name, { wait: 200 });
      fire(under(end), "drop", end);
      fire(source, "dragend", end);
      await w.settle(450);
    };
    const api = window.codebot.agent;
    const original = api.mutateSidebarLayout;
    const calls = [];
    api.mutateSidebarLayout = (action) => {
      calls.push(action);
      return original(action);
    };
    try {
      await drag(last, 0.9, "sidebar-row-drag");
    } finally {
      api.mutateSidebarLayout = original;
    }
    const call = calls[0];
    if (calls.length !== 1 || call.type !== "move-agent" || call.agentId !== moved || call.beforeAgentId !== null)
      throw new Error(`the drop changed the layout with ${JSON.stringify(calls)}`);
    const name = agents.find((agent) => agent.id === moved)?.name;
    await w.waitFor(
      () => w.all("[role=status], [aria-live]").some((element) => element.textContent.includes(`Moved ${name} in`)),
      4_000,
      `the move announced for ${name}`,
    );
    if (w.all(".sidebar-agent-item-dragging, .sidebar-drag-shifting, .sidebar-agent-drag-preview").length > 0)
      throw new Error("drag marks stayed on the rows after the drop");
  });

  const shellDrag = async (args) => {
    try {
      return { answer: await window.__TAURI__.core.invoke("shell_test_drag", args) };
    } catch (error) {
      return { refused: String(error?.message ?? error) };
    }
  };
  const dragEvents = ["dragenter", "dragover", "dragleave", "drop"];

  if (w.shell) {
    await check("check-shell-drop", async () => {
      const paths = window.__runner.dropPaths;
      if (!Array.isArray(paths) || paths.length !== 2) throw new Error("the harness gave no folder and file to drop");
      await home();
      const panel = await w.waitFor(() => w.find(".conversation-panel"), 5_000, "conversation panel");
      const box = panel.getBoundingClientRect();
      const x = Math.round(box.left + box.width / 2);
      const y = Math.round(box.top + box.height / 2);
      const active = () => panel.classList.contains("conversation-drop-active");
      const seen = [];
      const record = (event) =>
        seen.push({
          type: event.type,
          inPanel: panel.contains(event.target),
          names: [...(event.dataTransfer?.files ?? [])].map((file) => file.name).join(),
          folders:
            event.type === "drop"
              ? [...(event.dataTransfer?.items ?? [])]
                  .map((item) => String(item.webkitGetAsEntry()?.isDirectory))
                  .join()
              : "",
        });
      for (const type of dragEvents) window.addEventListener(type, record, true);
      try {
        const entered = await shellDrag({ phase: "enter", x, y, paths });
        if (entered.refused) w.skip(`the shell cannot drag in its test mode: ${entered.refused}`);
        await w.settle(200);
        const over = await shellDrag({ phase: "over", x: x + 6, y: y + 6, paths });
        await w.settle(200);
        if (!active())
          throw new Error(
            `the drop overlay did not show while the files were over the chat: ${JSON.stringify({ seen, entered, over })}`,
          );
        await shellDrag({ phase: "drop", x: x + 6, y: y + 6, paths });
        await w.settle(800);
        const drops = seen.filter((event) => event.type === "drop");
        const names = paths.map((path) => path.split("/").pop()).join();
        if (drops.length !== 1 || !drops[0].inPanel || drops[0].names !== names || drops[0].folders !== "true,false")
          throw new Error(`the drop reached the page as ${JSON.stringify(drops)}`);
        if (active()) throw new Error("the drop overlay stayed after the drop");
      } finally {
        for (const type of dragEvents) window.removeEventListener(type, record, true);
      }
    });

    await check("check-shell-page-drag", async () => {
      await home();
      const panel = await w.waitFor(() => w.find(".conversation-panel"), 5_000, "conversation panel");
      const box = panel.getBoundingClientRect();
      const x = Math.round(box.left + box.width / 2);
      const y = Math.round(box.top + box.height / 2);
      const text = "codebot page drag";
      const seen = [];
      const take = (event) => {
        seen.push({
          type: event.type,
          types: [...(event.dataTransfer?.types ?? [])].join(),
          text: event.type === "drop" ? event.dataTransfer?.getData("text/plain") : "",
        });
        if (event.type !== "dragleave") event.preventDefault();
        event.stopImmediatePropagation();
      };
      for (const type of dragEvents) window.addEventListener(type, take, true);
      try {
        const entered = await shellDrag({ phase: "enter", x, y, text });
        if (entered.refused) w.skip(`the shell cannot drag in its test mode: ${entered.refused}`);
        await w.settle(150);
        await shellDrag({ phase: "over", x: x + 6, y: y + 6, text });
        await w.settle(150);
        await shellDrag({ phase: "drop", x: x + 6, y: y + 6, text });
        await w.settle(400);
        const kinds = seen.map((event) => event.type);
        if (!kinds.includes("dragenter") || !kinds.includes("dragover"))
          throw new Error(`a drag without files did not reach the page: ${JSON.stringify(seen)}`);
        if (!seen.some((event) => event.type === "dragover" && event.types.split(",").includes("text/plain")))
          throw new Error(`the page did not see text/plain: ${JSON.stringify(seen)}`);
        const drop = seen.find((event) => event.type === "drop");
        if (drop?.text !== text) throw new Error(`the page got the drop as ${JSON.stringify(drop)}`);
      } finally {
        for (const type of dragEvents) window.removeEventListener(type, take, true);
      }
    });
  }

  const shellColour = async () => {
    try {
      return { colour: await window.__TAURI__.core.invoke("shell_pick_color") };
    } catch (error) {
      return { refused: String(error?.message ?? error) };
    }
  };

  await check("check-eye-dropper", async () => {
    if (typeof window.EyeDropper !== "function") throw new Error("EyeDropper is missing");
    if (!w.webkit) return;
    if (w.shell) {
      const answer = await shellColour();
      if (answer.refused) w.skip(`the shell does not pick colours in its test mode: ${answer.refused}`);
    }
    const picked = await new window.EyeDropper().open();
    if (picked?.sRGBHex !== "#336699") throw new Error(`the eyedropper answered ${JSON.stringify(picked)}`);
    if (w.shell) return;
    const asked = window.__fakeTauri.invokes.filter((entry) => entry.cmd === "shell_pick_color");
    if (asked.length !== 1) throw new Error(`the eyedropper asked the shell ${asked.length} times`);
  });

  await check("check-chat-scroll-floor", async () => {
    await home();
    await w.click(await needButton("Agents"), { wait: 400 });
    await w.click(await w.waitFor(() => w.find("button", /^Chief, /u), 5_000, "Chief row"), { wait: 500 });
    await w.click(await needButton(/^Tasks/u), { wait: 500 });
    for (const name of ["Preview AGENTS.md", "Preview start-types.d.ts"])
      await w.click(await needButton(name), { wait: 1_200 });
    const scroller = await w.waitFor(
      () => w.all(".conversation-scroll").find((element) => w.visible(element) && element.scrollTop > 0),
      5_000,
      "a scrolled chat",
    );
    const bottom = () => scroller.scrollHeight - scroller.clientHeight;
    scroller.scrollTop = bottom();
    await w.settle(300);
    const kept = (what, top) => {
      if (Math.abs(scroller.scrollTop - top) > 1)
        throw new Error(`${what} moved the chat from ${top} to ${scroller.scrollTop} (bottom ${bottom()})`);
    };
    const rows = w.all(".virtual-chat-row", scroller).filter(w.visible);
    for (const original of [rows[0], rows[0]?.querySelector("p")].filter(Boolean)) {
      const top = scroller.scrollTop;
      const copy = original.cloneNode(true);
      original.replaceWith(copy);
      try {
        kept(`replacing ${original.tagName.toLowerCase()}`, top);
      } finally {
        copy.replaceWith(original);
      }
      await w.settle(200);
    }
    const top = scroller.scrollTop;
    await w.click(await needButton("View agent settings"), { wait: 900 });
    kept("opening agent settings", top);
    const close = button("Close side panel");
    if (close) await w.click(close, { wait: 600 });
  });

  await screen("chat-home", async () => {
    await w.waitFor(() => w.find("[role=textbox], [contenteditable=true]"), 8_000, "composer");
  });

  await screen("chat-message-actions", async () => {
    const reaction = w.all("button").find((element) => w.label(element) === "Add reaction");
    if (!reaction) throw new Error("no message with actions");
    const entry = reaction.closest("[class*=message-entry]") ?? reaction.parentElement;
    await w.hover(entry);
    await w.click(reaction, { wait: 500 });
    await w.waitFor(() => openLayer().length > 0, 5_000, "reaction picker");
  });

  await screen("chat-more-actions-menu", async () => {
    const more = w.all("button").find((element) => w.label(element) === "More actions");
    await w.click(more, { wait: 500 });
    await w.waitFor(() => w.find("[role=menu]"), 5_000, "message menu");
  });

  await screen("chat-model-picker", async () => {
    await w.click(await needButton(/^Agent model/u), { wait: 600 });
    await w.waitFor(() => openLayer().length > 0, 5_000, "model picker");
  });

  await screen("chat-pinned-messages", async () => {
    await w.click(await needButton("Pinned messages"), { wait: 600 });
  });

  await screen("chat-add-to-prompt-menu", async () => {
    await w.click(await needButton("Add to prompt"), { wait: 500 });
    await w.waitFor(() => openLayer().length > 0, 5_000, "add menu");
  });

  await screen(
    "chat-composer-mention",
    async () => {
      const composer = await need("[role=textbox][contenteditable=true], [contenteditable=true]", null, "composer");
      await w.click(composer, { wait: 150 });
      await w.typeText(composer, "Hello @");
      await w.settle(500);
    },
    {
      after: async () => {
        const composer = w.find("[role=textbox][contenteditable=true], [contenteditable=true]");
        if (!composer) return;
        composer.focus();
        document.execCommand("selectAll");
        document.execCommand("delete");
        await closeLayers();
      },
    },
  );

  await screen(
    "chat-composer-slash",
    async () => {
      const composer = await need("[role=textbox][contenteditable=true], [contenteditable=true]", null, "composer");
      await w.click(composer, { wait: 150 });
      await w.typeText(composer, "/");
      await w.settle(500);
    },
    {
      after: async () => {
        const composer = w.find("[role=textbox][contenteditable=true], [contenteditable=true]");
        if (!composer) return;
        composer.focus();
        document.execCommand("selectAll");
        document.execCommand("delete");
        await closeLayers();
      },
    },
  );

  await screen("chat-tasks-expanded", async () => {
    await w.click(await needButton(/^Tasks/u), { wait: 500 });
  });

  await screen("chat-file-preview-markdown", async () => {
    await w.click(await needButton("Preview AGENTS.md"), { wait: 1_200 });
    await w.waitFor(() => openLayer().length > 0 || w.find(".side-panel, [class*=preview]"), 6_000, "markdown preview");
  });

  await screen("chat-file-preview-code", async () => {
    await w.click(await needButton("Preview start-types.d.ts"), { wait: 1_500 });
    await w.waitFor(() => openLayer().length > 0 || w.find(".side-panel, [class*=preview]"), 6_000, "code preview");
    await w.settle(800);
  });

  await screen("chat-side-panel", async () => {
    await w.click(await needButton("Open side panel"), { wait: 900 });
  });

  await screen("chat-agent-settings", async () => {
    await w.click(await needButton("View agent settings"), { wait: 900 });
  });

  await screen("chat-new-thread", async () => {
    await w.click(await needButton("New thread"), { wait: 700 });
  });

  await screen("sidebar-search", async () => {
    await w.click(await needButton("Search CodeBot"), { wait: 700 });
    await w.waitFor(() => openLayer().length > 0, 5_000, "search dialog");
  });

  await screen("sidebar-filter-menu", async () => {
    await w.click(await needButton("Filter chats"), { wait: 500 });
  });

  await screen("sidebar-new-menu", async () => {
    await w.click(await needButton("New agent or folder"), { wait: 500 });
  });

  await screen("sidebar-edit-tabs", async () => {
    await w.click(await needButton("Edit tabs"), { wait: 600 });
  });

  await screen("sidebar-agent-context-menu", async () => {
    const row = await w.waitFor(() => w.find("button", /^Research, /u), 5_000, "agent row");
    await contextMenu(row);
  });

  for (const page of ["Workflows", "Threads", "Usage", "Library", "Live Pages", /^Browsers/u, "My computers", "CRM"]) {
    const name = `page-${String(page)
      .replace(/[^a-z]+/giu, "-")
      .replace(/^-|-$/gu, "")
      .toLowerCase()}`;
    await screen(name, async () => {
      await railPage(page);
      await w.settle(900);
    });
  }

  await screen("rail-more-menu", async () => {
    await w.click(await needButton("More"), { wait: 500 });
    await w.waitFor(() => w.find("[role=menu]"), 5_000, "more menu");
  });

  await screen("page-providers", async () => {
    await w.click(await needButton("More"), { wait: 500 });
    await w.click(await menuItem("Providers"), { wait: 900 });
  });

  await screen("rail-help-menu", async () => {
    await w.click(await needButton("Help"), { wait: 500 });
    await w.waitFor(() => w.find("[role=menu]"), 5_000, "help menu");
  });

  await screen("help-report-problem", async () => {
    await w.click(await needButton("Help"), { wait: 500 });
    await w.click(await menuItem("Report a problem"), { wait: 900 });
  });

  await screen("help-send-feedback", async () => {
    await w.click(await needButton("Help"), { wait: 500 });
    await w.click(await menuItem("Send feedback"), { wait: 900 });
  });

  await screen("rail-server-menu", async () => {
    await w.click(await needButton("Open server menu for Local"), { wait: 500 });
    await w.waitFor(() => w.find("[role=menu]"), 5_000, "server menu");
  });

  await screen("server-add", async () => {
    await w.click(await needButton("Open server menu for Local"), { wait: 500 });
    await w.click(await menuItem("Add a server"), { wait: 900 });
  });

  const settingsTabs = async () =>
    w.all("[role=tab]").filter((tab) => w.visible(tab) && tab.closest("nav, [role=tablist], aside"));

  if (wanted("settings")) {
    await home();
    await w.click(await needButton("Settings"), { wait: 900 });
    const tabs = (await settingsTabs()).map((tab) => w.label(tab));
    await w.write("settings-tabs.json", tabs);
    for (const label of tabs) {
      const name = `settings-${label
        .replace(/[^a-z]+/giu, "-")
        .replace(/^-|-$/gu, "")
        .toLowerCase()}`;
      await screen(
        name,
        async () => {
          if (!w.find("input", "Search settings")) await w.click(await needButton("Settings"), { wait: 900 });
          const tab = (await settingsTabs()).find((element) => w.label(element) === label);
          if (!tab) throw new Error(`settings tab ${label} is gone`);
          await w.click(tab, { wait: 700 });
          if (label === "Velm") {
            try {
              await w.waitFor(() => !w.find(".velm-settings-state"), 30_000, "the Velm settings");
            } catch {
              throw new Error(`the Velm settings did not load: ${w.find(".velm-settings-state")?.textContent}`);
            }
          }
        },
        { home: false },
      );
    }
    await closeLayers();
  }

  if (wanted("server-settings")) {
    await home();
    await w.click(await needButton("Open server menu for Local"), { wait: 500 });
    await w.click(await menuItem("Server settings"), { wait: 1_000 });
    const tabs = (await settingsTabs()).map((tab) => w.label(tab));
    await w.write("server-settings-tabs.json", tabs);
    for (const label of tabs) {
      const name = `server-settings-${label
        .replace(/[^a-z]+/giu, "-")
        .replace(/^-|-$/gu, "")
        .toLowerCase()}`;
      await screen(
        name,
        async () => {
          const tab = (await settingsTabs()).find((element) => w.label(element) === label);
          if (!tab) throw new Error(`server settings tab ${label} is gone`);
          await w.click(tab, { wait: 800 });
        },
        { home: false },
      );
    }
  }

  const treeItem = (name) =>
    w.waitFor(
      () =>
        w
          .all("[role=treeitem]")
          .find((row) => w.visible(row) && (row.textContent ?? "").replace(/\s+/gu, " ").trim().startsWith(name)),
      8_000,
      `tree item ${name}`,
    );

  async function openPane(name) {
    await w.click(await needButton("Open side panel"), { wait: 900 });
    for (let attempt = 0; attempt < 8 && !button(name); attempt += 1) {
      const tabClose = w
        .all(".side-panel-header button")
        .find(
          (element) =>
            w.visible(element) && /^Close /u.test(w.label(element)) && w.label(element) !== "Close side panel",
        );
      if (!tabClose) break;
      await w.click(tabClose, { wait: 400 });
    }
    await w.click(await needButton(name), { wait: 1_200 });
  }

  async function openExplorer() {
    await openPane("Open Explorer");
    await w.waitFor(() => w.find("[role=tree]"), 8_000, "file tree");
  }

  async function openTreeFile(path) {
    const parts = path.split("/");
    for (const [index, part] of parts.entries()) {
      const row = await treeItem(part);
      if (index < parts.length - 1 && row.getAttribute("aria-expanded") === "true") continue;
      await w.click(row, { wait: 700 });
    }
  }

  const monacoReady = () =>
    w.waitFor(
      () =>
        w.all(".monaco-editor .view-lines").find((lines) => w.visible(lines) && lines.textContent.trim().length > 0),
      15_000,
      "monaco text",
    );

  await screen("explorer-tree", async () => {
    await openExplorer();
  });

  await screen("explorer-markdown-preview", async () => {
    await openExplorer();
    await openTreeFile("README.md");
    await w.waitFor(() => w.find("table"), 8_000, "markdown table");
  });

  await screen("explorer-markdown-source-monaco", async () => {
    await openExplorer();
    await openTreeFile("README.md");
    await w.click(await need("[role=tab]", "Source", "Source tab"), { wait: 1_000 });
    await monacoReady();
  });

  await screen("explorer-monaco-tsx", async () => {
    await openExplorer();
    await openTreeFile("src/App.tsx");
    await monacoReady();
  });

  await screen("explorer-monaco-typing", async () => {
    await openExplorer();
    await openTreeFile("src/format.ts");
    await monacoReady();
    const lines = w.find(".monaco-editor .view-lines");
    await w.nativeClick(lines.querySelector(".view-line") ?? lines, { wait: 400 });
    await w.nativeType("const typed = 1;\n", { wait: 600 });
    const text = w.find(".monaco-editor .view-lines").textContent.replace(/\u00a0/gu, " ");
    if (!text.includes("const typed = 1;"))
      throw new Error(`typing into Monaco did not change its text: ${text.slice(0, 120)}`);
  });

  await screen("explorer-changes-diff", async () => {
    await openPane("Open Changes & Git");
    const row = await w.waitFor(
      () =>
        w
          .all("button, [role=button], [role=treeitem], li")
          .find(
            (element) =>
              w.visible(element) &&
              /\.(tsx?|py|json|md|css)\b/u.test(w.label(element)) &&
              element.closest("[class*=changes]"),
          ),
      8_000,
      "changed file",
    );
    await w.click(row, { wait: 1_500 });
    await w.waitFor(() => w.find(".monaco-diff-editor"), 15_000, "monaco diff");
    await w.settle(800);
  });

  const MARKDOWN_PROBE = [
    "Inline math $e^{i\\pi} + 1 = 0$ and a block:",
    "",
    "$$\\int_0^1 x^2 \\, dx = \\frac{1}{3}$$",
    "",
    "| Engine | Version |",
    "| --- | --- |",
    "| WebKit | 27 |",
    "",
    "```ts",
    "const answer: number = 42;",
    "```",
    "",
    "```mermaid",
    "flowchart LR",
    "  A[Electron] --> B[Tauri]",
    "```",
  ].join("\n");

  await screen("chat-markdown-math-table-code", async () => {
    const composer = await need("[role=textbox][contenteditable=true], [contenteditable=true]", null, "composer");
    await w.click(composer, { wait: 150 });
    composer.focus();
    for (const [index, line] of MARKDOWN_PROBE.split("\n").entries()) {
      if (index > 0) document.execCommand("insertLineBreak");
      if (line) document.execCommand("insertText", false, line);
    }
    await w.settle(200);
    await w.key(composer, "Enter", { code: "Enter", wait: 1_500 });
    await w.waitFor(() => w.all(".katex").filter(w.visible).length >= 2, 10_000, "rendered math");
    await w.waitFor(() => w.find("table"), 6_000, "rendered table");
    const math = w.all(".katex").filter(w.visible).at(-1);
    math?.scrollIntoView({ block: "center" });
    await w.settle(1_500);
    const scroller = w.find(".conversation-scroll");
    await w.write("chat-markdown-scroll.json", {
      katex: w.all(".katex").filter(w.visible).length,
      top: scroller?.scrollTop,
      height: scroller?.scrollHeight,
      client: scroller?.clientHeight,
      math: math ? Math.round(math.getBoundingClientRect().top) : null,
      messages: w.all(".message-entry").length,
    });
  });

  await screen("agent-settings-skills", async () => {
    await w.click(await needButton("View agent settings"), { wait: 900 });
    await w.click(await need("button, [role=button], a", "Skills", "Skills row"), { wait: 900 });
  });

  if (wanted("advanced")) {
    await home();
    await w.click(await needButton("Settings"), { wait: 900 });
    await w.click(await need("[role=tab]", "Advanced features", "Advanced features tab"), { wait: 700 });
    const switches = w.all("[role=switch]").filter(w.visible);
    for (const toggle of switches) {
      if (toggle.getAttribute("aria-checked") !== "true" && !toggle.hasAttribute("disabled"))
        await w.click(toggle, { wait: 400 });
    }
    await screen("advanced-settings-all-on", async () => {}, { home: false });
    await closeLayers();

    await screen("advanced-page-schedule", async () => {
      await w.click(await needButton("More"), { wait: 500 });
      await w.click(await menuItem("Schedule"), { wait: 1_000 });
    });

    await screen("advanced-page-marketplace", async () => {
      const market = button("Marketplace");
      if (market) {
        await w.click(market, { wait: 1_000 });
      } else {
        await w.click(await needButton("More"), { wait: 500 });
        await w.click(await menuItem("Marketplace"), { wait: 1_000 });
      }
    });

    await screen("advanced-new-channel", async () => {
      await w.click(await needButton("Agents"), { wait: 500 });
      await w.click(await needButton(/^New agent, channel or folder$/u), { wait: 600 });
      await w.click(await menuItem("New channel"), { wait: 900 });
      await w.waitFor(() => w.find("[role=dialog]"), 5_000, "new channel dialog");
    });

    await screen("advanced-chat-app-connections", async () => {
      await w.click(await needButton("Settings"), { wait: 900 });
      await w.click(await need("[role=tab]", "Advanced features", "Advanced features tab"), { wait: 700 });
      const row = await w.waitFor(
        () =>
          w.all("button").find(
            (element) =>
              w.visible(element) &&
              w.label(element) === "Open" &&
              [1, 2, 3, 4].some((depth) => {
                let parent = element;
                for (let step = 0; step < depth && parent; step += 1) parent = parent.parentElement;
                return parent?.textContent?.includes("Chat app connections") === true;
              }),
          ),
        6_000,
        "chat app connections button",
      );
      await w.click(row, { wait: 1_200 });
    });

    await screen("advanced-agent-routines", async () => {
      await w.click(await needButton("View agent settings"), { wait: 900 });
      await w.click(await need("button, [role=button], a", "Routines", "Routines row"), { wait: 900 });
    });
  }

  const skipAll = async (names, reason) => {
    for (const name of names) if (wanted(name)) await w.step(name, async () => w.skip(reason));
  };

  if (wanted("projects")) {
    const names = ["projects-home", "projects-create-dialog", "projects-dock"];
    if (!projectBar())
      await skipAll(names, "the project shell is off in this bundle (WorkspaceShell.tsx projectShell)");
    else {
      await screen("projects-home", async () => closeLayers(), { home: false });
      await screen(
        "projects-create-dialog",
        async () => {
          await closeLayers();
          await w.click(await needButton("Create a project"), { wait: 700 });
          await w.waitFor(() => w.find("[role=dialog]"), 5_000, "project dialog");
        },
        { home: false },
      );
      await screen(
        "projects-dock",
        async () => {
          if (!w.find("[role=dialog]")) await w.click(await needButton("Create a project"), { wait: 700 });
          await w.click(await needButton("Select folder"), { wait: 500 });
          await w.click(await needButton("Create project"), { wait: 1_500 });
          await w.waitFor(() => w.find(".project-dock-view"), 8_000, "project dock");
          await w.settle(900);
        },
        { home: false },
      );
    }
  }

  if (wanted("people")) {
    const names = ["people-sidebar", "people-direct-unread", "people-direct-online"];
    await home();
    if (!w.find("button", "People")) await skipAll(names, "People is off in this bundle (peopleEnabled)");
    else {
      await screen("people-sidebar", async () => {});
      await screen("people-direct-unread", async () => {
        await w.click(await needButton(/^Alice Chen\./u), { wait: 900 });
        await w.waitFor(() => w.find(".direct-message-list"), 5_000, "direct messages");
      });
      await screen("people-direct-online", async () => {
        await w.click(await needButton(/^Maya Singh\./u), { wait: 900 });
        await w.waitFor(() => w.find(".direct-message-list, .direct-conversation"), 5_000, "direct conversation");
      });
    }
  }

  if (wanted("velm")) {
    await home();
    if (!w.find("button", "Velm")) await skipAll(["velm-page"], "no Velm tab in this host (CODEBOT_VELM and velmd)");
    else
      await screen("velm-page", async () => {
        await w.click(await needButton("Velm"), { wait: 900 });
        const frame = await w.waitFor(() => w.find("iframe.velm-frame"), 15_000, "Velm frame");
        await w.waitFor(
          () => frame.contentDocument?.readyState === "complete" && frame.contentDocument.body?.childElementCount > 0,
          30_000,
          "Velm page",
        );
        await w.settle(2_000);
      });
  }

  if (wanted("dark")) {
    const darkScreens = [
      ["dark-chat-home", async () => {}],
      ["dark-model-picker", async () => w.click(await needButton(/^Agent model/u), { wait: 600 })],
      ["dark-page-usage", async () => railPage("Usage")],
    ];
    const dark = await window.__runner.call({ cmd: "appearance", dark: true });
    if (dark?.unsupported) {
      for (const [name] of darkScreens)
        if (wanted(name))
          await w.step(name, async () => w.skip(`no dark appearance in this host: ${dark.unsupported}`));
    } else {
      await w.waitFor(
        () => matchMedia("(prefers-color-scheme: dark)").matches,
        5_000,
        `the dark appearance (${JSON.stringify(dark)})`,
      );
      await w.settle(800);
      for (const [name, open] of darkScreens) await screen(name, open);
      await window.__runner.call({ cmd: "appearance", dark: false });
    }
  }

  await check("check-eye-dropper-button", async () => {
    await home();
    await w.click(await needButton("Settings"), { wait: 900 });
    const appearance = (await settingsTabs()).find((tab) => w.label(tab) === "Appearance");
    if (!appearance) throw new Error("no Appearance settings tab");
    await w.click(appearance, { wait: 700 });
    await w.click(await needButton("Chat color"), { wait: 700 });
    const dropper = await needButton("Pick a color from the screen");
    if (!w.webkit) return;
    if (w.shell) {
      const answer = await shellColour();
      if (answer.refused) w.skip(`the shell does not pick colours in its test mode: ${answer.refused}`);
    }
    await w.click(dropper, { wait: 600 });
    const hex = await need("input", "Hex color", "hex field", 3_000);
    if (hex.value.replace("#", "").toLowerCase() !== "336699")
      throw new Error(`the picked colour shows as ${hex.value}`);
  });

  await w.write("shots.json", shots);
  await w.done(0);
})().catch(async (error) => {
  const w = window.__walk;
  await w.step("walk-start", async () => {
    throw error;
  });
  await w.done(1);
});

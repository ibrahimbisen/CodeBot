void (async () => {
  const w = window.__walk;
  const only = window.__runner.walk ?? new URLSearchParams(location.search).get("walk");
  const wanted = (name) => !only || only.split(",").some((part) => name.startsWith(part));
  const shots = [];
  const needButton = (text, timeout = 8_000) =>
    w.waitFor(() => w.find("button, [role=button], a[href]", text), timeout, `button ${String(text)}`);
  const openLayer = () =>
    w.all("[role=dialog], [role=menu], [role=listbox], [data-popper-positioner] > *").filter(w.visible);
  async function closeLayers() {
    for (let attempt = 0; attempt < 4 && openLayer().length > 0; attempt += 1)
      await w.key(document.activeElement ?? document.body, "Escape", { code: "Escape", wait: 250 });
  }
  async function screen(name, action) {
    if (!wanted(name)) return;
    await w.step(name, async () => {
      await closeLayers();
      await action();
      await w.shot(name, { wait: 450 });
      shots.push(name);
    });
  }
  const visibleText = () => (document.body?.innerText ?? "").replace(/\s+/gu, " ").trim();

  await w.waitFor(() => window.codebot && document.querySelector(".app-frame"), 30_000, "the app frame");
  await w.settle(2_500);
  await w.write("app-state.json", {
    groups: Object.keys(window.codebot ?? {}).length,
    title: document.title,
    text: visibleText().slice(0, 1_500),
    buttons: w
      .all("button, [role=button], [role=tab]")
      .filter(w.visible)
      .map((element) => w.label(element))
      .filter(Boolean),
  });

  await screen("app-boot", async () => {});

  // A fresh data folder opens the first run (`--shell-first-run`): walk its screens, then stop.
  if (w.find("button", "Use free models")) {
    await screen("app-first-run-subscription", async () => {
      await w.click(await needButton("Use my AI subscription"), { wait: 900 });
      await w.settle(900);
    });
    await w.write("shots.json", shots);
    await w.done(0);
    return;
  }

  // The shim's WebKit fixes are installed in every page mode; check them on the real preload too.
  const check = async (name, action) => {
    if (wanted(name)) await w.step(name, action);
  };
  const optionalButton = async (text, what) => {
    try {
      return await needButton(text, 4_000);
    } catch {
      w.skip(`no ${what} in app mode on this shell`);
    }
  };
  const MENU_ITEMS = "[role=menuitem], [role=menuitemradio], [role=menuitemcheckbox], [role=option]";
  const menuItem = (text) => w.waitFor(() => w.find(MENU_ITEMS, text), 5_000, `menu item ${String(text)}`);

  await check("app-check-engine-flag", async () => {
    const flag = document.documentElement.dataset.codebotEngine ?? null;
    if (flag !== "webkit") throw new Error(`data-codebot-engine is ${flag}, expected webkit`);
  });

  await check("app-check-ime-enter", async () => {
    const field = document.createElement("input");
    document.body.append(field);
    const seen = [];
    field.addEventListener("keydown", (event) => seen.push({ key: event.key, composing: event.isComposing }));
    for (const keyCode of [229, 13])
      field.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", code: "Enter", keyCode, bubbles: true }));
    field.remove();
    const [ime, plain] = seen;
    if (ime?.key !== "Process" || ime.composing !== true)
      throw new Error(`IME Enter reached handlers as ${JSON.stringify(ime)}`);
    if (plain?.key !== "Enter" || plain.composing !== false)
      throw new Error(`plain Enter changed: ${JSON.stringify(plain)}`);
  });

  await check("app-check-eye-dropper", async () => {
    if (typeof window.EyeDropper !== "function") throw new Error("EyeDropper is missing");
    const picked = await new window.EyeDropper().open();
    if (picked?.sRGBHex !== "#336699") throw new Error(`the eyedropper answered ${JSON.stringify(picked)}`);
  });

  await screen("app-sidebar-search", async () => {
    await w.click(await optionalButton("Search CodeBot", "sidebar search"), { wait: 700 });
    await w.waitFor(() => openLayer().length > 0, 5_000, "search dialog");
  });

  await screen("app-sidebar-filter-menu", async () => {
    await w.click(await optionalButton("Filter chats", "chat filter"), { wait: 500 });
  });

  await screen("app-sidebar-new-menu", async () => {
    await w.click(await optionalButton("New agent or folder", "new menu"), { wait: 500 });
  });

  for (const page of ["Workflows", "Threads", "Usage", "Library", "Live Pages", /^Browsers/u, "My computers", "CRM"]) {
    const name = `app-page-${String(page)
      .replace(/[^a-z]+/giu, "-")
      .replace(/^-|-$/gu, "")
      .toLowerCase()}`;
    await screen(name, async () => {
      await w.click(await optionalButton(page, `rail button ${String(page)}`), { wait: 700 });
      await w.settle(900);
    });
  }

  await screen("app-rail-help-menu", async () => {
    await w.click(await needButton("Help"), { wait: 500 });
    await w.waitFor(() => w.find("[role=menu]"), 5_000, "help menu");
  });

  await screen("app-rail-more-menu", async () => {
    await w.click(await needButton("More"), { wait: 500 });
    await w.waitFor(() => w.find("[role=menu]"), 5_000, "more menu");
  });

  await screen("app-help-report-problem", async () => {
    await w.click(await needButton("Help"), { wait: 500 });
    await w.click(await menuItem("Report a problem"), { wait: 900 });
  });

  await screen("app-help-send-feedback", async () => {
    await w.click(await needButton("Help"), { wait: 500 });
    await w.click(await menuItem("Send feedback"), { wait: 900 });
  });

  await screen("app-rail-server-menu", async () => {
    await w.click(await optionalButton(/^Open server menu for /u, "server menu"), { wait: 500 });
    await w.waitFor(() => w.find("[role=menu]"), 5_000, "server menu");
  });

  await screen("app-server-add", async () => {
    await w.click(await optionalButton(/^Open server menu for /u, "server menu"), { wait: 500 });
    await w.click(await menuItem("Add a server"), { wait: 900 });
  });

  if (wanted("app-settings")) {
    await closeLayers();
    await w.step("app-settings-open", async () => {
      await w.click(await needButton("Settings"), { wait: 1_200 });
      await w.waitFor(() => w.find("input", "Search settings"), 8_000, "settings");
    });
    const tabs = w
      .all("[role=tab]")
      .filter((tab) => w.visible(tab) && tab.closest("nav, [role=tablist], aside"))
      .map((tab) => w.label(tab));
    await w.write("app-settings-tabs.json", tabs);
    for (const label of tabs) {
      const name = `app-settings-${label
        .replace(/[^a-z]+/giu, "-")
        .replace(/^-|-$/gu, "")
        .toLowerCase()}`;
      if (!wanted(name)) continue;
      await w.step(name, async () => {
        if (!w.find("input", "Search settings")) await w.click(await needButton("Settings"), { wait: 1_200 });
        const tab = w.all("[role=tab]").find((element) => w.visible(element) && w.label(element) === label);
        if (!tab) throw new Error(`settings tab ${label} is gone`);
        await w.click(tab, { wait: 900 });
        await w.shot(name, { wait: 450 });
        shots.push(name);
      });
    }
    await closeLayers();
  }

  if (wanted("app-server-settings")) {
    await closeLayers();
    const opened = await w.step("app-server-settings-open", async () => {
      await w.click(await optionalButton(/^Open server menu for /u, "server menu"), { wait: 500 });
      await w.click(await menuItem("Server settings"), { wait: 1_200 });
    });
    const tabs =
      opened.ok && !opened.skipped
        ? w
            .all("[role=tab]")
            .filter((tab) => w.visible(tab) && tab.closest("nav, [role=tablist], aside"))
            .map((tab) => w.label(tab))
        : [];
    await w.write("app-server-settings-tabs.json", tabs);
    for (const label of tabs) {
      const name = `app-server-settings-${label
        .replace(/[^a-z]+/giu, "-")
        .replace(/^-|-$/gu, "")
        .toLowerCase()}`;
      if (!wanted(name)) continue;
      await w.step(name, async () => {
        const tab = w.all("[role=tab]").find((element) => w.visible(element) && w.label(element) === label);
        if (!tab) throw new Error(`server settings tab ${label} is gone`);
        await w.click(tab, { wait: 900 });
        await w.shot(name, { wait: 450 });
        shots.push(name);
      });
    }
    await closeLayers();
  }

  if (wanted("app-dark")) {
    const dark = await window.__runner.call({ cmd: "appearance", dark: true });
    if (dark?.unsupported) await w.step("app-dark-boot", async () => w.skip(`no dark appearance: ${dark.unsupported}`));
    else {
      await w.waitFor(() => matchMedia("(prefers-color-scheme: dark)").matches, 5_000, "the dark appearance");
      await w.settle(800);
      await screen("app-dark-boot", async () => {});
      await screen("app-dark-settings", async () => {
        await w.click(await needButton("Settings"), { wait: 1_200 });
        await w.waitFor(() => w.find("input", "Search settings"), 8_000, "settings");
      });
      await window.__runner.call({ cmd: "appearance", dark: false });
    }
  }

  await w.write("shots.json", shots);
  await w.done(0);
})().catch(async (error) => {
  const w = window.__walk;
  await w.step("walk-start", async () => {
    throw error;
  });
  await w.done(1);
});

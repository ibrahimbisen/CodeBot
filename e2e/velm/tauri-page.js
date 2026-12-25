(() => {
  const control = "__VELM_QA_CONTROL__";
  const errors = [];
  window.__velmQaErrors = errors;
  window.addEventListener("error", (event) => errors.push(String(event.error?.stack ?? event.message).slice(0, 600)));
  window.addEventListener("unhandledrejection", (event) =>
    errors.push(String(event.reason?.stack ?? event.reason).slice(0, 600)),
  );
  const post = (path, body) =>
    fetch(`${control}${path}`, { method: "POST", body: JSON.stringify(body) }).catch(() => undefined);
  const pause = (ms) => new Promise((done) => setTimeout(done, ms));
  const plain = (value) => (value === undefined ? null : JSON.parse(JSON.stringify(value)));

  async function run(source) {
    const compiled = new Promise((resolve) => {
      window.__velmQaStep = resolve;
    });
    await window.__TAURI__.core.invoke("shell_test_eval", { script: `window.__velmQaStep(async () => (${source}));` });
    return plain(await (await compiled)());
  }

  async function loop() {
    for (;;) {
      let command;
      try {
        const response = await fetch(`${control}/next`);
        command = await response.json();
      } catch {
        await pause(500);
        continue;
      }
      if (command.stop) return;
      if (typeof command.id !== "number") continue;
      let reply;
      try {
        reply = { id: command.id, ok: true, value: await run(command.source) };
      } catch (error) {
        reply = { id: command.id, ok: false, error: String(error?.stack ?? error).slice(0, 2000) };
      }
      await post("/result", reply);
    }
  }

  void post("/hello", { href: location.href, at: Date.now() });
  void loop();
})();

(() => {
  if (window.__codebotOldTestScript) return;
  window.__codebotOldTestScript = true;
  let count = 0;
  const askShell = (source) =>
    new Promise((resolve, reject) => {
      count += 1;
      const name = `__codebotOldTestStep${count}`;
      window[name] = (step) => {
        delete window[name];
        try {
          resolve(step());
        } catch (error) {
          reject(error);
        }
      };
      window.__TAURI__.core
        .invoke("shell_test_eval", { script: `window.${name}(() => (${source}));` })
        .catch((error) => {
          delete window[name];
          reject(error);
        });
    });
  window.Function = new Proxy(window.Function, {
    construct(target, args, newTarget) {
      const step = args.length === 1 ? /^return \(([\s\S]*)\);$/.exec(String(args[0])) : null;
      if (!step) return Reflect.construct(target, args, newTarget);
      return () => async (...values) => (await askShell(step[1]))(...values);
    },
  });
  window.eval = (source) => (typeof source === "string" ? askShell(source) : source);
})();

(() => {
  if (window.__codebotOldTestScript) return;
  window.__codebotOldTestScript = true;
  const makeFunction = window.Function;
  const evaluate = window.eval;
  let count = 0;
  const askShell = (source) =>
    new Promise((resolve, reject) => {
      count += 1;
      const name = `__codebotOldTestStep${count}`;
      const finish = (action) => {
        delete window[name];
        action();
      };
      window[name] = (step) =>
        finish(() => {
          try {
            resolve(step());
          } catch (error) {
            reject(error);
          }
        });
      window.__TAURI__.core
        .invoke("shell_test_eval", { script: `window.${name}(() => (${source}));` })
        .catch((error) => finish(() => reject(error)));
    });
  window.Function = new Proxy(makeFunction, {
    construct(target, args, newTarget) {
      try {
        return Reflect.construct(target, args, newTarget);
      } catch (error) {
        const step = args.length === 1 ? /^return \(([\s\S]*)\);$/.exec(String(args[0])) : null;
        if (!step) throw error;
        return () => async (...values) => (await askShell(step[1]))(...values);
      }
    },
  });
  window.eval = (source) => {
    try {
      return evaluate(source);
    } catch (error) {
      if (typeof source !== "string" || !(error instanceof EvalError)) throw error;
      return askShell(source);
    }
  };
})();

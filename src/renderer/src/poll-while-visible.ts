export function pollWhileVisible(ask: () => void, everyMs: number): () => void {
  let missed = false;
  const askWhenVisible = () => {
    missed = document.hidden;
    if (!missed) ask();
  };
  const askAfterReturn = () => {
    if (missed && !document.hidden) askWhenVisible();
  };
  const timer = window.setInterval(askWhenVisible, everyMs);
  document.addEventListener("visibilitychange", askAfterReturn);
  return () => {
    window.clearInterval(timer);
    document.removeEventListener("visibilitychange", askAfterReturn);
  };
}

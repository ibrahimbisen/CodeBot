import { createSignal, onSettled } from "solid-js";

const MINUTE_MS = 60_000;

export function createMinuteClock(): () => number {
  const [now, setNow] = createSignal(Date.now());
  onSettled(() => {
    const timer = window.setInterval(() => setNow(Date.now()), MINUTE_MS);
    return () => window.clearInterval(timer);
  });
  return now;
}

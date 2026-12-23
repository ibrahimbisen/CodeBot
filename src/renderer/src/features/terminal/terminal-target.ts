export function inTerminal(target: EventTarget | null): boolean {
  return target instanceof Element && target.closest(".terminal-host") !== null;
}

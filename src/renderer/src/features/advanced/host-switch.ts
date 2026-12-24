import { createEffect, createSignal } from "solid-js";

const FIRST_RETRY_MS = 3_000;
const LAST_RETRY_MS = 60_000;

const sameJson = (before: unknown, after: unknown): boolean => JSON.stringify(before) === JSON.stringify(after);

export function hostReading<T>(serverKey: () => string | undefined, read: (serverId: string) => Promise<T>) {
  const [value, setValue] = createSignal<T | undefined>(undefined, { equals: sameJson });
  const [failed, setFailed] = createSignal(false);
  let changes = 0;
  createEffect(serverKey, (serverId) => {
    setValue(undefined);
    setFailed(false);
    if (serverId === undefined) return;
    let timer: ReturnType<typeof setTimeout> | undefined;
    let known = false;
    let reading = false;
    let ended = false;
    const attempt = (delayMs: number): void => {
      const before = changes;
      reading = true;
      read(serverId)
        .then(
          (next) => {
            if (ended) return;
            known = true;
            setFailed(false);
            if (changes === before) setValue(() => next);
          },
          () => {
            if (ended) return;
            if (!known) setFailed(true);
            timer = setTimeout(() => attempt(Math.min(delayMs * 2, LAST_RETRY_MS)), delayMs);
          },
        )
        .finally(() => {
          reading = false;
        });
    };
    const readAgain = (): void => {
      if (reading) return;
      clearTimeout(timer);
      attempt(FIRST_RETRY_MS);
    };
    window.addEventListener("focus", readAgain);
    attempt(FIRST_RETRY_MS);
    return () => {
      ended = true;
      clearTimeout(timer);
      window.removeEventListener("focus", readAgain);
    };
  });
  return {
    value,
    failed,
    changed(serverId: string, next: T): void {
      changes += 1;
      if (serverKey() === serverId) setValue(() => next);
    },
  };
}

export function hostSwitch<T, Change>(
  serverKey: () => string | undefined,
  read: (serverId: string) => Promise<T>,
  write: (change: Change, serverId: string) => Promise<T>,
) {
  const reading = hostReading(serverKey, read);
  return {
    value: reading.value,
    failed: reading.failed,
    async change(change: Change): Promise<void> {
      const serverId = serverKey();
      if (serverId === undefined) return;
      reading.changed(serverId, await write(change, serverId));
    },
  };
}

const RETRY_WINDOW_MS = 10 * 60_000;

export function retryOperationIds(makeId: () => string) {
  const failedWrites = new Map<string, { id: string; at: number }>();
  return (request: unknown) => {
    const key = JSON.stringify(request);
    for (const [failedKey, { at }] of failedWrites)
      if (Date.now() - at >= RETRY_WINDOW_MS) failedWrites.delete(failedKey);
    const id = failedWrites.get(key)?.id ?? makeId();
    failedWrites.delete(key);
    return {
      id,
      failed: () => {
        failedWrites.set(key, { id, at: Date.now() });
      },
    };
  };
}

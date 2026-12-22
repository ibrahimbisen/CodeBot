export interface LivePageWindowTarget {
  path: string;
  name: string;
}

export function readLivePageWindowTarget(search: string): LivePageWindowTarget | null {
  const query = new URLSearchParams(search);
  const path = query.get("path");
  if (query.get("window") !== "live-page" || !path) return null;
  return { path, name: query.get("name") || path };
}

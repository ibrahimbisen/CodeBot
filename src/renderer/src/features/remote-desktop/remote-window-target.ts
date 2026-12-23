export interface RemoteWindowTarget {
  serverId: string;
}

export function readRemoteWindowTarget(search: string): RemoteWindowTarget | null {
  const query = new URLSearchParams(search);
  const serverId = query.get("server");
  if (query.get("window") !== "remote" || !serverId) return null;
  return { serverId };
}

export function isPrivateNetworkCandidate(candidate: string): boolean {
  const fields = candidate.replace(/^a=/u, "").trim().split(/\s+/u);
  const address = fields[4];
  const type = fields[7];
  if (fields[6] !== "typ" || type !== "host" || !address) return false;
  return isPrivateNetworkAddress(address);
}

export function privateNetworkSdp(sdp: string): string {
  return sdp
    .split(/\r\n/u)
    .filter((line) => !line.startsWith("a=candidate:") || isPrivateNetworkCandidate(line))
    .join("\r\n");
}

export function isPrivateNetworkAddress(address: string): boolean {
  const name = address.toLowerCase();
  if (name.endsWith(".local")) return true;
  if (name.includes(":")) return /^f[cd][0-9a-f]{2}:/u.test(name);
  const octets = name.split(".").map(Number);
  if (octets.length !== 4 || octets.some((octet) => !Number.isInteger(octet) || octet < 0 || octet > 255)) return false;
  const [first = 0, second = 0] = octets;
  return (
    first === 10 ||
    (first === 172 && second >= 16 && second <= 31) ||
    (first === 192 && second === 168) ||
    (first === 100 && second >= 64 && second <= 127)
  );
}

export function lanHostCandidate(candidate: string, lanAddress: string): string | null {
  const fields = candidate.split(" ");
  if (fields[2]?.toLowerCase() !== "udp" || fields[7] !== "host" || !fields[4]?.endsWith(".local")) return null;
  if (!isLanAddress(lanAddress)) return null;
  fields[4] = lanAddress;
  return fields.join(" ");
}

export function isLanAddress(address: string): boolean {
  return /^(10|192\.168|172\.(1[6-9]|2\d|3[01]))(\.\d{1,3}){2,3}$/u.test(address);
}

export interface PathCandidate {
  candidateType?: string;
  address?: string | null;
}

export function isHomeNetworkPath(
  local: PathCandidate | null | undefined,
  remote: PathCandidate | null | undefined,
  roundTripSeconds: number | undefined,
): boolean {
  if (roundTripSeconds === undefined || roundTripSeconds > HOME_ROUND_TRIP_SECONDS) return false;
  return [local, remote].every(
    (candidate) =>
      (candidate?.candidateType === "host" || candidate?.candidateType === "prflx") &&
      (!candidate.address || candidate.address.endsWith(".local") || isLanAddress(candidate.address)),
  );
}

export function isTailscalePath(
  local: PathCandidate | null | undefined,
  remote: PathCandidate | null | undefined,
): boolean {
  const addresses = [local, remote].map((candidate) => candidate?.address ?? "");
  return (
    addresses.some(isTailscaleAddress) &&
    addresses.every((address) => !address || address.endsWith(".local") || isTailscaleAddress(address))
  );
}

function isTailscaleAddress(address: string): boolean {
  return /^100\.(6[4-9]|[7-9]\d|1[01]\d|12[0-7])(\.\d{1,3}){2}$|^fd7a:115c:a1e0:/iu.test(address);
}

const HOME_ROUND_TRIP_SECONDS = 0.05;

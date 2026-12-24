import dgram from "node:dgram";
import os from "node:os";

// The UDP relay with the network conditions.
class Lane {
  constructor(link) {
    this.link = link;
    this.queue = [];
    this.busyUntil = 0;
    this.lastRelease = 0;
    this.sent = 0;
    this.dropped = 0;
    this.bytes = 0;
  }
  push(packet, send) {
    const now = performance.now();
    const link = this.link;
    const burst = link.burst && now % link.burst.every < link.burst.ms;
    if (burst || link.blocks?.(packet) || (link.loss > 0 && Math.random() * 100 < link.loss)) {
      this.dropped += 1;
      return;
    }
    let ready = now;
    if (link.mbit > 0) {
      const start = Math.max(this.busyUntil, now);
      // A router queue of 100 ms: a packet that would wait longer is dropped.
      if (start - now > 100) {
        this.dropped += 1;
        return;
      }
      this.busyUntil = start + (packet.length * 8) / (link.mbit * 1000);
      ready = this.busyUntil;
    }
    let release = ready + link.rtt / 2 + (link.jitter > 0 ? Math.random() * link.jitter : 0);
    if (link.stall && release % link.stall.every < link.stall.ms)
      release += link.stall.ms - (release % link.stall.every);
    if (release < this.lastRelease) release = this.lastRelease;
    this.lastRelease = release;
    this.queue.push({ release, packet, send });
  }
  flush(now) {
    while (this.queue.length > 0 && this.queue[0].release <= now) {
      const { packet, send } = this.queue.shift();
      this.sent += 1;
      this.bytes += packet.length;
      send(packet);
    }
  }
}

export async function makeRelay(link) {
  const bind = () =>
    new Promise((resolve) => {
      const socket = dgram.createSocket("udp4");
      socket.bind(0, "0.0.0.0", () => resolve(socket));
    });
  // The viewer sends to `towardHost`; the host sends to `towardViewer`.
  const towardHost = await bind();
  const towardViewer = await bind();
  const up = new Lane(Object.assign(Object.create(link), link.toHost));
  const relay = { host: null, viewer: null, down: new Lane(link), up, towardHost, towardViewer };
  // A browser hides the address of its candidate (a ".local" name) and has one socket for each network interface.
  // So the relay learns the address of each peer from the first packet that the peer sends to the relay, and takes
  // packets only from that address.
  const same = (peer, from) => peer.address === from.address && peer.port === from.port;
  towardHost.on("error", () => undefined);
  towardViewer.on("error", () => undefined);
  towardHost.on("message", (packet, from) => {
    if (!relay.viewer) relay.viewer = { address: from.address, port: from.port };
    if (!same(relay.viewer, from) || !relay.host) return;
    const host = relay.host;
    relay.up.push(packet, (bytes) => towardViewer.send(bytes, host.port, host.address, () => undefined));
  });
  towardViewer.on("message", (packet, from) => {
    if (!relay.host) relay.host = { address: from.address, port: from.port };
    if (!same(relay.host, from) || !relay.viewer) return;
    const viewer = relay.viewer;
    relay.down.push(packet, (bytes) => towardHost.send(bytes, viewer.port, viewer.address, () => undefined));
  });
  // A timer of 1 ms is not exact in Node: a tight loop on `setImmediate` gives packets their time within about 0.1 ms.
  let running = true;
  const turn = () => {
    if (!running) return;
    const now = performance.now();
    relay.down.flush(now);
    relay.up.flush(now);
    setImmediate(turn);
  };
  turn();
  relay.stop = () => {
    running = false;
    towardHost.close();
    towardViewer.close();
  };
  return relay;
}

function localAddress() {
  for (const list of Object.values(os.networkInterfaces()))
    for (const item of list ?? []) if (item.family === "IPv4" && !item.internal) return item.address;
  return "127.0.0.1";
}

/** The first UDP host candidate of a peer goes to the other peer with the address of the relay. */
export function relayCandidate(candidate, relaySocket, first) {
  const parts = candidate.candidate.split(" ");
  if (parts.length < 8 || parts[2].toLowerCase() !== "udp" || parts[7] !== "host" || parts[4].includes(":"))
    return null;
  if (!first()) return null;
  parts[4] = LOCAL;
  parts[5] = String(relaySocket.address().port);
  return { ...candidate, candidate: parts.join(" ") };
}
const LOCAL = localAddress();

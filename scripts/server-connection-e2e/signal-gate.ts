import { isDynamicRecord, isString } from "@codebot/contracts/runtime-values";
import type { Server, ServerWebSocket } from "bun";

type Role = "host" | "client";

interface Link {
  role: Role | null;
  upstream: WebSocket | null;
  waiting: Array<string | Uint8Array<ArrayBuffer>>;
  silent: boolean;
}

function roleOf(data: string | Uint8Array): Role | null {
  if (!isString(data)) return null;
  const message = JSON.parse(data) satisfies unknown;
  if (!isDynamicRecord(message) || message.type !== "hello") return null;
  return message.peer === "host" ? "host" : "client";
}

export class SignalGate {
  hellos: Array<{ at: number; role: Role; accepted: boolean }> = [];
  private server: Server<Link> | null = null;
  private links = new Set<ServerWebSocket<Link>>();
  private hostsHeld = false;

  constructor(
    private readonly port: number,
    private readonly target: string,
  ) {}

  open(): void {
    if (this.server) return;
    this.server = Bun.serve<Link>({
      port: this.port,
      hostname: "127.0.0.1",
      fetch: (request, server) =>
        server.upgrade(request, { data: { role: null, upstream: null, waiting: [], silent: false } })
          ? undefined
          : this.forward(request),
      websocket: {
        idleTimeout: 0,
        open: (socket) => {
          this.links.add(socket);
        },
        message: (socket, data) => this.fromApp(socket, data),
        close: (socket) => {
          this.links.delete(socket);
          socket.data.upstream?.close();
        },
      },
    });
  }

  async close(): Promise<void> {
    await this.server?.stop(true);
    this.server = null;
  }

  holdHosts(held: boolean): void {
    this.hostsHeld = held;
  }

  silence(role: Role) {
    let count = 0;
    for (const link of this.links) {
      if (link.data.role !== role || link.data.silent) continue;
      link.data.silent = true;
      link.data.upstream?.close();
      count += 1;
    }
    return count;
  }

  connects(since: number, role?: Role): number {
    return this.hellos.filter((hello) => hello.accepted && hello.at >= since && (!role || hello.role === role)).length;
  }

  private forward(request: Request): Promise<Response> {
    const url = new URL(request.url);
    return fetch(`${this.target}${url.pathname}${url.search}`, {
      method: request.method,
      headers: request.headers,
      body: request.body,
    });
  }

  private fromApp(socket: ServerWebSocket<Link>, data: string | Uint8Array<ArrayBuffer>): void {
    const link = socket.data;
    if (link.silent) return;
    if (!link.role) {
      const role = roleOf(data);
      if (!role) {
        socket.close(1003, "Hello expected");
        return;
      }
      link.role = role;
      const accepted = role === "client" || !this.hostsHeld;
      this.hellos.push({ at: Date.now(), role, accepted });
      if (!accepted) {
        socket.close(1013, "The account service is unavailable.");
        return;
      }
      this.dial(socket, link);
    }
    if (link.upstream?.readyState === WebSocket.OPEN) link.upstream.send(data);
    else link.waiting.push(data);
  }

  private dial(socket: ServerWebSocket<Link>, link: Link): void {
    const upstream = new WebSocket(`${this.target.replace("http", "ws")}/v1/signal`);
    link.upstream = upstream;
    upstream.addEventListener("open", () => {
      for (const data of link.waiting.splice(0)) upstream.send(data);
    });
    upstream.addEventListener("message", (event) => {
      if (!link.silent && isString(event.data)) socket.send(event.data);
    });
    upstream.addEventListener("close", (event) => {
      if (!link.silent) socket.close(event.code >= 1000 && event.code !== 1006 ? event.code : 1013, event.reason);
    });
  }
}

// Apple's push service speaks only HTTP/2, and the `fetch` of Bun speaks HTTP/1.1. This is the part of `fetch` that the
// push relay needs (`ApnsRelaySender`), on `node:http2`. It keeps one connection for each Apple address, as Apple asks.
import { type ClientHttp2Session, connect, constants } from "node:http2";

const IDLE_CLOSE_MS = 5 * 60_000;
const MAXIMUM_ANSWER_CHARACTERS = 4_096;

export class ApnsHttp2 {
  readonly #sessions = new Map<string, ClientHttp2Session>();

  readonly fetch = (input: string, init: RequestInit): Promise<Response> => {
    const url = new URL(input);
    return new Promise((resolve, reject) => {
      const signal = init.signal ?? null;
      if (signal?.aborted) {
        reject(new Error("The push request was stopped."));
        return;
      }
      const session = this.#session(url.origin);
      const stream = session.request({
        ...Object.fromEntries(new Headers(init.headers)),
        [constants.HTTP2_HEADER_METHOD]: init.method ?? "GET",
        [constants.HTTP2_HEADER_PATH]: `${url.pathname}${url.search}`,
      });
      let status = 0;
      let answer = "";
      // A connection that does not answer can be dead: the next push makes a new one.
      const stop = () => {
        stream.close(constants.NGHTTP2_CANCEL);
        this.#drop(url.origin, session);
        session.destroy();
        reject(new Error("The push service did not answer in time."));
      };
      const finish = (settle: () => void) => {
        signal?.removeEventListener("abort", stop);
        settle();
      };
      signal?.addEventListener("abort", stop, { once: true });
      stream.setEncoding("utf8");
      stream.on("response", (headers) => {
        status = Number(headers[constants.HTTP2_HEADER_STATUS] ?? 0);
      });
      stream.on("data", (text: string) => {
        if (answer.length < MAXIMUM_ANSWER_CHARACTERS) answer += text;
      });
      stream.on("end", () =>
        finish(() => {
          if (status < 200 || status > 599) reject(new Error("The push service gave no status."));
          else resolve(new Response(status === 204 || status === 304 ? null : answer, { status }));
        }),
      );
      stream.on("error", (error) => finish(() => reject(error)));
      stream.on("close", () => finish(() => reject(new Error("The push connection closed."))));
      stream.end(typeof init.body === "string" ? init.body : undefined);
    });
  };

  close(): void {
    for (const session of this.#sessions.values()) session.destroy();
    this.#sessions.clear();
  }

  #session(origin: string): ClientHttp2Session {
    const known = this.#sessions.get(origin);
    if (known && !known.closed && !known.destroyed) return known;
    const session = connect(origin);
    const drop = () => this.#drop(origin, session);
    session.on("error", drop);
    session.on("goaway", drop);
    session.on("close", drop);
    session.setTimeout(IDLE_CLOSE_MS, () => {
      drop();
      session.close();
    });
    session.unref();
    this.#sessions.set(origin, session);
    return session;
  }

  #drop(origin: string, session: ClientHttp2Session): void {
    if (this.#sessions.get(origin) === session) this.#sessions.delete(origin);
  }
}

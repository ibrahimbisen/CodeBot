import {
  type OpenRemoteTerminalInput,
  REMOTE_TERMINAL_LIMITS,
  type ReadRemoteTerminalInput,
  type RemoteTerminal,
  type RemoteTerminalInputWritten,
  type RemoteTerminalList,
  type RemoteTerminalOutput,
  type RemoteTerminalRef,
  type ResizeRemoteTerminalInput,
  type WriteRemoteTerminalInput,
} from "@codebot/contracts/ipc";

export interface RemoteTerminalCalls {
  open(input: OpenRemoteTerminalInput): Promise<RemoteTerminal>;
  list(): Promise<RemoteTerminalList>;
  read(input: ReadRemoteTerminalInput): Promise<RemoteTerminalOutput>;
  write(input: WriteRemoteTerminalInput): Promise<RemoteTerminalInputWritten>;
  resize(input: ResizeRemoteTerminalInput): Promise<void>;
  close(input: RemoteTerminalRef): Promise<void>;
}

export type RemoteTerminalFailure = "retry" | "closed" | "forbidden";

export interface RemoteTerminalEnd {
  reason: "exited" | "closed" | "forbidden";
  code: number | null;
}

export interface RemoteTerminalOptions {
  calls: RemoteTerminalCalls;
  failure: (error: unknown) => RemoteTerminalFailure;
  onData: (data: string) => void;
  onGap: () => void;
  onEnd: (end: RemoteTerminalEnd) => void;
  onLost?: (lost: boolean) => void;
  onRefused?: () => void;
  wait?: (ms: number) => Promise<void>;
  answerMs?: number;
  createKey?: () => string;
}

export interface RemoteTerminalClient {
  readonly terminal: RemoteTerminal;
  write(data: string): boolean;
  resize(cols: number, rows: number): void;
  shown(length: number): void;
  detach(): void;
  close(): Promise<void>;
}

const OPEN_TRIES = 5;
const CLOSE_TRIES = 8;
const FIRST_PAUSE = 500;
const LONGEST_PAUSE = 4_000;
const ANSWER_MS = 4_000;
const MAX_TYPED = 1024 * 1024;
const MAX_UNSHOWN = 512 * 1024;

const pauseAfter = (tries: number) => Math.min(LONGEST_PAUSE, FIRST_PAUSE * 2 ** Math.min(tries, 8));
const sleep = (ms: number) => new Promise<void>((resolve) => setTimeout(resolve, ms));

function firstPart(text: string, limit: number): string {
  if (text.length <= limit) return text;
  const last = text.charCodeAt(limit - 1);
  return text.slice(0, last >= 0xd800 && last <= 0xdbff ? limit - 1 : limit);
}

export function remoteTerminalFailure(status: number | null): RemoteTerminalFailure {
  if (status === 401 || status === 403) return "forbidden";
  if (status === 400 || status === 404) return "closed";
  return "retry";
}

export async function openRemoteTerminal(
  options: RemoteTerminalOptions,
  input: Omit<OpenRemoteTerminalInput, "key">,
): Promise<RemoteTerminalClient> {
  const wait = options.wait ?? sleep;
  const key = options.createKey?.() ?? crypto.randomUUID();
  for (let tries = 0; ; tries += 1) {
    try {
      return follow(options, await options.calls.open({ ...input, key }), 0);
    } catch (error) {
      if (tries + 1 >= OPEN_TRIES || options.failure(error) !== "retry") throw error;
      await wait(pauseAfter(tries));
    }
  }
}

export function attachRemoteTerminal(options: RemoteTerminalOptions, terminal: RemoteTerminal): RemoteTerminalClient {
  return follow(options, terminal, null);
}

export async function closeLeftRemoteTerminals(calls: Pick<RemoteTerminalCalls, "list" | "close">): Promise<void> {
  const { terminals } = await calls.list();
  await Promise.all(terminals.map(({ id }) => calls.close({ id }).catch(() => undefined)));
}

function follow(
  options: RemoteTerminalOptions,
  terminal: RemoteTerminal,
  writtenAtStart: number | null,
): RemoteTerminalClient {
  const { calls } = options;
  const { id } = terminal;
  const wait = options.wait ?? sleep;
  let stopped = false;
  let typed = "";
  let written = writtenAtStart;
  let writing = false;
  let size: { cols: number; rows: number } | null = null;
  let resizing = false;
  let unshown = 0;
  let room: (() => void) | null = null;
  let lost = false;
  let full = false;
  const answerMs = options.answerMs ?? ANSWER_MS;

  const setLost = (next: boolean) => {
    if (lost === next || stopped) return;
    lost = next;
    options.onLost?.(next);
  };
  const stop = () => {
    stopped = true;
    typed = "";
    size = null;
    room?.();
  };
  const end = (reason: RemoteTerminalEnd["reason"], code: number | null) => {
    if (stopped) return;
    setLost(false);
    stop();
    options.onEnd({ reason, code });
  };
  async function until<Answer>(
    request: () => Promise<Answer>,
    settled?: () => Answer | null,
    longest = answerMs,
  ): Promise<Answer | null> {
    for (let tries = 0; !stopped; tries += 1) {
      const known = settled?.();
      if (known) return known;
      const silent = setTimeout(() => setLost(true), longest);
      try {
        const answer = await request();
        setLost(false);
        return answer;
      } catch (error) {
        const failure = options.failure(error);
        if (failure !== "retry") {
          end(failure, null);
          return null;
        }
        setLost(true);
        clearTimeout(silent);
        await wait(pauseAfter(tries));
      } finally {
        clearTimeout(silent);
      }
    }
    return null;
  }

  async function read(): Promise<void> {
    let after = 0;
    let waitMs = 0;
    while (!stopped) {
      if (unshown > MAX_UNSHOWN) {
        await new Promise<void>((resolve) => {
          room = resolve;
        });
        room = null;
        continue;
      }
      const output = await until(() => calls.read({ id, after, waitMs }), undefined, waitMs + answerMs);
      if (!output || stopped) return;
      waitMs = REMOTE_TERMINAL_LIMITS.waitMs;
      if (output.from > after) options.onGap();
      if (output.data !== "") {
        unshown += output.data.length;
        options.onData(output.data);
      }
      after = output.next;
      written = Math.max(written ?? 0, output.inputSequence);
      if (!output.running) end("exited", output.exitCode);
      void send();
    }
  }

  async function send(): Promise<void> {
    if (writing || written === null) return;
    writing = true;
    while (typed !== "" && !stopped) {
      const data = firstPart(typed, REMOTE_TERMINAL_LIMITS.input);
      const sequence = written + 1;
      typed = typed.slice(data.length);
      const answer = await until(
        () => calls.write({ id, sequence, data }),
        () => (written !== null && written >= sequence ? { sequence } : null),
      );
      if (!answer) break;
      written = Math.max(written, sequence);
    }
    writing = false;
    if (typed === "") full = false;
  }

  async function sendSize(): Promise<void> {
    if (resizing) return;
    resizing = true;
    while (size && !stopped) {
      const next = size;
      size = null;
      const sent = await until(async () => {
        await calls.resize({ id, ...(size ?? next) });
        return true;
      });
      if (!sent) break;
    }
    resizing = false;
  }

  void read();
  return {
    terminal,
    write(data) {
      if (stopped || lost || full) return false;
      if (typed.length + data.length > MAX_TYPED) {
        full = typed !== "" || writing;
        options.onRefused?.();
        return false;
      }
      typed += data;
      void send();
      return true;
    },
    resize(cols, rows) {
      if (stopped) return;
      size = { cols, rows };
      void sendSize();
    },
    shown(length) {
      unshown = Math.max(0, unshown - length);
      if (unshown <= MAX_UNSHOWN) room?.();
    },
    detach: stop,
    async close() {
      stop();
      for (let tries = 0; tries < CLOSE_TRIES; tries += 1) {
        try {
          await calls.close({ id });
          return;
        } catch (error) {
          if (options.failure(error) !== "retry") return;
          await wait(pauseAfter(tries));
        }
      }
    },
  };
}

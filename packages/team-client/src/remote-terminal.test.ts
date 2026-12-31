import { afterEach, describe, expect, it, vi } from "vitest";
import {
  attachRemoteTerminal,
  closeLeftRemoteTerminals,
  openRemoteTerminal,
  type RemoteTerminalCalls,
  type RemoteTerminalClient,
  type RemoteTerminalEnd,
  remoteTerminalFailure,
} from "./remote-terminal";

class Refused extends Error {
  constructor(readonly status: number) {
    super(`Refused with ${status}`);
  }
}

const tick = () => new Promise<void>((resolve) => setTimeout(resolve, 1));

class Host implements RemoteTerminalCalls {
  output = "";
  start = 0;
  typed: string[] = [];
  sequence = 0;
  keys = new Map<string, string>();
  exit: number | null = null;
  status: number | null = null;
  cut = false;
  cutAnswers = 0;
  sizes: string[] = [];
  closed: string[] = [];
  reads = 0;

  private async through<Answer>(work: () => Answer): Promise<Answer> {
    await tick();
    if (this.cut) throw new Error("The connection is lost.");
    if (this.status !== null) throw new Refused(this.status);
    const answer = work();
    if (this.cutAnswers > 0) {
      this.cutAnswers -= 1;
      throw new Error("The answer is lost.");
    }
    return answer;
  }

  open: RemoteTerminalCalls["open"] = ({ key }) =>
    this.through(() => {
      const id = this.keys.get(key) ?? `terminal-${this.keys.size + 1}`;
      this.keys.set(key, id);
      return { id, shell: "zsh", cwd: "/", startedAt: 1, running: true };
    });
  list: RemoteTerminalCalls["list"] = () =>
    this.through(() => ({
      terminals: [...this.keys.values()].map((id) => ({ id, shell: "zsh", cwd: "/", startedAt: 1, running: true })),
    }));
  read: RemoteTerminalCalls["read"] = ({ after }) =>
    this.through(() => {
      this.reads += 1;
      const from = Math.max(after, this.start);
      const data = this.output.slice(from - this.start, from - this.start + 10);
      const next = from + data.length;
      const running = this.exit === null || next < this.start + this.output.length;
      return { data, from, next, inputSequence: this.sequence, running, exitCode: running ? null : this.exit };
    });
  write: RemoteTerminalCalls["write"] = ({ sequence, data }) =>
    this.through(() => {
      if (sequence === this.sequence + 1) {
        this.typed.push(data);
        this.sequence = sequence;
      } else if (sequence > this.sequence) throw new Refused(409);
      return { sequence: this.sequence };
    });
  resize: RemoteTerminalCalls["resize"] = ({ cols, rows }) =>
    this.through(() => {
      this.sizes.push(`${cols}x${rows}`);
    });
  close: RemoteTerminalCalls["close"] = ({ id }) =>
    this.through(() => {
      this.closed.push(id);
    });
}

const clients: RemoteTerminalClient[] = [];
afterEach(() => {
  for (const client of clients.splice(0)) client.detach();
});

function screen(host: Host) {
  const seen: { text: string; gaps: number; refused: number; ends: RemoteTerminalEnd[]; lost: boolean[] } = {
    text: "",
    gaps: 0,
    refused: 0,
    ends: [],
    lost: [],
  };
  let client: RemoteTerminalClient | undefined;
  const options = {
    calls: host,
    failure: (error: unknown) => remoteTerminalFailure(error instanceof Refused ? error.status : null),
    onData: (data: string) => {
      seen.text += data;
      client?.shown(data.length);
    },
    onGap: () => {
      seen.gaps += 1;
    },
    onEnd: (end: RemoteTerminalEnd) => seen.ends.push(end),
    onLost: (lost: boolean) => seen.lost.push(lost),
    onRefused: () => {
      seen.refused += 1;
    },
    wait: tick,
  };
  const keep = (next: RemoteTerminalClient) => {
    client = next;
    clients.push(next);
    return next;
  };
  return {
    seen,
    options,
    open: async () => keep(await openRemoteTerminal(options, { cwd: null, cols: 80, rows: 24 })),
    attach: () =>
      keep(attachRemoteTerminal(options, { id: "terminal-1", shell: "zsh", cwd: "/", startedAt: 1, running: true })),
  };
}

describe("a terminal of another server", () => {
  it("shows the missed output once after a break of the connection", async () => {
    const host = new Host();
    const { seen, open } = screen(host);
    await open();
    host.output += "before ";
    await vi.waitFor(() => expect(seen.text).toBe("before "));
    host.cut = true;
    host.output += "while the connection was lost ";
    await vi.waitFor(() => expect(seen.lost).toEqual([true]));
    host.cut = false;
    host.cutAnswers = 2;
    host.output += "after";
    await vi.waitFor(() => expect(seen.text).toBe("before while the connection was lost after"));
    expect(seen).toMatchObject({ gaps: 0, ends: [] });
    expect(seen.lost.at(-1)).toBe(false);
  });

  it("sends typed text once and in order when the answers get lost", async () => {
    const host = new Host();
    const { seen, open } = screen(host);
    const client = await open();
    host.cutAnswers = 3;
    client.write("rm one");
    client.write("\r");
    await vi.waitFor(() => expect(host.typed.join("")).toBe("rm one\r"));
    await vi.waitFor(() => expect(seen.lost.at(-1)).toBe(false));
    host.cut = true;
    expect(client.write("ls")).toBe(true);
    expect(client.write(" -la\r")).toBe(true);
    await vi.waitFor(() => expect(seen.lost.at(-1)).toBe(true));
    host.cut = false;
    await vi.waitFor(() => expect(host.typed.join("")).toBe("rm one\rls -la\r"));
    await tick();
    expect(host.typed.join("")).toBe("rm one\rls -la\r");
  });

  it("takes no new text until the connection is back", async () => {
    const host = new Host();
    const { seen, open } = screen(host);
    const client = await open();
    host.cut = true;
    await vi.waitFor(() => expect(seen.lost).toEqual([true]));
    expect(client.write("rm -r build\r")).toBe(false);
    host.cut = false;
    await vi.waitFor(() => expect(seen.lost.at(-1)).toBe(false));
    expect(client.write("ls\r")).toBe(true);
    await vi.waitFor(() => expect(host.typed).toEqual(["ls\r"]));
    expect(seen.refused).toBe(0);
  });

  it("says that the connection is lost when an answer does not come", async () => {
    const host = new Host();
    const { seen, options } = screen(host);
    const write = host.write;
    let answer: () => void = () => undefined;
    host.write = async (input) => {
      const written = await write(input);
      await new Promise<void>((resolve) => {
        answer = resolve;
      });
      return written;
    };
    host.read = () => new Promise(() => undefined);
    const client = attachRemoteTerminal(
      { ...options, answerMs: 20 },
      { id: "terminal-1", shell: "zsh", cwd: "/", startedAt: 1, running: true },
    );
    clients.push(client);
    await vi.waitFor(() => expect(seen.lost).toEqual([true]));
    expect(client.write("x")).toBe(false);
    const opened = await openRemoteTerminal({ ...options, answerMs: 200 }, { cwd: null, cols: 80, rows: 24 });
    clients.push(opened);
    expect(opened.write("y")).toBe(true);
    await vi.waitFor(() => expect(seen.lost).toEqual([true, true]));
    expect(opened.write("z")).toBe(false);
    answer();
    await vi.waitFor(() => expect(seen.lost.at(-1)).toBe(false));
    expect(host.typed).toEqual(["y"]);
  });

  it("does not run the start of a paste that is too long", async () => {
    const host = new Host();
    const { seen, open } = screen(host);
    const client = await open();
    expect(client.write("echo ")).toBe(true);
    expect(client.write("a".repeat(1024 * 1024))).toBe(false);
    expect(client.write("\r")).toBe(false);
    expect(seen.refused).toBe(1);
    await vi.waitFor(() => expect(host.typed).toEqual(["echo "]));
    await vi.waitFor(() => expect(client.write("ok")).toBe(true));
    await vi.waitFor(() => expect(host.typed).toEqual(["echo ", "ok"]));
  });

  it("splits a long paste and keeps each character whole", async () => {
    const host = new Host();
    const { open } = screen(host);
    const client = await open();
    const text = `${"a".repeat(32_767)}😀${"b".repeat(40_000)}`;
    client.write(text);
    await vi.waitFor(() => expect(host.typed.join("")).toBe(text));
    expect(host.typed.every((part) => part.length <= 32_768 && !/\p{Surrogate}/u.test(part))).toBe(true);
  });

  it("does not open a second terminal when the first answer gets lost", async () => {
    const host = new Host();
    host.cutAnswers = 1;
    const client = await screen(host).open();
    expect(client.terminal.id).toBe("terminal-1");
    expect(host.keys.size).toBe(1);
  });

  it("stops at once when the host refuses to open one", async () => {
    const host = new Host();
    host.status = 403;
    await expect(screen(host).open()).rejects.toThrow("Refused with 403");
  });

  it("says when the host dropped old output", async () => {
    const host = new Host();
    const { seen, open } = screen(host);
    await open();
    host.output = "end";
    host.start = 5_000;
    await vi.waitFor(() => expect(seen.text).toBe("end"));
    expect(seen.gaps).toBe(1);
  });

  it("goes on with the number of the last input when it shows a terminal again", async () => {
    const host = new Host();
    host.output = "kept";
    host.sequence = 7;
    const { seen, attach } = screen(host);
    attach().write("x");
    await vi.waitFor(() => expect(host.typed).toEqual(["x"]));
    expect(host.sequence).toBe(8);
    expect(seen.text).toBe("kept");
  });

  it("gives all output before the end of the shell", async () => {
    const host = new Host();
    const { seen, open } = screen(host);
    await open();
    host.output = "a long last line of the shell";
    host.exit = 3;
    await vi.waitFor(() => expect(seen.ends).toEqual([{ reason: "exited", code: 3 }]));
    expect(seen.text).toBe("a long last line of the shell");
  });

  it.each([
    [404, "closed"],
    [403, "forbidden"],
  ] as const)("ends when the host answers %i", async (status, reason) => {
    const host = new Host();
    const { seen, open } = screen(host);
    const client = await open();
    host.status = status;
    await vi.waitFor(() => expect(seen.ends).toEqual([{ reason, code: null }]));
    host.status = null;
    const reads = host.reads;
    client.write("x");
    await tick();
    await tick();
    expect(host.typed).toEqual([]);
    expect(host.reads).toBe(reads);
  });

  it("reads no more while too much output waits for the screen", async () => {
    const host = new Host();
    const waiting = screen(host);
    const read = host.read;
    host.read = async (input) => {
      const answer = await read(input);
      return { ...answer, data: "x".repeat(200_000), from: input.after, next: input.after + 200_000 };
    };
    const lengths: number[] = [];
    const client = await openRemoteTerminal(
      { ...waiting.options, onData: (data) => lengths.push(data.length) },
      { cwd: null, cols: 80, rows: 24 },
    );
    clients.push(client);
    await vi.waitFor(() => expect(lengths.length).toBe(3));
    for (let turn = 0; turn < 10; turn += 1) await tick();
    expect(lengths.length).toBe(3);
    client.shown(200_000);
    await vi.waitFor(() => expect(lengths.length).toBe(4));
  });

  it("sends the last size and ends the terminal at the host", async () => {
    const host = new Host();
    const client = await screen(host).open();
    client.resize(90, 30);
    client.resize(100, 40);
    await vi.waitFor(() => expect(host.sizes.at(-1)).toBe("100x40"));
    host.cutAnswers = 1;
    await client.close();
    expect(host.closed).toContain("terminal-1");
  });

  it("ends the terminals of an earlier run", async () => {
    const host = new Host();
    host.keys.set("old", "terminal-old");
    await closeLeftRemoteTerminals(host);
    expect(host.closed).toEqual(["terminal-old"]);
  });
});

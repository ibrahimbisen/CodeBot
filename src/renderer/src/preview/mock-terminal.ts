import type { CodeBotDesktopApi, TerminalData, TerminalExit } from "@codebot/contracts/ipc";

const PROMPT = "\u001b[32mpreview\u001b[0m:\u001b[34m~/project\u001b[0m$ ";

export function createMockTerminal(): CodeBotDesktopApi["terminal"] {
  const dataListeners = new Set<(event: TerminalData) => void>();
  const exitListeners = new Set<(event: TerminalExit) => void>();
  const lines = new Map<string, string>();
  let next = 0;
  const send = (id: string, data: string) => {
    queueMicrotask(() => {
      for (const listener of [...dataListeners]) listener({ id, data });
    });
  };
  const end = (id: string) => {
    lines.delete(id);
    queueMicrotask(() => {
      for (const listener of [...exitListeners]) listener({ id, code: 0 });
    });
  };
  const answer = (id: string, line: string) => {
    const command = line.trim();
    if (command === "exit") {
      end(id);
      return;
    }
    const output = command === "" ? "" : command === "pwd" ? "~/project\r\n" : `${command}: preview shell\r\n`;
    send(id, `\r\n${output}${PROMPT}`);
  };
  return {
    open: async (input) => {
      next += 1;
      const id = `preview-terminal-${next}`;
      lines.set(id, "");
      send(id, `Preview terminal\r\n${PROMPT}`);
      return { id, shell: "zsh", cwd: input.cwd ?? "~" };
    },
    write: async ({ id, data }) => {
      const line = lines.get(id);
      if (line === undefined) return;
      let current = line;
      for (const char of data) {
        if (char === "\r") {
          answer(id, current);
          current = "";
        } else if (char === "\u007f") {
          if (current.length > 0) {
            current = current.slice(0, -1);
            send(id, "\b \b");
          }
        } else if (char >= " ") {
          current += char;
          send(id, char);
        }
      }
      if (lines.has(id)) lines.set(id, current);
    },
    shown: async () => undefined,
    resize: async () => undefined,
    kill: async ({ id }) => {
      if (lines.has(id)) end(id);
    },
    reset: async () => {
      lines.clear();
    },
    onData: (listener) => {
      dataListeners.add(listener);
      return () => dataListeners.delete(listener);
    },
    onExit: (listener) => {
      exitListeners.add(listener);
      return () => exitListeners.delete(listener);
    },
  };
}

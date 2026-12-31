// biome-ignore-all lint/nursery/noUnsafeTypeAssertion: a stub, only the calls that the panel makes exist.
import type { ExplorerChange, ExplorerFile } from "@codebot/contracts/ipc";
import { cleanup, fireEvent, render, screen } from "@solidjs/testing-library";
import { flush } from "solid-js";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { CodeEditorProps } from "./CodeEditor";
import { explorerDrafts } from "./explorer-drafts";
import type { ExplorerPort } from "./explorer-port";
import { FilePanel } from "./FilePanel";

vi.mock("./CodeEditor", () => ({
  CodeEditor: (props: CodeEditorProps) => (
    <textarea
      aria-label="Editor"
      value={props.value}
      onInput={(event) => props.onChange(event.currentTarget.value)}
      onKeyDown={() => props.onSave()}
    />
  ),
}));

const path = "/work/a.txt";
let disk: ExplorerFile;
let change: (event: ExplorerChange) => void;
const read = vi.fn<() => Promise<ExplorerFile>>();
const write = vi.fn(async () => ({ outcome: "saved", modifiedAt: 9, size: 9 }));

function fileOnDisk(content: string, modifiedAt: number): ExplorerFile {
  return {
    path,
    name: "a.txt",
    mimeType: "text/plain",
    kind: "text",
    size: content.length,
    modifiedAt,
    url: null,
    text: {
      content,
      encoding: "utf8",
      bom: false,
      lineEnding: "lf",
      mixedLineEndings: false,
      readOnly: false,
      truncated: false,
    },
  };
}

async function pass(): Promise<void> {
  for (let turn = 0; turn < 5; turn += 1) {
    await new Promise((resolve) => setTimeout(resolve, 0));
    flush();
  }
}

async function openPanel(): Promise<HTMLTextAreaElement> {
  const port = {
    roots: async () => ({ roots: [{ path: "/work", name: "work" }], separator: "/" }),
    list: async () => ({ path: "/work", entries: [], offset: 0, total: 0, more: false }),
    watch: async () => undefined,
    unwatch: async () => undefined,
    gitStatus: async () => Promise.reject(new Error("no git")),
    stat: async () => ({ ...disk, symlink: false }),
    read,
    write,
    onChanged: (listener: (event: ExplorerChange) => void) => {
      change = listener;
      return () => undefined;
    },
  } as unknown as ExplorerPort;
  render(() => (
    <FilePanel
      serverId="local"
      scope={{ agentId: "a1" }}
      port={port}
      path={path}
      name="a.txt"
      onOpenLink={() => undefined}
      draftKey="tab"
    />
  ));
  await pass();
  return screen.getByRole<HTMLTextAreaElement>("textbox", { name: "Editor" });
}

const diskChanged = () =>
  change({
    serverId: "local",
    scope: { agentId: "a1" },
    directories: [],
    files: [path],
    roots: false,
    git: false,
    overflow: false,
  });

beforeEach(() => {
  explorerDrafts.clear();
  disk = fileOnDisk("on disk", 1);
  read.mockReset();
  read.mockImplementation(async () => disk);
  write.mockClear();
});
afterEach(() => cleanup());

describe("a file tab with text that is not saved", () => {
  it("has the text again when it comes back", async () => {
    fireEvent.input(await openPanel(), { target: { value: "my text" } });
    await pass();
    cleanup();
    expect((await openPanel()).value).toBe("my text");
  });

  it("keeps text that was typed while a new version was read", async () => {
    const editor = await openPanel();
    let answer: (file: ExplorerFile) => void = () => undefined;
    read.mockImplementationOnce(
      () =>
        new Promise((resolve) => {
          answer = resolve;
        }),
    );
    disk = fileOnDisk("from the agent", 2);
    diskChanged();
    await pass();
    fireEvent.input(editor, { target: { value: "my text" } });
    await pass();
    answer(disk);
    await pass();
    expect(screen.getByRole<HTMLTextAreaElement>("textbox", { name: "Editor" }).value).toBe("my text");
    expect(screen.getByText(/changed/i)).toBeInTheDocument();
  });

  it("does not write after it closed", async () => {
    const editor = await openPanel();
    fireEvent.input(editor, { target: { value: "discarded" } });
    await pass();
    const keyDown = new KeyboardEvent("keydown", { key: "s", bubbles: true });
    cleanup();
    editor.dispatchEvent(keyDown);
    await pass();
    expect(write).not.toHaveBeenCalled();
  });
});

// biome-ignore-all lint/nursery/noUnsafeTypeAssertion: a stub, only the calls that the session makes exist.
import {
  EXPLORER_LIMITS,
  type ExplorerChange,
  type ExplorerDirectory,
  type ExplorerEntry,
  type ExplorerListInput,
} from "@codebot/contracts/ipc";
import { sourceText } from "@codebot/i18n/source";
import { flush } from "solid-js";
import { beforeEach, describe, expect, it, vi } from "vitest";
import type { ExplorerPort } from "./explorer-port";
import { acquireExplorerSession, type ExplorerSession } from "./explorer-session";

const scope = { agentId: "a1" };
const entry = (name: string): ExplorerEntry => ({
  name,
  path: `/work/${name}`,
  kind: "file",
  size: 1,
  modifiedAt: 1,
  symlink: false,
});
const page = (names: string[], more = false): ExplorerDirectory => ({
  path: "/work",
  entries: names.map(entry),
  offset: 0,
  total: names.length,
  more,
});

function later<T>() {
  let resolve: (value: T) => void = () => undefined;
  const promise = new Promise<T>((done) => {
    resolve = done;
  });
  return { promise, resolve };
}

async function pass(): Promise<void> {
  for (let turn = 0; turn < 5; turn += 1) {
    await new Promise((resolve) => setTimeout(resolve, 0));
    flush();
  }
}

const list = vi.fn<(input: ExplorerListInput) => Promise<ExplorerDirectory>>();
let change: (event: ExplorerChange) => void;
let session: ExplorerSession;

const folderChanged = () =>
  change({
    serverId: "local",
    scope,
    directories: ["/work"],
    files: [],
    roots: false,
    git: false,
    overflow: false,
  });
const names = () => session.state.directories["/work"]?.entries.map((item) => item.name);

beforeEach(() => {
  window.localStorage.clear();
  list.mockReset();
  const port = {
    roots: async () => ({ roots: [{ path: "/work", name: "work" }], separator: "/" }),
    list,
    watch: async () => undefined,
    unwatch: async () => undefined,
    gitStatus: async () => Promise.reject(new Error("no git")),
    onChanged: (listener: (event: ExplorerChange) => void) => {
      change = listener;
      return () => undefined;
    },
  } as unknown as ExplorerPort;
  const acquired = acquireExplorerSession("local", scope, port);
  session = acquired.session;
  return acquired.release;
});

describe("the files of a project", () => {
  it("stay on the screen when a read in the background fails", async () => {
    list.mockResolvedValueOnce(page(["a.txt"]));
    session.start();
    await pass();
    list.mockRejectedValueOnce(new Error("The connection was lost."));
    folderChanged();
    await pass();
    expect(names()).toEqual(["a.txt"]);
    expect(session.state.expanded["/work"]).toBe(true);
    expect(session.state.directories["/work"]?.error).toBeNull();
  });

  it("go away when the folder is gone", async () => {
    list.mockResolvedValueOnce(page(["a.txt"]));
    session.start();
    await pass();
    list.mockRejectedValueOnce(new Error(sourceText("error.explorer.notFound")));
    folderChanged();
    await pass();
    expect(session.state.directories["/work"]).toBeUndefined();
  });

  it("are read again after a change that came during the read", async () => {
    const first = later<ExplorerDirectory>();
    list.mockReturnValueOnce(first.promise);
    list.mockResolvedValueOnce(page(["a.txt", "b.txt"]));
    session.start();
    await pass();
    folderChanged();
    first.resolve(page(["a.txt"]));
    await pass();
    expect(list).toHaveBeenCalledTimes(2);
    expect(names()).toEqual(["a.txt", "b.txt"]);
  });

  it("show the next page once when it is asked for twice", async () => {
    const known = Array.from({ length: EXPLORER_LIMITS.directoryPage }, (_, index) => `${index}.txt`);
    list.mockResolvedValueOnce(page(known, true));
    session.start();
    await pass();
    expect(session.state.directories["/work"]?.more).toBe(true);
    const next = later<ExplorerDirectory>();
    list.mockReturnValue(next.promise);
    void session.loadMore("/work");
    void session.loadMore("/work");
    next.resolve(page(["z.txt"]));
    await pass();
    expect(list).toHaveBeenCalledTimes(2);
    expect(names()).toEqual([...known, "z.txt"]);
  });
});

import { type DynamicRecord, isDynamicRecord } from "@codebot/contracts/runtime-values";
import { fireEvent, render, screen } from "@solidjs/testing-library";
import { createSignal } from "solid-js";
import { afterEach, describe, expect, it, vi } from "vitest";
import { VelmPageView } from "./VelmPageView";
import type { VelmClock } from "./velm-embed-protocol";
import type { VelmGpuSupport, VelmHost, VelmHostFile, VelmHostStatus, VelmLiveConnection, VelmPort } from "./velm-port";
import { listenToVelmHost, requestVelmBoard, takeVelmBoardRequest } from "./velm-requests";
import { createVelmSession, type VelmSession } from "./velm-session";
import {
  changeVelmSetting,
  velmSettingPending,
  velmSettings,
  velmSettingsPhase,
  velmSettingValue,
} from "./velm-settings";

const API = "http://127.0.0.1:41234";

function keyFor(generation: number): string {
  return `key${generation}`.padEnd(64, "0");
}

interface FakeVelmOptions {
  readonly stage?: boolean;
  readonly gpu?: VelmGpuSupport;
  readonly connect?: () => Promise<VelmLiveConnection>;
  readonly pending?: string | null;
  readonly saveFile?: ((file: VelmHostFile) => Promise<boolean>) | null;
}

function fakeVelm(options: FakeVelmOptions = {}) {
  let generation = 1;
  let status: VelmHostStatus = { state: "running", generation };
  const statusListeners = new Set<(status: VelmHostStatus) => void>();
  const openListeners = new Set<(id: string) => void>();
  const flushListeners = new Set<(id: number) => void>();
  const connect = vi.fn(
    options.connect ??
      (async (): Promise<VelmLiveConnection> => ({ apiBase: API, token: keyFor(generation), generation })),
  );
  const restart = vi.fn(async (): Promise<VelmHostStatus> => {
    generation += 1;
    setStatus({ state: "running", generation });
    return status;
  });
  const flushDone = vi.fn(async () => undefined);
  const openUrl = vi.fn(async () => undefined);
  const readStage = vi.fn(async () => options.stage ?? true);
  const probeGpu = vi.fn(async (): Promise<VelmGpuSupport> => options.gpu ?? "yes");
  const saveFile = vi.fn(options.saveFile ?? (async (_file: VelmHostFile) => true));
  let pending = options.pending ?? null;
  const host: VelmHost = {
    status: async () => status,
    connect,
    restart,
    onStatus: (listener) => {
      statusListeners.add(listener);
      return () => {
        statusListeners.delete(listener);
      };
    },
    openBoard: async (id) => ({ id, title: id }),
    newBoard: async (title) => ({ id: "new-board", title: title ?? "Untitled board" }),
    onOpenRequest: (listener) => {
      openListeners.add(listener);
      return () => {
        openListeners.delete(listener);
      };
    },
    takePendingOpen: async () => {
      const id = pending;
      pending = null;
      return id;
    },
    onFlushRequest: (listener) => {
      flushListeners.add(listener);
      return () => {
        flushListeners.delete(listener);
      };
    },
    flushDone,
    ...(options.saveFile === null ? {} : { saveFile }),
  };
  const setStatus = (next: VelmHostStatus) => {
    status = next;
    for (const listener of statusListeners) listener(next);
  };
  return {
    host,
    port: { host, openUrl, readStage, probeGpu } satisfies VelmPort,
    saveFile,
    connect,
    restart,
    flushDone,
    openUrl,
    probeGpu,
    setStatus,
    restartVelmd: (next: number) => {
      generation = next;
      setStatus({ state: "running", generation: next });
    },
    askToOpen: (id: string) => {
      for (const listener of openListeners) listener(id);
    },
    askToFlush: (id: number) => {
      for (const listener of flushListeners) listener(id);
    },
  };
}

function Harness(props: {
  port: VelmPort;
  shown?: () => boolean;
  clock?: () => VelmClock | null;
  locale?: () => string | null;
  openSettings?: () => void;
  onSession?: (session: VelmSession) => void;
}) {
  const session = createVelmSession(props.port, props.shown ?? (() => true), {
    ...(props.clock ? { clock: props.clock } : {}),
    ...(props.locale ? { locale: props.locale } : {}),
    ...(props.openSettings ? { openSettings: props.openSettings } : {}),
  });
  props.onSession?.(session);
  return (
    <VelmPageView
      view={session.view()}
      frame="window"
      onBack={() => undefined}
      onRetry={session.retry}
      onReload={session.reload}
      onFrame={session.attachFrame}
      onFrameLoad={session.frameLoaded}
      onEndPresentation={session.endPresentation}
    />
  );
}

async function velmFrame() {
  const frame = await screen.findByTitle("Velm boards");
  if (!(frame instanceof HTMLIFrameElement)) throw new Error("The Velm frame is not an iframe.");
  const child = frame.contentWindow;
  if (!child) throw new Error("The Velm frame has no window.");
  const received: unknown[] = [];
  child.addEventListener("message", (event) => {
    received.push(event.data);
  });
  const say = (data: DynamicRecord) => {
    window.dispatchEvent(
      new MessageEvent("message", { data: { protocol: 1, ...data }, origin: window.location.origin, source: child }),
    );
  };
  const answer = (type: string, reply: (data: DynamicRecord) => DynamicRecord) => {
    child.addEventListener("message", (event: MessageEvent<unknown>) => {
      const data = event.data;
      if (isDynamicRecord(data) && data.type === type) say(reply(data));
    });
  };
  const sent = (type: string) =>
    received.filter((message): message is DynamicRecord => isDynamicRecord(message) && message.type === type);
  return { frame, received, say, answer, sent };
}

async function started() {
  const child = await velmFrame();
  child.say({ type: "velm:hello", page: "library", board: null });
  await vi.waitFor(() => expect(child.sent("velm:init")).toHaveLength(1));
  child.say({ type: "velm:ready", page: "library" });
  await vi.waitFor(() => expect(screen.queryByText("Starting Velm")).toBeNull());
  return child;
}

afterEach(() => {
  takeVelmBoardRequest();
  delete document.documentElement.dataset.codebotColorScheme;
  document.documentElement.removeAttribute("style");
});

describe("the Velm page", () => {
  it("starts Velm and gives it the key by message, never in the address", async () => {
    const velm = fakeVelm();
    requestVelmBoard("first-board");
    render(() => <Harness port={velm.port} />);

    expect(screen.getByText("Starting Velm")).toBeInTheDocument();
    const child = await velmFrame();
    expect(new URL(child.frame.src).pathname).toBe("/velm/boards.html");
    expect(new URL(child.frame.src).search).toBe("?embed=1&board=first-board");
    expect(child.frame).toHaveAttribute("inert");

    child.say({ type: "velm:hello", page: "library", board: null });
    await vi.waitFor(() =>
      expect(child.sent("velm:init")).toEqual([expect.objectContaining({ token: keyFor(1), apiBase: API })]),
    );
    child.say({ type: "velm:ready", page: "library" });

    await vi.waitFor(() => expect(screen.queryByText("Starting Velm")).toBeNull());
    expect(child.frame).not.toHaveAttribute("inert");
    expect(screen.getByRole("button", { name: "Reload Velm" })).toBeInTheDocument();
  });

  it("opens a board that the app asks for while Velm runs", async () => {
    const velm = fakeVelm();
    render(() => <Harness port={velm.port} />);
    const child = await started();

    requestVelmBoard("second-board");

    await vi.waitFor(() =>
      expect(child.sent("velm:open-board")).toEqual([expect.objectContaining({ id: "second-board" })]),
    );
  });

  it("keeps the board in view while velmd starts again, then gives it the new key", async () => {
    const velm = fakeVelm();
    render(() => <Harness port={velm.port} />);
    const child = await started();

    velm.setStatus({ state: "starting" });
    expect(await screen.findByText("Connecting again")).toBeInTheDocument();
    expect(child.frame).not.toHaveAttribute("inert");
    expect(screen.queryByRole("alert")).toBeNull();

    velm.restartVelmd(2);

    await vi.waitFor(() => expect(child.sent("velm:init")).toHaveLength(2));
    expect(child.sent("velm:init")[1]).toMatchObject({ token: keyFor(2), apiBase: API });
    expect(velm.connect).toHaveBeenCalledTimes(2);
    expect(screen.queryByText("Starting Velm")).toBeNull();
  });

  it("tells Velm when its page is hidden and shown", async () => {
    const velm = fakeVelm();
    const [shown, setShown] = createSignal(true);
    render(() => <Harness port={velm.port} shown={shown} />);
    const child = await started();

    setShown(false);
    await vi.waitFor(() =>
      expect(child.sent("velm:visibility")).toEqual([expect.objectContaining({ visible: false })]),
    );
    setShown(true);
    await vi.waitFor(() => expect(child.sent("velm:visibility")).toHaveLength(2));
    expect(child.sent("velm:visibility")[1]).toMatchObject({ visible: true });
  });

  it("tells a Velm page started in the background that it is hidden, so it draws nothing until shown", async () => {
    const velm = fakeVelm();
    const [shown, setShown] = createSignal(false);
    render(() => <Harness port={velm.port} shown={shown} openSettings={() => undefined} />);
    const child = await started();
    await vi.waitFor(() =>
      expect(child.sent("velm:visibility")).toEqual([expect.objectContaining({ visible: false })]),
    );

    velm.restartVelmd(2);
    await vi.waitFor(() => expect(child.sent("velm:init")).toHaveLength(2));
    child.say({ type: "velm:ready", page: "library" });
    await vi.waitFor(() => expect(child.sent("velm:visibility")).toHaveLength(2));
    expect(child.sent("velm:visibility")[1]).toMatchObject({ visible: false });

    setShown(true);
    await vi.waitFor(() => expect(child.sent("velm:visibility")).toHaveLength(3));
    expect(child.sent("velm:visibility")[2]).toMatchObject({ visible: true });
  });

  it("follows the app's theme: light and dark, background, raised surface and accent", async () => {
    const root = document.documentElement;
    root.style.setProperty("--codebot-bg-canvas", "#1a1a1a");
    root.style.setProperty("--codebot-bg-surface-raised", "#242424");
    root.style.setProperty("--codebot-accent", "#007cf7");
    const velm = fakeVelm();
    render(() => <Harness port={velm.port} />);
    const child = await started();
    expect(child.sent("velm:init")[0]).toMatchObject({
      theme: "dark",
      colors: { canvas: "#1a1a1a", raised: "#242424", accent: "#007cf7" },
    });

    root.dataset.codebotColorScheme = "light";
    root.style.setProperty("--codebot-bg-canvas", "#f5f5f6");
    root.style.setProperty("--codebot-bg-surface-raised", "#ffffff");

    await vi.waitFor(() =>
      expect(child.sent("velm:set-theme").at(-1)).toMatchObject({
        theme: "light",
        colors: { canvas: "#f5f5f6", raised: "#ffffff", accent: "#007cf7" },
      }),
    );
  });

  it("tells Velm the app's 12- or 24-hour clock at start and when it changes", async () => {
    const [clock, setClock] = createSignal<VelmClock | null>("24");
    const velm = fakeVelm();
    render(() => <Harness port={velm.port} clock={clock} />);
    const child = await started();
    expect(child.sent("velm:init")[0]).toMatchObject({ clock: "24" });
    expect(child.sent("velm:set-theme")).toEqual([]);

    setClock("12");
    await vi.waitFor(() => expect(child.sent("velm:set-theme")).toEqual([expect.objectContaining({ clock: "12" })]));

    document.documentElement.dataset.codebotColorScheme = "light";
    await vi.waitFor(() => expect(child.sent("velm:set-theme")).toHaveLength(2));
    expect(child.sent("velm:set-theme")[1]).toMatchObject({ theme: "light", clock: "12" });

    setClock(null);
    await vi.waitFor(() => expect(child.sent("velm:set-theme")).toHaveLength(3));
    expect(child.sent("velm:set-theme")[2]).not.toHaveProperty("clock");
  });

  it("tells Velm the app's own language, resends it on a change, and leaves it out to follow the system", async () => {
    const [locale, setLocale] = createSignal<string | null>(null);
    const velm = fakeVelm();
    render(() => <Harness port={velm.port} locale={locale} />);
    const child = await started();
    expect(child.sent("velm:init")[0]).not.toHaveProperty("locale");

    setLocale("ja-JP");
    await vi.waitFor(() =>
      expect(child.sent("velm:set-theme")).toEqual([expect.objectContaining({ locale: "ja-JP" })]),
    );

    document.documentElement.dataset.codebotColorScheme = "light";
    await vi.waitFor(() => expect(child.sent("velm:set-theme")).toHaveLength(2));
    expect(child.sent("velm:set-theme")[1]).toMatchObject({ theme: "light", locale: "ja-JP" });

    velm.restartVelmd(2);
    await vi.waitFor(() => expect(child.sent("velm:init")).toHaveLength(2));
    expect(child.sent("velm:init")[1]).toMatchObject({ token: keyFor(2), locale: "ja-JP" });

    setLocale(null);
    await vi.waitFor(() => expect(child.sent("velm:set-theme")).toHaveLength(3));
    expect(child.sent("velm:set-theme")[2]).not.toHaveProperty("locale");
  });

  it("removes its error cover when Velm reports that it recovered", async () => {
    const velm = fakeVelm();
    render(() => <Harness port={velm.port} />);
    const child = await started();
    child.say({ type: "velm:error", code: "internal", message: "Velm's server answered 500.", fatal: true });
    expect(await screen.findByText("The board view stopped because of an error.")).toBeInTheDocument();

    child.say({ type: "velm:ready", page: "library" });

    await vi.waitFor(() => expect(screen.queryByRole("alert")).toBeNull());
    expect(child.frame).not.toHaveAttribute("inert");
  });

  it("connects once more when the key is refused, then shows the problem and reloads", async () => {
    const velm = fakeVelm();
    render(() => <Harness port={velm.port} />);
    const child = await started();
    child.answer("velm:flush", (data) => ({ type: "velm:flushed", id: data.id, unsaved: true }));

    child.say({ type: "velm:error", code: "unauthorized", message: "401", fatal: true });
    await vi.waitFor(() => expect(child.sent("velm:init")).toHaveLength(2));
    child.say({ type: "velm:error", code: "unauthorized", message: "401", fatal: true });

    expect(
      await screen.findByText("Velm did not accept the connection key. Reload Velm to connect again."),
    ).toBeInTheDocument();
    expect(child.frame).toHaveAttribute("inert");

    fireEvent.click(screen.getByRole("button", { name: "Reload Velm" }));

    await vi.waitFor(() => expect(velm.connect).toHaveBeenCalledTimes(3));
    expect(child.sent("velm:flush")).toHaveLength(1);
    const next = await velmFrame();
    expect(next.frame).not.toBe(child.frame);
    expect(screen.queryByText("Velm stopped working")).toBeNull();
  });

  it("lets a page that shows an error push its edits before it reloads", async () => {
    const velm = fakeVelm();
    render(() => <Harness port={velm.port} />);
    const child = await started();
    child.answer("velm:flush", (data) => ({ type: "velm:flushed", id: data.id, unsaved: false }));
    child.say({ type: "velm:error", code: "internal", message: "Velm's server answered 500.", fatal: true });
    expect(await screen.findByText("The board view stopped because of an error.")).toBeInTheDocument();

    fireEvent.click(screen.getByRole("button", { name: "Reload Velm" }));

    await vi.waitFor(() => expect(child.sent("velm:flush")).toHaveLength(1));
    await vi.waitFor(() => expect(screen.getByTitle("Velm boards")).not.toBe(child.frame));
  });

  it("asks Velm to connect again when it could not reach velmd at start", async () => {
    const velm = fakeVelm();
    render(() => <Harness port={velm.port} />);
    const child = await velmFrame();
    child.say({ type: "velm:hello", page: "library", board: null });
    await vi.waitFor(() => expect(child.sent("velm:init")).toHaveLength(1));

    child.say({ type: "velm:error", code: "api-unreachable", message: "Velm's server is not answering.", fatal: true });

    await vi.waitFor(() => expect(child.sent("velm:init")).toHaveLength(2));
    expect(screen.getByText("Starting Velm")).toBeInTheDocument();
    child.say({ type: "velm:ready", page: "library" });
    await vi.waitFor(() => expect(child.frame).not.toHaveAttribute("inert"));
    expect(screen.queryByRole("alert")).toBeNull();
  });

  it("starts a new page with the same board when the user reloads a page that did not start", async () => {
    const velm = fakeVelm();
    requestVelmBoard("plan");
    render(() => <Harness port={velm.port} />);
    const child = await velmFrame();
    child.say({ type: "velm:hello", page: "library", board: null });
    child.say({ type: "velm:error", code: "init-timeout", message: "The host app never answered.", fatal: true });

    expect(
      await screen.findByText("The board view did not get its connection details in time. Reload Velm to try again."),
    ).toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: "Reload Velm" }));

    await vi.waitFor(() => expect(screen.getByTitle("Velm boards")).not.toBe(child.frame));
    expect(new URL(screen.getByTitle("Velm boards").getAttribute("src") ?? "").searchParams.get("board")).toBe("plan");
  });

  it("refuses a Velm page that speaks another protocol version", async () => {
    const velm = fakeVelm();
    render(() => <Harness port={velm.port} />);
    const child = await velmFrame();

    child.say({ type: "velm:hello", protocol: 2, page: "library", board: null });

    expect(await screen.findByText("Velm is not available")).toBeInTheDocument();
    expect(screen.queryByTitle("Velm boards")).toBeNull();
    expect(child.sent("velm:init")).toEqual([]);
  });

  it("leaves errors of one board tab to Velm", async () => {
    const velm = fakeVelm();
    render(() => <Harness port={velm.port} />);
    const child = await started();

    child.say({ type: "velm:error", code: "board-missing", message: "No such board", fatal: false });
    child.say({ type: "velm:error", code: "no-webgpu", message: "No WebGPU in this tab", fatal: false });
    child.say({ type: "velm:ready", page: "library" });

    await vi.waitFor(() => expect(child.frame).not.toHaveAttribute("inert"));
    expect(screen.queryByRole("alert")).toBeNull();
  });

  it("shows a stopped service and starts it again", async () => {
    const connect = vi
      .fn<() => Promise<VelmLiveConnection>>()
      .mockRejectedValueOnce(new Error("velmd was not found"))
      .mockResolvedValue({ apiBase: API, token: keyFor(2), generation: 2 });
    const velm = fakeVelm({ connect });
    render(() => <Harness port={velm.port} />);

    expect(await screen.findByText("Velm stopped")).toBeInTheDocument();
    expect(screen.getByText("velmd was not found")).toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: "Try again" }));

    await vi.waitFor(() => expect(velm.restart).toHaveBeenCalledTimes(1));
    await velmFrame();
    expect(connect).toHaveBeenCalledTimes(2);
  });

  it("covers a running board when velmd stops and starts it again", async () => {
    const velm = fakeVelm();
    render(() => <Harness port={velm.port} />);
    const child = await started();

    velm.setStatus({ state: "failed", message: "velmd exited" });

    expect(await screen.findByText("velmd exited")).toBeInTheDocument();
    expect(child.frame).toHaveAttribute("inert");
    fireEvent.click(screen.getByRole("button", { name: "Try again" }));

    await vi.waitFor(() => expect(child.sent("velm:init").at(-1)).toMatchObject({ token: keyFor(2) }));
    expect(velm.restart).toHaveBeenCalledTimes(1);
    await vi.waitFor(() => expect(child.frame).not.toHaveAttribute("inert"));
  });

  it("explains a missing WebGPU and checks again on request", async () => {
    const velm = fakeVelm({ gpu: "no" });
    render(() => <Harness port={velm.port} />);

    expect(await screen.findByText("Velm needs WebGPU")).toBeInTheDocument();
    expect(screen.queryByTitle("Velm boards")).toBeNull();
    expect(velm.connect).not.toHaveBeenCalled();

    fireEvent.click(screen.getByRole("button", { name: "Try again" }));
    await vi.waitFor(() => expect(velm.probeGpu).toHaveBeenCalledTimes(2));
  });

  it("explains an app build without the Velm files", async () => {
    const velm = fakeVelm({ stage: false });
    render(() => <Harness port={velm.port} />);

    expect(await screen.findByText("Velm is not available")).toBeInTheDocument();
    expect(velm.connect).not.toHaveBeenCalled();
  });

  it("opens links from a board in the system browser", async () => {
    const velm = fakeVelm();
    render(() => <Harness port={velm.port} />);
    const child = await started();

    child.say({ type: "velm:open-link", url: "https://example.com/source" });

    await vi.waitFor(() => expect(velm.openUrl).toHaveBeenCalledWith("https://example.com/source"));
  });

  it("lets a presentation fill the window, and ends it on Escape and when the page is hidden", async () => {
    const velm = fakeVelm();
    const [shown, setShown] = createSignal(true);
    render(() => <Harness port={velm.port} shown={shown} />);
    const child = await started();
    const page = screen.getByRole("region", { name: "Velm" });
    const present = async () => {
      child.say({ type: "velm:presentation", active: true, board: "b1" });
      await vi.waitFor(() => expect(page).toHaveAttribute("data-presenting"));
    };

    fireEvent.keyDown(window, { key: "Escape" });
    await present();
    child.say({ type: "velm:presentation", active: false, board: "b1" });
    await vi.waitFor(() => expect(page).not.toHaveAttribute("data-presenting"));
    expect(child.sent("velm:end-presentation")).toEqual([]);

    await present();
    fireEvent.keyDown(window, { key: "Escape" });
    await vi.waitFor(() =>
      expect(child.sent("velm:end-presentation")).toEqual([{ type: "velm:end-presentation", protocol: 1 }]),
    );
    expect(page).not.toHaveAttribute("data-presenting");

    await present();
    setShown(false);
    await vi.waitFor(() => expect(child.sent("velm:visibility")).toHaveLength(1));
    expect(page).not.toHaveAttribute("data-presenting");
    const order = child.received.flatMap((message) =>
      isDynamicRecord(message) && message.type !== "velm:init" ? [message.type] : [],
    );
    expect(order).toEqual(["velm:end-presentation", "velm:end-presentation", "velm:visibility"]);

    child.say({ type: "velm:presentation", active: true, board: "b1" });
    await vi.waitFor(() => expect(child.sent("velm:end-presentation")).toHaveLength(3));
    expect(page).not.toHaveAttribute("data-presenting");
  });
});

describe("Velm requests from the rest of the app", () => {
  it("lets the page push its edits before velmd stops", async () => {
    const velm = fakeVelm();
    const stop = listenToVelmHost(velm.host, () => undefined);
    render(() => <Harness port={velm.port} />);
    const child = await started();
    child.answer("velm:flush", (data) => ({ type: "velm:flushed", id: data.id, unsaved: false }));

    velm.askToFlush(7);

    await vi.waitFor(() => expect(velm.flushDone).toHaveBeenCalledWith(7, false));
    stop();
  });

  it("asks a page that shows an error to push its edits before velmd stops", async () => {
    const velm = fakeVelm();
    const stop = listenToVelmHost(velm.host, () => undefined);
    render(() => <Harness port={velm.port} />);
    const child = await started();
    child.answer("velm:flush", (data) => ({ type: "velm:flushed", id: data.id, unsaved: true }));
    child.say({ type: "velm:error", code: "internal", message: "Velm's server answered 500.", fatal: true });
    await screen.findByText("The board view stopped because of an error.");

    velm.askToFlush(9);

    await vi.waitFor(() => expect(velm.flushDone).toHaveBeenCalledWith(9, true));
    stop();
  });

  it("answers a flush at once when no Velm page is open", async () => {
    const velm = fakeVelm();
    const stop = listenToVelmHost(velm.host, () => undefined);

    velm.askToFlush(8);

    await vi.waitFor(() => expect(velm.flushDone).toHaveBeenCalledWith(8, false));
    stop();
  });

  it("passes on the boards that other parts of the app ask for", async () => {
    const velm = fakeVelm({ pending: "waiting-board" });
    const open = vi.fn();
    const stop = listenToVelmHost(velm.host, open);
    await vi.waitFor(() => expect(open).toHaveBeenCalledWith("waiting-board"));

    velm.askToOpen("chat-board");
    expect(open).toHaveBeenLastCalledWith("chat-board");

    stop();
    velm.askToOpen("late-board");
    expect(open).not.toHaveBeenCalledWith("late-board");
  });

  it("saves each of the five export formats through the app, and tells Velm what became of each", async () => {
    const velm = fakeVelm({ saveFile: async (file) => file.name !== "Plan.velm" });
    render(() => <Harness port={velm.port} />);
    const child = await started();
    expect(child.sent("velm:init")[0]).toMatchObject({ files: "host" });
    const files = [
      { name: "Plan.png", mime: "image/png", bytes: [0x89, 0x50, 0x4e, 0x47] },
      { name: "Plan.pdf", mime: "application/pdf", bytes: [0x25, 0x50, 0x44, 0x46] },
      { name: "Plan.svg", mime: "image/svg+xml", bytes: [0x3c, 0x73, 0x76, 0x67] },
      { name: "Plan.csv", mime: "text/csv;charset=utf-8", bytes: [0xef, 0xbb, 0xbf, 0x61] },
      { name: "Plan.velm", mime: "application/octet-stream", bytes: [0, 1, 2, 255] },
    ];
    for (const [index, file] of files.entries()) {
      child.say({ type: "velm:save-file", id: `file-${index}`, ...file, bytes: Uint8Array.from(file.bytes).buffer });
    }

    await vi.waitFor(() => expect(child.sent("velm:file-saved")).toHaveLength(5));
    expect(
      velm.saveFile.mock.calls.map(([file]) => ({ name: file.name, mime: file.mime, bytes: [...file.bytes] })),
    ).toEqual(files.map((file) => ({ ...file, mime: file.mime.split(";")[0] })));
    expect(child.sent("velm:file-saved")).toEqual(
      files.map((file, index) => ({
        type: "velm:file-saved",
        protocol: 1,
        id: `file-${index}`,
        saved: file.name !== "Plan.velm",
      })),
    );
  });

  it("tells Velm why a save failed, in the app's words, and nothing more on a cancel", async () => {
    const answers: (() => Promise<boolean>)[] = [
      () =>
        Promise.reject(
          new Error(
            "Error invoking remote method 'velm:save-file': Error: EACCES: permission denied, open '/Locked/.Plan.pdf.1a2b.part'",
          ),
        ),
      () =>
        Promise.reject(
          new Error(
            "Error invoking remote method 'velm:save-file': Error: EACCES: permission denied, open '/Locked/.velm-export-4242-0.part'",
          ),
        ),
      () =>
        Promise.reject(
          new Error(
            "Error invoking remote method 'velm:save-file': Error: Velm is off. Set CODEBOT_VELM=1 to turn it on.",
          ),
        ),
      () => Promise.reject("Permission denied (os error 13)"),
      () => Promise.reject(new Error("ENOSPC: no space left on device, write")),
      () => Promise.reject(new Error("EROFS: read-only file system, open '/Volumes/Disk/.velm-export-1-0.part'")),
      () => Promise.reject(new Error("ENOENT: no such file or directory, open '/Gone/.Plan.pdf.1a2b.part'")),
      () => Promise.reject(new Error("EISDIR: illegal operation on a directory, rename '/a.part' -> '/Plan.pdf'")),
      () => Promise.reject(new TypeError("x is undefined")),
      async () => false,
    ];
    const velm = fakeVelm({ saveFile: () => answers.shift()?.() ?? Promise.resolve(true) });
    render(() => <Harness port={velm.port} />);
    const child = await started();

    for (const id of ["electron", "tauri", "shell", "raw", "full", "read-only", "gone", "folder", "bug", "cancel"]) {
      child.say({ type: "velm:save-file", id, name: "Plan.pdf", mime: "application/pdf", bytes: new ArrayBuffer(8) });
    }
    child.say({ type: "velm:save-file", id: "unreadable", name: "Plan.pdf", mime: "application/pdf", bytes: [1, 2] });

    await vi.waitFor(() => expect(child.sent("velm:file-saved")).toHaveLength(11));
    const answer = (id: string) => child.sent("velm:file-saved").find((message) => message.id === id);
    expect(answer("electron")).toEqual({
      type: "velm:file-saved",
      protocol: 1,
      id: "electron",
      saved: false,
      error: "permission denied: CodeBot may not write to that folder",
    });
    expect(answer("tauri")).toEqual({ ...answer("electron"), id: "tauri" });
    expect(answer("shell")).toMatchObject({ saved: false, error: "Velm is off. Set CODEBOT_VELM=1 to turn it on." });
    expect(answer("raw")).toMatchObject({ saved: false, error: "Permission denied (os error 13)" });
    expect(answer("full")).toMatchObject({ saved: false, error: "the disk is full" });
    expect(answer("read-only")).toMatchObject({ saved: false, error: "that folder is read-only" });
    expect(answer("gone")).toMatchObject({ saved: false, error: "that folder no longer exists" });
    expect(answer("folder")).toMatchObject({ saved: false, error: "the file could not be written" });
    expect(answer("bug")).toMatchObject({ saved: false, error: "the file could not be written" });
    expect(answer("cancel")).toEqual({ type: "velm:file-saved", protocol: 1, id: "cancel", saved: false });
    expect(answer("unreadable")).toMatchObject({
      saved: false,
      error: "CodeBot could not read the file",
    });
    expect(velm.saveFile).toHaveBeenCalledTimes(10);
  });

  it("saves one file at a time", async () => {
    const finish: ((saved: boolean) => void)[] = [];
    const velm = fakeVelm({ saveFile: () => new Promise<boolean>((resolve) => finish.push(resolve)) });
    render(() => <Harness port={velm.port} />);
    const child = await started();
    for (const id of ["a", "b"]) {
      child.say({ type: "velm:save-file", id, name: `${id}.svg`, mime: "image/svg+xml", bytes: new ArrayBuffer(1) });
    }
    await vi.waitFor(() => expect(velm.saveFile).toHaveBeenCalledTimes(1));
    finish[0]?.(true);
    await vi.waitFor(() => expect(velm.saveFile).toHaveBeenCalledTimes(2));
    finish[1]?.(false);
    await vi.waitFor(() =>
      expect(child.sent("velm:file-saved").map((m) => [m.id, m.saved])).toEqual([
        ["a", true],
        ["b", false],
      ]),
    );
  });

  it("lets Velm download files itself when the app cannot save them", async () => {
    const velm = fakeVelm({ saveFile: null });
    render(() => <Harness port={velm.port} />);
    const child = await started();
    expect(child.sent("velm:init")[0]).not.toHaveProperty("files");
    child.say({ type: "velm:save-file", id: "f", name: "x.png", mime: "image/png", bytes: new ArrayBuffer(1) });
    await vi.waitFor(() =>
      expect(child.sent("velm:file-saved")).toEqual([{ type: "velm:file-saved", protocol: 1, id: "f", saved: false }]),
    );
  });
});

describe("Velm's settings in the app's settings page", () => {
  const offer = (values: DynamicRecord, extra: DynamicRecord = {}) => ({
    type: "velm:settings",
    schema: [
      {
        key: "align_objects",
        type: "boolean",
        section: "Board",
        label: "Align objects",
        description: "Guides.",
        default: true,
      },
      {
        key: "snap_to_grid",
        type: "boolean",
        section: "Board",
        label: "Snap to grid",
        description: "Grid.",
        default: false,
      },
    ],
    values,
    revision: "r1",
    ...extra,
  });

  it("says in init that the app shows the settings, and passes them on and back", async () => {
    const openSettings = vi.fn();
    const velm = fakeVelm();
    render(() => <Harness port={velm.port} openSettings={openSettings} />);
    const child = await started();
    expect(child.sent("velm:init")[0]).toMatchObject({ settings: "host" });
    await vi.waitFor(() => expect(velmSettingsPhase()).toBe("ready"));

    child.say(offer({ align_objects: true, snap_to_grid: false }));
    await vi.waitFor(() =>
      expect(velmSettings()?.rows.map((row) => row.key)).toEqual(["align_objects", "snap_to_grid"]),
    );
    expect(velmSettingValue("snap_to_grid")).toBe(false);

    expect(changeVelmSetting("snap_to_grid", true)).toBe(true);
    await vi.waitFor(() =>
      expect(child.sent("velm:set-setting")).toEqual([
        { type: "velm:set-setting", protocol: 1, key: "snap_to_grid", value: true },
      ]),
    );
    expect(velmSettingValue("snap_to_grid")).toBe(true);
    expect(velmSettingPending("snap_to_grid")).toBe(true);

    child.say(offer({ align_objects: true, snap_to_grid: false }, { error: "The server refused that (403)." }));
    await vi.waitFor(() => expect(velmSettings()?.error).toBe("The server refused that (403)."));
    expect(velmSettingPending("snap_to_grid")).toBe(false);
    expect(velmSettingValue("snap_to_grid")).toBe(false);

    child.say({ type: "velm:open-settings", section: "velm" });
    await vi.waitFor(() => expect(openSettings).toHaveBeenCalledTimes(1));
  });

  it("leaves the settings to Velm when the app cannot open its settings page", async () => {
    const velm = fakeVelm();
    render(() => <Harness port={velm.port} />);
    const child = await started();
    expect(child.sent("velm:init")[0]).not.toHaveProperty("settings");
    child.say(offer({ snap_to_grid: true }));
    expect(changeVelmSetting("snap_to_grid", false)).toBe(false);
    expect(child.sent("velm:set-setting")).toEqual([]);
  });

  it("runs a command from the app's menu only while the page is live", async () => {
    let session: VelmSession | undefined;
    const velm = fakeVelm();
    render(() => (
      <Harness
        port={velm.port}
        onSession={(value) => {
          session = value;
        }}
      />
    ));
    session?.runCommand("CommandPalette");
    const child = await started();

    session?.runCommand("KeyboardShortcuts");
    await vi.waitFor(() =>
      expect(child.sent("velm:run-command")).toEqual([
        { type: "velm:run-command", protocol: 1, id: "KeyboardShortcuts" },
      ]),
    );
  });
});

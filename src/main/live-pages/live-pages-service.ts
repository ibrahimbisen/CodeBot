import type {
  LivePageBounds,
  LivePageFoldersFile,
  LivePageFoldersSave,
  LivePagePhase,
  LivePageState,
  LivePagesList,
} from "@codebot/contracts/ipc";
import { createCodeBotLogger } from "@codebot/logging";
import { Effect, Exit, Result, Scope, Semaphore } from "effect";
import type { CloudSyncService } from "../cloud-sync-service";
import { decodeLiveText, isLiveApp, isLiveHtml, LIVE_STORAGE_MAX_BYTES } from "./live-app-file";
import { createLiveAppSession } from "./live-app-session";
import { createLiveDocSession } from "./live-doc-session";
import type { LivePageHost } from "./live-page-host";
import type { LivePageAccount, LivePageLocalKeys } from "./live-page-local-keys";
import {
  type LiveAppSession,
  type LiveDocSession,
  type LiveFile,
  type LivePagesDav,
  LivePagesError,
  type LiveSession,
  type LiveSessionStatus,
} from "./live-page-types";
import { livePhaseOfFailure } from "./live-pages-dav";

const logger = createCodeBotLogger("live-pages");
const CLOSE_FLUSH_LIMIT = "8 seconds";
const SIGN_OUT_LIMIT = "10 seconds";
const oversizedStorage = () => new Map([["", "x".repeat(LIVE_STORAGE_MAX_BYTES + 1)]]);

export interface LivePagesServiceOptions {
  dav: LivePagesDav;
  host: Pick<LivePageHost, "openApp" | "openDoc" | "place" | "dispose" | "onWindowUnavailable">;
  localKeys: LivePageLocalKeys;
  cloudSync: Pick<CloudSyncService, "record" | "onBeforeSignOut">;
}

interface OpenPage {
  path: string;
  session: LiveSession;
  reload: (() => Effect.Effect<void>) | null;
  closeView: () => void;
}

function pageName(path: string): string {
  return path.slice(path.lastIndexOf("/") + 1).replace(/\.live$/iu, "");
}

function failurePhase({ reason }: LivePagesError): LivePagePhase {
  return reason === "unexpected" ? "failed" : livePhaseOfFailure(reason, false);
}

export class LivePagesService {
  readonly #options: LivePagesServiceOptions;
  readonly #scope = Scope.makeUnsafe();
  readonly #lock = Semaphore.makeUnsafe(1);
  readonly #listeners = new Set<(state: LivePageState) => void>();
  readonly #stopSignOutWatch: () => void;
  #open: OpenPage | null = null;
  #state: LivePageState | null = null;
  #turn = 0;
  #disposed = false;

  constructor(options: LivePagesServiceOptions) {
    this.#options = options;
    this.#stopSignOutWatch = options.cloudSync.onBeforeSignOut(() => this.#signOut());
    options.host.onWindowUnavailable((reason) => {
      if (!this.#disposed) Effect.runFork(Effect.forkIn(reason === "gone" ? this.close() : this.flush(), this.#scope));
    });
  }

  onChanged(listener: (state: LivePageState) => void): () => void {
    this.#listeners.add(listener);
    return () => this.#listeners.delete(listener);
  }

  list(): Effect.Effect<LivePagesList, LivePagesError> {
    return this.#options.dav.search();
  }

  folders(): Effect.Effect<LivePageFoldersFile, LivePagesError> {
    const read = this.#options.dav.readFolders;
    if (!read) return Effect.fail(new LivePagesError({ reason: "unexpected", cause: new Error("No folders.") }));
    return read().pipe(
      Effect.map((file) =>
        file ? { text: new TextDecoder().decode(file.bytes), etag: file.etag } : { text: null, etag: null },
      ),
    );
  }

  saveFolders({ text, etag }: LivePageFoldersSave): Effect.Effect<LivePageFoldersFile, LivePagesError> {
    const write = this.#options.dav.writeFolders;
    if (!write) return Effect.fail(new LivePagesError({ reason: "unexpected", cause: new Error("No folders.") }));
    return write(text, etag).pipe(Effect.map((written) => ({ text, etag: written })));
  }

  readonly open = Effect.fn("LivePages.open")(function* (
    this: LivePagesService,
    path: string,
  ): Effect.fn.Return<LivePageState> {
    const turn = ++this.#turn;
    return yield* this.#lock.withPermit(this.#openNow(path, turn));
  }).bind(this);

  readonly close = Effect.fn("LivePages.close")(function* (this: LivePagesService) {
    this.#turn += 1;
    yield* this.#lock.withPermit(this.#closeNow());
  }).bind(this);

  readonly reload = Effect.fn("LivePages.reload")(function* (this: LivePagesService) {
    const turn = this.#turn;
    yield* this.#lock.withPermit(
      Effect.gen({ self: this }, function* () {
        const open = this.#open;
        if (!open || turn !== this.#turn) return;
        if (open.reload && this.#state?.phase !== "crashed") yield* open.reload();
        else yield* this.#openNow(open.path, turn);
      }),
    );
  }).bind(this);

  readonly flush = Effect.fn("LivePages.flush")(function* (this: LivePagesService) {
    const open = this.#open;
    if (open) yield* Effect.timeoutOption(open.session.flush(), CLOSE_FLUSH_LIMIT);
    yield* this.#options.localKeys.flush();
  }).bind(this);

  place(bounds: LivePageBounds | null): void {
    if (!this.#disposed) this.#options.host.place(bounds);
  }

  readonly dispose = Effect.fn("LivePages.dispose")(function* (this: LivePagesService) {
    this.#disposed = true;
    this.#stopSignOutWatch();
    this.#options.host.place(null);
    yield* this.close();
    this.#listeners.clear();
    this.#options.host.dispose();
    yield* Scope.close(this.#scope, Exit.void);
  }).bind(this);

  #openNow(path: string, turn: number): Effect.Effect<LivePageState> {
    return Effect.gen({ self: this }, function* () {
      yield* this.#closeNow();
      const record = this.#options.cloudSync.record();
      const shown = (phase: LivePagePhase) =>
        this.#show({ path, name: pageName(path), kind: null, phase, canEdit: false });
      if (!record) return shown("signed-out");
      if (turn !== this.#turn || this.#disposed) return this.#closedState(path);
      const loading = shown("loading");
      const read = yield* Effect.result(
        Effect.gen({ self: this }, function* () {
          const file = yield* this.#options.dav.get(path);
          const text = decodeLiveText(file.bytes);
          const app = isLiveApp(text) || isLiveHtml(text);
          const canEdit = app ? false : yield* this.#docCanEdit(path);
          return { file, app, canEdit };
        }),
      );
      if (turn !== this.#turn || this.#disposed) return this.#closedState(path);
      if (Result.isFailure(read)) return shown(failurePhase(read.failure));
      if (this.#options.cloudSync.record() !== record) return shown("signed-out");
      const { file, app, canEdit } = read.success;
      const account = { serverUrl: record.serverUrl, userId: record.userId };
      const open = app ? this.#openApp(account, path, file) : this.#openDoc(path, file, canEdit);
      if (!open) return shown("failed");
      this.#open = open;
      this.#show({ ...loading, kind: app ? "app" : "doc" });
      yield* Effect.forkIn(open.session.start(), this.#scope);
      return this.#state ?? loading;
    });
  }

  #docCanEdit(path: string): Effect.Effect<boolean, LivePagesError> {
    return Effect.map(this.#options.dav.head(path), ({ canEdit }) => canEdit);
  }

  #openApp(account: LivePageAccount, path: string, file: LiveFile): OpenPage | null {
    let session: LiveAppSession | null = null;
    const opened = this.#options.host.openApp(account, path, {
      storageChanged: (storage) => session?.storageChanged(storage),
      idle: () => session?.pageIdle(),
      reloadRequested: () => session?.pageReloadRequested(),
      crashed: () => session?.pageCrashed(),
      tooLarge: () => session?.storageChanged(oversizedStorage()),
    });
    if (!opened) return null;
    const created = createLiveAppSession({
      dav: this.#options.dav,
      page: opened.page,
      path,
      file,
      onStatus: (status) => this.#showStatus(created, status),
    });
    session = created;
    return { path, session: created, reload: () => created.reload(), closeView: opened.close };
  }

  #openDoc(path: string, file: LiveFile, canEdit: boolean): OpenPage | null {
    let session: LiveDocSession | null = null;
    const opened = this.#options.host.openDoc({
      saved: (text) => session?.pageSaved(text),
      crashed: () => {
        if (session) this.#showStatus(session, { phase: "crashed", canEdit: false });
      },
      tooLarge: () => {
        if (session) this.#showStatus(session, { phase: "too-large", canEdit: false });
      },
    });
    if (!opened) return null;
    const created = createLiveDocSession({
      dav: this.#options.dav,
      page: opened.page,
      path,
      title: pageName(path),
      file,
      canEdit,
      onStatus: (status) => this.#showStatus(created, status),
    });
    session = created;
    return { path, session: created, reload: null, closeView: opened.close };
  }

  #closeNow(): Effect.Effect<void> {
    return Effect.gen({ self: this }, function* () {
      const open = this.#open;
      if (!open) return;
      yield* this.flush();
      this.#open = null;
      this.#state = null;
      yield* open.session.dispose();
      open.closeView();
    });
  }

  #signOut(): Effect.Effect<void> {
    return Effect.gen({ self: this }, function* () {
      const state = this.#state;
      yield* Effect.timeoutOption(this.close(), SIGN_OUT_LIMIT);
      if (state) this.#show({ ...state, kind: null, phase: "signed-out", canEdit: false });
    });
  }

  #closedState(path: string): LivePageState {
    return { path, name: pageName(path), kind: null, phase: "loading", canEdit: false };
  }

  #showStatus(session: LiveSession, { phase, canEdit }: LiveSessionStatus): void {
    if (this.#open?.session !== session || !this.#state) return;
    this.#show({ ...this.#state, phase, canEdit });
  }

  #show(state: LivePageState): LivePageState {
    this.#state = state;
    if (state.phase === "crashed" || state.phase === "failed")
      logger.warn("A live page is not available.", { phase: state.phase });
    for (const listener of this.#listeners) listener(state);
    return state;
  }
}

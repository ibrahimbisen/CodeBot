import type { LivePage, LivePagePhase } from "@codebot/contracts/ipc";
import { type Effect, Schema } from "effect";

export type LiveStorage = ReadonlyMap<string, string>;

export class LivePagesError extends Schema.TaggedError<LivePagesError>()("LivePagesError", {
  reason: Schema.Literals([
    "signed-out",
    "unauthorized",
    "forbidden",
    "not-found",
    "precondition",
    "unreachable",
    "too-large",
    "unexpected",
  ]),
  cause: Schema.Defect(),
}) {}

export interface LiveFile {
  bytes: Uint8Array;
  etag: string;
}

export interface LiveFileHead {
  etag: string;
  canEdit: boolean;
}

export interface LivePagesDav {
  search(): Effect.Effect<{ pages: LivePage[]; complete: boolean }, LivePagesError>;
  get(path: string, maxBytes?: number): Effect.Effect<LiveFile, LivePagesError>;
  head(path: string): Effect.Effect<LiveFileHead, LivePagesError>;
  put(path: string, text: string, ifMatch: string | null): Effect.Effect<string, LivePagesError>;
  readFolders?(): Effect.Effect<LiveFile | null, LivePagesError>;
  writeFolders?(text: string, ifMatch: string | null): Effect.Effect<string, LivePagesError>;
}

export interface LiveAppPage {
  load(input: { html: string; storage: LiveStorage; restore: string | null }): void;
  dump(): Effect.Effect<LiveStorage | null>;
  editing(): Effect.Effect<boolean>;
  tryLive(next: LiveStorage, previous: LiveStorage): Effect.Effect<"live" | "changed" | "reload">;
  uiState(): Effect.Effect<string | null>;
}

export interface LiveDocPage {
  load(input: { text: string; editable: boolean; title: string }): Effect.Effect<void, LivePagesError>;
  remote(text: string): Effect.Effect<void, LivePagesError>;
  serialize(): Effect.Effect<string | null, LivePagesError>;
}

export interface LiveSessionStatus {
  phase: LivePagePhase;
  canEdit: boolean;
}

export interface LiveSession {
  start(): Effect.Effect<void>;
  flush(): Effect.Effect<void>;
  dispose(): Effect.Effect<void>;
}

export interface LiveAppSession extends LiveSession {
  storageChanged(storage: LiveStorage): void;
  pageIdle(): void;
  pageReloadRequested(): void;
  pageCrashed(): void;
  reload(): Effect.Effect<void>;
}

export interface LiveDocSession extends LiveSession {
  pageSaved(text: string): void;
}

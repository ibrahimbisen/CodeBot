import { createSignal, untrack } from "solid-js";
import type { VelmHostCommand } from "./velm-embed-protocol";
import type { VelmHost, VelmHostStatus } from "./velm-port";

interface VelmBoardRequest {
  readonly id: string;
  readonly seq: number;
}

const REPEATED_REQUEST_MS = 2_000;

const [hostStatus, setHostStatus] = createSignal<VelmHostStatus | null>(null);
const [boardRequest, setBoardRequest] = createSignal<VelmBoardRequest | null>(null);
let requestCount = 0;
let lastRequest: { readonly id: string; readonly at: number } | null = null;
let activeFlush: (() => Promise<boolean>) | null = null;

const [commandRequest, setCommandRequest] = createSignal<VelmHostCommand | null>(null);

export const velmHostStatus = hostStatus;
export const velmBoardRequest = boardRequest;
export const velmCommandRequest = commandRequest;

export function requestVelmCommand(id: VelmHostCommand): void {
  setCommandRequest(id);
}

export function takeVelmCommandRequest(): VelmHostCommand | null {
  const request = untrack(commandRequest);
  if (request === null) return null;
  setCommandRequest(null);
  return request;
}

export function requestVelmBoard(id: string): void {
  const now = Date.now();
  if (lastRequest?.id === id && now - lastRequest.at < REPEATED_REQUEST_MS) return;
  lastRequest = { id, at: now };
  requestCount += 1;
  setBoardRequest({ id, seq: requestCount });
}

export function takeVelmBoardRequest(): string | null {
  const request = untrack(boardRequest);
  if (request === null) return null;
  setBoardRequest(null);
  return request.id;
}

export function provideVelmFlush(flush: () => Promise<boolean>): () => void {
  activeFlush = flush;
  return () => {
    if (activeFlush === flush) activeFlush = null;
  };
}

function flushVelm(): Promise<boolean> {
  return activeFlush ? activeFlush().catch(() => true) : Promise.resolve(false);
}

export function listenToVelmHost(host: VelmHost, open: (id: string) => void): () => void {
  let disposed = false;
  const show = (id: string) => {
    if (!disposed) open(id);
  };
  const takePending = () => {
    if (disposed) return;
    void host.takePendingOpen().then(
      (id) => {
        if (id !== null) show(id);
      },
      () => undefined,
    );
  };
  const track = (status: VelmHostStatus) => {
    if (!disposed) setHostStatus(status);
  };
  const stops = [
    host.onStatus(track),
    host.onOpenRequest((id) => {
      show(id);
      takePending();
    }),
    host.onFlushRequest((id) => {
      void flushVelm()
        .then((unsaved) => host.flushDone(id, unsaved))
        .catch(() => undefined);
    }),
  ];
  void host
    .status()
    .then(track, () => undefined)
    .then(takePending);
  return () => {
    disposed = true;
    for (const stop of stops) stop();
  };
}

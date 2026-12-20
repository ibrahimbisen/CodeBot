import type { HostBorrowReason, HostBorrowStatus, ServerSummary } from "@codebot/contracts/ipc";
import { serverSupportsCapability } from "./server-capabilities";

export type MemberWorkNoticeState =
  | { kind: "no-account" }
  | { kind: "wait"; reason: Exclude<HostBorrowReason, "allowed">; idleMinutes: number }
  | null;

export function memberOfHost(server: ServerSummary | null | undefined): boolean {
  return (
    server?.kind === "remote" &&
    server.role === "member" &&
    server.state === "online" &&
    serverSupportsCapability(server, "host-borrow-v1")
  );
}

export function memberWorkNotice(status: HostBorrowStatus | null): MemberWorkNoticeState {
  if (status === null) return null;
  if (!status.fallback && !status.accounts.some((account) => account.state !== "signed-out"))
    return { kind: "no-account" };
  if (status.borrowable || status.reason === "allowed") return null;
  return { kind: "wait", reason: status.reason, idleMinutes: status.idleMinutes };
}

import type { AppFormat, AppTranslate } from "@codebot/i18n";
import type { InviteEntry } from "../channels/channel-invites";

const MINUTE = 60_000;
const DAY = 24 * 60 * MINUTE;
export const NOT_DELIVERED_AFTER = 10 * MINUTE;

function startOfDay(at: number): number {
  const date = new Date(at);
  return new Date(date.getFullYear(), date.getMonth(), date.getDate()).getTime();
}

export function whenPhrase(at: number, now: number, t: AppTranslate, format: AppFormat, withTime = false): string {
  const days = Math.round((startOfDay(at) - startOfDay(now)) / DAY);
  if (days === 0 && withTime) {
    return t("chat-invitations.people.todayAt", { time: format.date(new Date(at), { timeStyle: "short" }) });
  }
  if (days > -30) {
    return new Intl.RelativeTimeFormat(format.locale, { numeric: "auto" }).format(days, "day");
  }
  return format.date(new Date(at), { dateStyle: "medium" });
}

export interface InviteStateView {
  text: string;
  again: boolean;
  link: boolean;
}

export function inviteStateView(
  entry: InviteEntry,
  now: number,
  legacy: boolean,
  t: AppTranslate,
  format: AppFormat,
): InviteStateView {
  if (entry.expired || entry.state === "expired") {
    return { text: t("chat-invitations.people.expired"), again: true, link: false };
  }
  if (entry.state === "joined") {
    return { text: t("chat-invitations.people.comesIn"), again: false, link: false };
  }
  if (entry.state === "declined") {
    return {
      text: t("chat-invitations.people.declined", { time: whenPhrase(entry.stateAt, now, t, format) }),
      again: true,
      link: false,
    };
  }
  if (legacy) {
    return {
      text: t("channel.group.invite.until", {
        time: format.date(new Date(entry.expiresAt), {
          month: "short",
          day: "numeric",
          hour: "2-digit",
          minute: "2-digit",
        }),
      }),
      again: false,
      link: true,
    };
  }
  if (entry.state === "seen") {
    return {
      text: t("chat-invitations.people.seen", { time: whenPhrase(entry.stateAt, now, t, format, true) }),
      again: false,
      link: false,
    };
  }
  if (entry.delivery === "link") {
    return { text: t("chat-invitations.people.sendLink"), again: false, link: true };
  }
  if (entry.delivery === "email") {
    return {
      text: t("chat-invitations.people.emailSent", { time: whenPhrase(entry.stateAt, now, t, format) }),
      again: false,
      link: true,
    };
  }
  if (entry.state === "sent" && now - entry.stateAt > NOT_DELIVERED_AFTER) {
    return { text: t("chat-invitations.people.notDelivered"), again: false, link: true };
  }
  return {
    text:
      now - entry.stateAt < MINUTE
        ? t("chat-invitations.people.invitedNow")
        : t("chat-invitations.people.invitedAt", { time: whenPhrase(entry.stateAt, now, t, format) }),
    again: false,
    link: false,
  };
}

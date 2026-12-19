import { translateFor } from "@codebot/i18n";
import { Effect } from "effect";
import type { ApnsRelaySender } from "../../server/live-activity-relay";
import type { ChatInvitationStore } from "./store";

export function sendInvitationPush(input: {
  store: ChatInvitationStore;
  sender: ApnsRelaySender;
  allowed: RateLimit;
  inviteId: string;
}): Effect.Effect<void, unknown> {
  const { store, sender, allowed, inviteId } = input;
  return Effect.gen(function* () {
    const found = yield* Effect.tryPromise(() => store.devicesFor(inviteId, Date.now()));
    if (!found) return;
    const limit = yield* Effect.promise(() => allowed.limit({ key: found.userId }));
    if (!limit.success) return;
    const text = translateFor("en");
    const title = text("chat-invitations.notice.hiddenTitle");
    const body = text("chat-invitations.notice.hiddenBody");
    yield* Effect.forEach(
      found.devices,
      (device) =>
        Effect.gen(function* () {
          const result = yield* sender.sendInvitation({
            token: device.token,
            environment: device.environment,
            inviteId,
            title,
            body,
          });
          if (result === "gone") yield* Effect.tryPromise(() => store.forgetDevice(device));
        }).pipe(Effect.ignore),
      { concurrency: 4, discard: true },
    );
  });
}

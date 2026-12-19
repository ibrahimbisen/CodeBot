import { resolve } from "node:path";
import type { Effect } from "effect";
import { Checks } from "../../../scripts/account-e2e-support";
import { ChatInvitationService } from "../src/bun/invitations/service";
import { generateAccountKeys } from "../src/bun/keys";
import { migrateDatabase } from "../src/bun/runtime/migrations";
import { openSqliteDatabase, sqliteD1 } from "../src/bun/runtime/sqlite-d1";
import { runApiEffect } from "../src/server/effect-runtime";
import { RemoteControlPlane, RemoteControlPlaneError } from "../src/server/remote-control-plane";
import type { AuthUser } from "../src/server/types";

const DAY = 24 * 60 * 60_000;
const checks = new Checks();

const USERS = ["owner", "guest", "other"].map(
  (name): AuthUser => ({
    id: `user-${name}`,
    email: `${name}@example.test`,
    name,
    avatarUrl: null,
    analyticsEnabled: null,
    chatColor: null,
  }),
);

async function raceSetup() {
  const sqlite = openSqliteDatabase(":memory:");
  const folder = (name: string) => resolve(import.meta.dirname, "..", name);
  migrateDatabase(sqlite, [
    { name: "upstream", directory: folder("migrations") },
    { name: "codebot", directory: folder("migrations-codebot") },
  ]);
  const real = sqliteD1(sqlite);
  let pending: (() => Promise<unknown>) | null = null;
  const database: D1Database = {
    prepare: (query) => real.prepare(query),
    batch: async <T>(statements: D1PreparedStatement[]) => {
      const hook = pending;
      pending = null;
      if (hook) await hook();
      return real.batch<T>(statements);
    },
    exec: (query) => real.exec(query),
    withSession: () => real.withSession(),
    dump: () => real.dump(),
  };
  const now = Date.now();
  const clock = { now };
  const [owner, guest, other] = USERS;
  if (!owner || !guest || !other) throw new Error("Missing user.");
  for (const user of USERS) {
    sqlite
      .query("INSERT INTO users(id, identity_key, email, name, created_at, updated_at) VALUES (?, ?, ?, ?, ?, ?)")
      .run(user.id, `email:${user.email}`, user.email, user.name, now, now);
    sqlite
      .query(
        `INSERT INTO account_identities(issuer, subject, user_id, checked_at, attempted_at, created_at, updated_at)
         VALUES ('https://provider.example', ?, ?, ?, ?, ?, ?)`,
      )
      .run(user.id, user.id, now, now, now, now);
  }
  sqlite
    .query(
      "INSERT INTO remote_hosts(host_id, owner_user_id, name, created_at, updated_at) VALUES ('host', ?, 'Host', ?, ?)",
    )
    .run(owner.id, now, now);
  sqlite
    .query(
      `INSERT INTO remote_memberships(membership_id, host_id, user_id, role, status, created_at, updated_at)
       VALUES ('owner-membership', 'host', ?, 'owner', 'active', ?, ?)`,
    )
    .run(owner.id, now, now);
  const keys = await generateAccountKeys();
  const plane = new RemoteControlPlane(
    {
      DB: database,
      REMOTE_TICKET_PRIVATE_JWK: keys.privateJwk,
      REMOTE_TICKET_PUBLIC_JWKS: keys.publicJwks,
      REMOTE_TICKET_KEY_ID: keys.keyId,
    },
    { now: () => clock.now, schedule: () => undefined, chatInvitations: { directoryOwnerId: owner.id } },
  );
  const invitations = new ChatInvitationService({
    database,
    directoryOwnerId: owner.id,
    emailOn: false,
    flushAuthEvents: () => undefined,
    invited: () => undefined,
    now: () => clock.now,
  });
  const made = await runApiEffect(
    invitations.create(owner, { hostId: "host", chatKey: "race", chatName: "Race", userId: guest.id }),
  );
  const members = () =>
    sqlite
      .query<{ user_id: string }, []>(
        "SELECT user_id FROM remote_memberships WHERE status = 'active' AND role = 'member'",
      )
      .all()
      .map((row) => row.user_id);
  const state = async () => (await runApiEffect(invitations.sent(owner.id, "race")))[0]?.state ?? "cancelled";
  return {
    sqlite,
    plane,
    invitations,
    made,
    members,
    state,
    clock,
    owner,
    guest,
    other,
    beforeNextBatch: (hook: () => Promise<unknown>) => {
      pending = hook;
    },
  };
}

async function result<A, E>(operation: Effect.Effect<A, E>): Promise<string> {
  try {
    await runApiEffect(operation);
    return "ok";
  } catch (error) {
    return error instanceof RemoteControlPlaneError ? `${error.status} ${error.code}` : String(error);
  }
}

type Race = Awaited<ReturnType<typeof raceSetup>>;

async function races(): Promise<void> {
  const whileAccepting: [string, (race: Race) => Promise<unknown>][] = [
    ["cancelled", (race) => runApiEffect(race.plane.revokeInvite(race.owner.id, race.made.inviteId))],
    ["declined", (race) => runApiEffect(race.invitations.decline(race.guest.id, race.made.inviteId, false))],
    ["declined and blocked", (race) => runApiEffect(race.invitations.decline(race.guest.id, race.made.inviteId, true))],
    ["blocked", (race) => runApiEffect(race.invitations.block(race.guest.id, race.owner.id))],
    [
      "expired",
      async (race) => {
        race.sqlite.query("UPDATE remote_invites SET expires_at = ?").run(race.clock.now - 1);
      },
    ],
    [
      "the inviter lost the right",
      async (race) => {
        race.sqlite.query("UPDATE remote_memberships SET role = 'member' WHERE role = 'owner'").run();
      },
    ],
    ["the address is removed", (race) => runApiEffect(race.plane.deleteHost(race.owner.id, "host", true))],
  ];
  for (const [name, hook] of whileAccepting) {
    const race = await raceSetup();
    race.beforeNextBatch(() => hook(race));
    const outcome = await result(race.plane.acceptChatInvitation(race.guest, race.made.inviteId));
    checks.add(
      `race: ${name} between the check and the write gives no access`,
      outcome === "404 invite_invalid" && !race.members().includes(race.guest.id),
      { outcome, members: race.members() },
    );
  }
  for (const [name, hook] of whileAccepting.slice(0, 3)) {
    const race = await raceSetup();
    race.beforeNextBatch(() => hook(race));
    const outcome = await result(race.plane.acceptInvite(race.guest, race.made.token));
    checks.add(
      `race: ${name} while the link is used gives no access`,
      outcome !== "ok" && race.members().length === 0,
      outcome,
    );
  }

  const late = await raceSetup();
  late.beforeNextBatch(() => runApiEffect(late.plane.acceptChatInvitation(late.guest, late.made.inviteId)));
  const cancel = await result(late.plane.revokeInvite(late.owner.id, late.made.inviteId));
  checks.add(
    "race: accepted between the check and the write of a cancel stays joined",
    cancel === "ok" && late.members().includes(late.guest.id) && (await late.state()) === "joined",
    { cancel, state: await late.state() },
  );

  const declineLate = await raceSetup();
  declineLate.beforeNextBatch(() =>
    runApiEffect(declineLate.plane.acceptChatInvitation(declineLate.guest, declineLate.made.inviteId)),
  );
  const decline = await result(declineLate.invitations.decline(declineLate.guest.id, declineLate.made.inviteId, false));
  checks.add(
    "race: accepted between the check and the write of a decline stays joined",
    decline === "404 invite_invalid" && (await declineLate.state()) === "joined",
    decline,
  );

  const twice = await raceSetup();
  twice.beforeNextBatch(() => runApiEffect(twice.plane.acceptChatInvitation(twice.guest, twice.made.inviteId)));
  const second = await result(twice.plane.acceptChatInvitation(twice.guest, twice.made.inviteId));
  checks.add("race: two accepts make one member", second === "ok" && twice.members().length === 1, second);

  const both = await raceSetup();
  both.beforeNextBatch(() => runApiEffect(both.plane.acceptInvite(both.guest, both.made.token)));
  const byId = await result(both.plane.acceptChatInvitation(both.guest, both.made.inviteId));
  checks.add(
    "race: the link and the card at the same time make one member",
    byId === "ok" && both.members().length === 1,
  );

  const moved = await raceSetup();
  moved.sqlite.query("UPDATE users SET email = 'new@example.test' WHERE id = ?").run(moved.guest.id);
  moved.sqlite.query("UPDATE users SET email = ? WHERE id = ?").run(moved.guest.email, moved.other.id);
  const taken = { ...moved.other, email: moved.guest.email };
  checks.add(
    "attack: an account that took over the email gets no access, by link, by claim or by ID",
    (await result(moved.plane.acceptInvite(taken, moved.made.token))) !== "ok" &&
      (await result(moved.invitations.claim(taken, moved.made.token))) !== "ok" &&
      (await result(moved.plane.acceptChatInvitation(taken, moved.made.inviteId))) === "404 invite_invalid" &&
      moved.members().length === 0,
  );
  checks.add(
    "email changed: the invited account still accepts by ID",
    (await result(
      moved.plane.acceptChatInvitation({ ...moved.guest, email: "new@example.test" }, moved.made.inviteId),
    )) === "ok",
  );

  const disabled = await raceSetup();
  disabled.sqlite.query("UPDATE account_identities SET status = 'blocked' WHERE user_id = ?").run(disabled.owner.id);
  checks.add(
    "attack: the invitation of a disabled account is not shown and gives no access",
    (await runApiEffect(disabled.invitations.inbox(disabled.guest.id))).length === 0 &&
      (await result(disabled.plane.acceptChatInvitation(disabled.guest, disabled.made.inviteId))) ===
        "404 invite_invalid",
  );

  const limit = await raceSetup();
  limit.beforeNextBatch(async () => {
    limit.sqlite.query("UPDATE remote_memberships SET status = 'revoked' WHERE user_id = ?").run(limit.owner.id);
  });
  const lost = await result(
    limit.invitations.create(limit.owner, {
      hostId: "host",
      chatKey: "race",
      chatName: "Race",
      userId: limit.other.id,
    }),
  );
  checks.add(
    "race: an inviter who loses the right while inviting makes no invitation",
    lost === "403 remote_permission_denied" &&
      limit.sqlite.query<{ n: number }, []>("SELECT COUNT(*) AS n FROM chat_invitations").get()?.n === 1,
    lost,
  );

  const old = await raceSetup();
  old.clock.now += 121 * DAY;
  const pruned = await runApiEffect(old.invitations.prune());
  checks.add("retention: an invitation is deleted 90 days after its end", pruned === 1);
}

await checks.scenario("races", races);
process.exitCode = (await checks.writeReport("chat-invitation-races")) ? 0 : 1;

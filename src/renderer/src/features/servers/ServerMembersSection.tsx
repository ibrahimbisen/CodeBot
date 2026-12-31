import { DEFAULT_TEAM_MEMBER_LIMIT } from "@codebot/contracts/input-limits";
import type {
  InviteSummary,
  ServerGuest,
  TeamInviteSummary,
  TeamPresenceMember,
  TeamRole,
} from "@codebot/contracts/ipc";
import { normalizeEmailAddress } from "@codebot/contracts/validation";
import type { AppTextKey } from "@codebot/i18n";
import { sourceText } from "@codebot/i18n/source";
import {
  Alert,
  AlertContent,
  AlertDescription,
  AlertIcon,
  AlertTitle,
  Badge,
  Button,
  buttonVariants,
  Card,
  Check,
  Checkbox,
  ConfirmDialog,
  CopyButton,
  DropdownMenu,
  Ellipsis,
  Input,
  Item,
  ItemActions,
  ItemContent,
  ItemDescription,
  ItemGroup,
  ItemMedia,
  ItemTitle,
  QrCode,
  RefreshCw,
  ScanLine,
  Search,
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
  SettingsSection,
  SlidingTabs,
  SwitchField,
  Text,
  Trash2,
} from "@codebot/ui";
import { MemberRoleMenu } from "@codebot/ui/features/servers/ServerRoles";
import { TeamPersonAvatar, teamMemberName } from "@codebot/ui/features/team/TeamPersonAvatar";
import { useText } from "@codebot/ui/text";
import { prefersReducedMotion } from "@codebot/ui/utils";
import type { JSX } from "@solidjs/web";
import {
  createEffect,
  createMemo,
  createSignal,
  createStore,
  createUniqueId,
  For,
  onCleanup,
  Show,
  untrack,
} from "solid-js";
import { desktopAnalytics } from "../../analytics";
import { GroupPeoplePicker } from "../channels/GroupPeoplePicker";
import type { KnownPerson } from "../people/known-people";
import { PersonSuggestionList } from "../people/PersonSuggestionList";
import { createShareLink, ShareLinkChoices, ShareLinkToggle } from "../people/ShareLinkButtons";
import { ServerAppInviteList } from "./ServerAppInviteList";
import { ServerGuestsSection } from "./ServerGuestsSection";
import { ServerInvitesEmpty } from "./ServerInvitesEmpty";
import type { ServerRolesSection } from "./ServerRolesSection";
import { serverRoleCanAdminister } from "./server-capabilities";
import { knownMemberLimit, memberContact } from "./server-members-view";
import type { ServerSettingsSectionHost } from "./server-settings-section";

type InviteMode = "app" | "link" | "email" | "perma";
type InviteRole = Exclude<TeamRole, "owner">;

const ROLE_OPTIONS: InviteRole[] = ["member", "admin"];
const ROLE_LABELS = {
  owner: "server.role.owner",
  admin: "server.role.admin",
  member: "server.role.member",
} as const satisfies Record<TeamRole, AppTextKey>;
const INVITE_LIFETIME_MS = 7 * 24 * 60 * 60 * 1_000;

interface InvitePanel {
  email: string;
  emailError: string | null;
  link: string;
  mode: InviteMode;
  result: InviteSummary | null;
  showQr: boolean;
  role: InviteRole;
}

interface MembersPanel {
  removeId: string | null;
  removeGuestChats: readonly ServerGuest[] | null;
  removeKeepChats: boolean;
  roleChange: { memberId: string; role: InviteRole } | null;
  revokeInviteId: string | null;
  search: string;
}

interface MembersPanels {
  invite: InvitePanel;
  members: MembersPanel;
  offerRemoteDesktopSetup: boolean;
}

interface ServerMembersSection {
  Panel: () => JSX.Element;
  ConfirmDialogs: () => JSX.Element;
  resetForServer(): void;
}

export function createServerMembersSection(
  host: ServerSettingsSectionHost,
  options: { onSetUpDesktop: () => void; saveIdentityDraft: () => Promise<boolean> },
  roles: Pick<ServerRolesSection, "roles" | "setMemberRole">,
): ServerMembersSection {
  const { t, format } = useText();
  const { props, local, configured, published, actionsAvailable, busy, run } = host;
  const [panels, setPanels] = createStore<MembersPanels>({
    invite: {
      email: "",
      emailError: null,
      link: "",
      mode: "link",
      result: null,
      showQr: false,
      role: "member",
    },
    members: {
      removeId: null,
      removeGuestChats: null,
      removeKeepChats: false,
      roleChange: null,
      revokeInviteId: null,
      search: "",
    },
    offerRemoteDesktopSetup: false,
  });
  const [now, setNow] = createSignal(Date.now());
  let inviteLinkInput: HTMLInputElement | undefined;
  let expiryTimer: ReturnType<typeof setTimeout> | undefined;
  let inviteLinkSwapTimer: ReturnType<typeof setTimeout> | undefined;

  const permanentSupported = () => local() || props.server.apiUrl === null || props.server.thisComputer === true;
  const canManage = () => configured() && serverRoleCanAdminister(props.server);
  const activeInvites = createMemo(() =>
    props.invites.filter(
      (item) => (item.permanent || item.usedAt === null) && (item.permanent || Date.parse(item.expiresAt) > now()),
    ),
  );
  const sampleInvites = createMemo((): TeamInviteSummary[] => {
    const expiresAt = new Date(now() + INVITE_LIFETIME_MS).toISOString();
    const sample = { expiresAt, usedAt: null, email: null, permanent: false, useCount: 0 } as const;
    return [
      { ...sample, id: "sample-link", role: "member" },
      ...(permanentSupported()
        ? [{ ...sample, id: "sample-permanent", role: "member" as const, permanent: true }]
        : []),
      { ...sample, id: "sample-admin", role: "admin" },
    ];
  });
  const inviteUsed = () =>
    Boolean(
      panels.invite.result &&
        !panels.invite.result.permanent &&
        props.invites.some((invite) => invite.id === panels.invite.result?.id && invite.usedAt),
    );
  const inviteShare = createShareLink({
    link: () => panels.invite.result?.inviteUrl ?? "",
    chatName: () => props.server.name,
    email: () => panels.invite.result?.email,
  });
  const inviteExpired = () =>
    Boolean(
      panels.invite.result && !panels.invite.result.permanent && Date.parse(panels.invite.result.expiresAt) <= now(),
    );
  const activeMembers = createMemo(() => props.members.filter((member) => !member.disabled));
  const memberLimit = () => knownMemberLimit(props.server, permanentSupported());
  const membersFull = () => {
    const limit = memberLimit();
    return limit !== null && activeMembers().length >= limit;
  };
  const knownPeople = (): readonly KnownPerson[] | undefined => props.knownPeople?.();
  // The new way: the invitation goes to the app of the person. An older app or service has no such way: only the link stays.
  const appInvites = () => props.appInvites;
  const appSupported = () => canManage() && appInvites()?.store.supported() === true;
  const memberEmails = createMemo(
    () => new Set(activeMembers().flatMap((member) => (member.email ? [member.email.toLowerCase()] : []))),
  );
  const appPeople = createMemo(() =>
    (appInvites()?.people() ?? []).filter((person) => !memberEmails().has(person.email)),
  );
  const invitedEmail = () => {
    const email = normalizeEmailAddress(panels.invite.email);
    return email && !memberEmails().has(email) ? email : null;
  };
  const inviteBlocked = () => membersFull();
  const trackInvite = (action: "invite_link_copied" | "invite_qr_shown") =>
    desktopAnalytics.track("team_action", {
      action,
      result: "succeeded",
      server_kind: props.server.kind,
      role: panels.invite.role,
    });
  const membersCount = () => {
    const count = activeMembers().length;
    const limit = memberLimit();
    return limit === null ? t("server.members.count", { count }) : t("server.members.limitCount", { count, limit });
  };
  const inactiveLegacyMembers = createMemo(() =>
    props.server.kind === "remote" && /^https?:\/\//u.test(props.server.apiUrl ?? "")
      ? props.members.filter((member) => member.disabled && member.role !== "owner")
      : [],
  );
  const filteredMembers = createMemo(() => {
    const query = panels.members.search.trim().toLowerCase();
    if (!query) return activeMembers();
    return activeMembers().filter((member) =>
      [teamMemberName(member), member.email, member.username].some((value) => value?.toLowerCase().includes(query)),
    );
  });
  const emptyMembersText = (): AppTextKey => {
    if (props.members.length > 0) return "server.members.noMatch";
    if (props.loadError) return "server.members.loadFailed";
    return props.loading ? "common.loading" : "server.members.noMatch";
  };
  const invitesUnknown = () => Boolean(props.loadError) && props.invites.length === 0;
  const removeMember = createMemo(() => props.members.find((member) => member.id === panels.members.removeId) ?? null);
  createEffect(
    () => panels.members.removeId,
    (memberId) => {
      setPanels((state) => {
        state.members.removeGuestChats = null;
        state.members.removeKeepChats = false;
      });
      const member = memberId ? props.members.find((item) => item.id === memberId) : undefined;
      const source = props.serverGuests;
      if (!member || !source) return;
      const email = (member.email ?? member.username).toLowerCase();
      void source.list().then(
        (answer) => {
          if (panels.members.removeId !== memberId) return;
          setPanels((state) => {
            state.members.removeGuestChats = answer.guests.filter((guest) => guest.email.toLowerCase() === email);
          });
        },
        () => undefined,
      );
    },
  );
  const removeGuestChatNames = () =>
    format.list(
      (panels.members.removeGuestChats ?? []).map((guest) => guest.chatName ?? t("server.members.removeUnnamedChat")),
    );
  const roleChange = createMemo(() => {
    const change = panels.members.roleChange;
    const member = change && props.members.find((item) => item.id === change.memberId);
    return member && change ? { member, role: change.role } : null;
  });
  const revokeInvite = createMemo(
    () => activeInvites().find((invite) => invite.id === panels.members.revokeInviteId) ?? null,
  );
  const canInvite = createMemo(
    () =>
      canManage() &&
      published() &&
      !inviteBlocked() &&
      busy() === null &&
      (panels.invite.mode !== "email" || invitedEmail() !== null),
  );

  // The new way is the first choice when it works. When it stops working, the link comes back.
  let appOffered = false;
  createEffect(appSupported, (supported) => {
    const mode = untrack(() => panels.invite.mode);
    if (supported && !appOffered && mode === "link") {
      appOffered = true;
      setPanels((state) => {
        state.invite.mode = "app";
      });
    } else if (!supported && mode === "app") {
      setPanels((state) => {
        state.invite.mode = "link";
      });
    }
  });

  createEffect(
    () => ({ invites: props.invites, currentTime: now() }),
    ({ invites, currentTime }) => {
      const nextExpiry = untrack(
        () =>
          invites
            .filter((item) => !item.permanent && item.usedAt === null)
            .map((item) => Date.parse(item.expiresAt))
            .filter((value) => value > currentTime)
            .sort((left, right) => left - right)[0],
      );
      if (expiryTimer) clearTimeout(expiryTimer);
      expiryTimer = nextExpiry
        ? setTimeout(() => setNow(Date.now()), Math.min(nextExpiry - currentTime + 1, 2_147_483_647))
        : undefined;
    },
  );

  onCleanup(() => {
    if (expiryTimer) clearTimeout(expiryTimer);
    if (inviteLinkSwapTimer) clearTimeout(inviteLinkSwapTimer);
  });

  function resetInviteLink(): void {
    if (inviteLinkSwapTimer) clearTimeout(inviteLinkSwapTimer);
    inviteLinkSwapTimer = undefined;
    inviteLinkInput?.classList.remove("is-exit", "is-enter-start");
    setPanels((state) => {
      state.invite.link = "";
    });
  }

  function swapInviteLink(next: string): void {
    const element = inviteLinkInput;
    if (!element || prefersReducedMotion()) {
      setPanels((state) => {
        state.invite.link = next;
      });
      return;
    }
    if (inviteLinkSwapTimer) clearTimeout(inviteLinkSwapTimer);
    const duration =
      Number.parseFloat(getComputedStyle(document.documentElement).getPropertyValue("--text-swap-dur")) || 150;
    element.classList.add("is-exit");
    inviteLinkSwapTimer = setTimeout(() => {
      inviteLinkSwapTimer = undefined;
      setPanels((state) => {
        state.invite.link = next;
      });
      element.classList.remove("is-exit");
      element.classList.add("is-enter-start");
      void element.offsetHeight;
      element.classList.remove("is-enter-start");
    }, duration);
  }

  async function createInvite(): Promise<void> {
    const email = panels.invite.mode === "email" ? invitedEmail() : null;
    if (panels.invite.mode === "email" && !email) {
      setPanels((state) => {
        state.invite.emailError = t("server.invite.invalidEmail");
      });
      return;
    }
    let result: InviteSummary | undefined;
    const role = panels.invite.role;
    const permanent = panels.invite.mode === "perma";
    const serverId = props.server.id;
    const saved = await run("invite", async () => {
      result = await props.onCreateInvite({ role, ...(email ? { email } : {}), ...(permanent ? { permanent } : {}) });
    });
    if (!saved || !result || props.server.id !== serverId) return;
    const created = result;
    setPanels((state) => {
      state.invite.result = created;
      state.invite.emailError = null;
      if (email) state.invite.email = "";
    });
    if (!created.email) swapInviteLink(created.inviteUrl);
  }

  async function setPublished(value: boolean): Promise<void> {
    const serverId = props.server.id;
    if (value && local() && !configured() && !(await options.saveIdentityDraft())) return;
    if (props.server.id !== serverId) return;
    const succeeded = await run("publish", () => props.onSetPublished(value));
    if (!succeeded || props.server.id !== serverId) return;
    setPanels((state) => {
      state.offerRemoteDesktopSetup = value && local() && props.platform === "darwin";
    });
  }

  function dismissRemoteDesktopSetup(): void {
    setPanels((state) => {
      state.offerRemoteDesktopSetup = false;
    });
  }

  function accessDescription() {
    if (!local()) return published() ? t("server.settings.remoteOnline") : t("server.settings.remoteOffline");
    if (published()) return t("server.settings.reachable");
    if (props.hostStatus?.message === sourceText("status.host.removed")) return t("status.host.removed");
    return configured() ? t("server.settings.notReachable") : t("server.settings.notPublished");
  }

  function resetForServer(): void {
    setPanels((state) => {
      state.offerRemoteDesktopSetup = false;
      state.invite.result = null;
      state.invite.role = "member";
      state.invite.email = "";
      state.invite.showQr = false;
      state.members.search = "";
      state.members.roleChange = null;
      state.members.revokeInviteId = null;
    });
    resetInviteLink();
  }

  function startLinkInvite(): void {
    if (panels.invite.mode !== "link") inviteTabsProps.onChange("link");
    requestAnimationFrame(() =>
      inviteLinkInput?.scrollIntoView({ block: "center", behavior: prefersReducedMotion() ? "auto" : "smooth" }),
    );
  }

  const inviteTabsProps = {
    get value() {
      return panels.invite.mode;
    },
    onChange(value: string) {
      if (value !== "link" && value !== "email" && value !== "perma") return;
      setPanels((state) => {
        state.invite.mode = value;
        state.invite.result = null;
        state.invite.showQr = false;
        state.invite.emailError = null;
      });
      resetInviteLink();
    },
  };

  function Panel() {
    return (
      <>
        {accessSection()}
        <Show when={canManage()}>{inviteComposer()}</Show>
        <Show when={configured()}>
          <SettingsSection
            class="server-settings-members-section"
            title={
              <span class="server-settings-members-title">
                {t("server.members.title")}
                <Show when={props.members.length > 0}>
                  <Badge variant={membersFull() ? "warning-light" : "secondary"}>{membersCount()}</Badge>
                </Show>
              </span>
            }
            actions={
              <label class="server-settings-search">
                <Search aria-hidden="true" />
                <span class="sr-only">{t("server.members.search")}</span>
                <Input
                  size="sm"
                  type="search"
                  placeholder={t("server.members.search")}
                  value={panels.members.search}
                  onValueChange={(value) =>
                    setPanels((state) => {
                      state.members.search = value;
                    })
                  }
                />
              </label>
            }
          >
            <ItemGroup class="settings-modal-card server-settings-members-list">
              <Show
                when={filteredMembers().length > 0}
                fallback={
                  <Item class="server-settings-empty-row">
                    <ItemContent>
                      <ItemDescription>{t(emptyMembersText())}</ItemDescription>
                    </ItemContent>
                  </Item>
                }
              >
                <For each={filteredMembers()}>{(member) => memberRow(member)}</For>
              </Show>
            </ItemGroup>
          </SettingsSection>
        </Show>
        <ServerGuestsSection host={host} />
        <Show when={canManage() && inactiveLegacyMembers().length > 0}>
          <SettingsSection
            title={t("server.members.inactiveTitle")}
            description={t("server.members.inactiveDescription")}
          >
            <ItemGroup class="settings-modal-card server-settings-members-list">
              <For each={inactiveLegacyMembers()}>{(member) => memberRow(member)}</For>
            </ItemGroup>
          </SettingsSection>
        </Show>
        <Show when={canManage() && !invitesUnknown()}>{pendingInvites()}</Show>
      </>
    );
  }

  function accessSection() {
    return (
      <>
        <SettingsSection title={t("server.settings.access")}>
          <ItemGroup class="settings-modal-card">
            <SwitchField
              class="server-settings-publish-setting"
              size="default"
              checked={published()}
              disabled={!local() || Boolean(busy())}
              onChange={(value) => void setPublished(value)}
              label={local() ? t("server.settings.publish") : t("server.settings.published")}
              description={accessDescription()}
            />
          </ItemGroup>
        </SettingsSection>
        <Show when={panels.offerRemoteDesktopSetup}>
          <ItemGroup class="settings-modal-card">
            <Item>
              <ItemContent>
                <ItemTitle>{t("server.settings.setUpDesktopTitle")}</ItemTitle>
                <ItemDescription>{t("server.settings.setUpDesktopDescription")}</ItemDescription>
              </ItemContent>
              <ItemActions>
                <Button size="sm" variant="ghost" onClick={dismissRemoteDesktopSetup}>
                  {t("server.settings.later")}
                </Button>
                <Button
                  size="sm"
                  onClick={() => {
                    dismissRemoteDesktopSetup();
                    options.onSetUpDesktop();
                  }}
                >
                  {t("server.settings.setUp")}
                </Button>
              </ItemActions>
            </Item>
          </ItemGroup>
        </Show>
      </>
    );
  }

  function inviteComposer() {
    return (
      <SlidingTabs.Root {...inviteTabsProps}>
        <SettingsSection
          class="server-settings-invite-section"
          title={t("server.invite.title")}
          description={t("server.invite.description")}
          actions={
            <SlidingTabs.List aria-label={t("server.invite.method")}>
              <Show when={appSupported()}>
                <SlidingTabs.Trigger value="app">{t("chat-invitations.server.tab")}</SlidingTabs.Trigger>
              </Show>
              <SlidingTabs.Trigger value="link">{t("server.invite.link")}</SlidingTabs.Trigger>
              <Show when={knownPeople()}>
                <SlidingTabs.Trigger value="email">{t("server.invite.byEmail")}</SlidingTabs.Trigger>
              </Show>
              <Show when={permanentSupported()}>
                <SlidingTabs.Trigger value="perma">{t("server.invite.permaLink")}</SlidingTabs.Trigger>
              </Show>
            </SlidingTabs.List>
          }
        >
          <Card class="server-settings-invite-card">
            <div class="server-settings-invite-composer">
              <SlidingTabs.ContentSlot>
                <Show when={appSupported()}>
                  <SlidingTabs.Content value="app" class="server-settings-invite-mode-panel">
                    <Text variant="caption" tone="muted" class="server-settings-invite-hint">
                      {published() ? t("chat-invitations.server.hint") : t("people.publish.needed")}
                    </Text>
                  </SlidingTabs.Content>
                </Show>
                <SlidingTabs.Content value="link" class="server-settings-invite-mode-panel">
                  <Input
                    ref={(element) => (inviteLinkInput = element)}
                    class="server-settings-invite-link-input t-text-swap"
                    size="md"
                    readonly
                    aria-label={t("server.invite.linkLabel")}
                    placeholder={t("server.invite.linkPlaceholder")}
                    value={panels.invite.link}
                    title={panels.invite.link || undefined}
                    onFocus={(event) => event.currentTarget.select()}
                  />
                </SlidingTabs.Content>
                <Show when={knownPeople()}>
                  <SlidingTabs.Content value="email" class="server-settings-invite-mode-panel">
                    <Input
                      size="md"
                      inputmode="email"
                      autocomplete="off"
                      autocorrect="off"
                      autocapitalize="off"
                      spellcheck={false}
                      aria-label={t("people.search.label")}
                      placeholder={t("people.search.label")}
                      aria-invalid={panels.invite.emailError ? "true" : undefined}
                      value={panels.invite.email}
                      onValueChange={(email) =>
                        setPanels((state) => {
                          state.invite.email = email;
                          state.invite.emailError = null;
                          if (email) state.invite.result = null;
                        })
                      }
                      onKeyDown={(event) => {
                        if (event.key !== "Enter" || event.isComposing) return;
                        event.preventDefault();
                        if (invitedEmail() === null) return;
                        if (canInvite()) void createInvite();
                      }}
                    />
                  </SlidingTabs.Content>
                </Show>
                <SlidingTabs.Content value="perma" class="server-settings-invite-mode-panel">
                  <Input
                    class="server-settings-invite-link-input"
                    size="md"
                    readonly
                    aria-label={t("server.invite.permanentLink")}
                    placeholder={t("server.invite.linkPlaceholder")}
                    value={panels.invite.link}
                    title={panels.invite.link || undefined}
                    onFocus={(event) => event.currentTarget.select()}
                  />
                </SlidingTabs.Content>
              </SlidingTabs.ContentSlot>
              <Select<InviteRole>
                options={ROLE_OPTIONS}
                value={panels.invite.role}
                disabled={!published()}
                placement="bottom-end"
                onChange={(value) =>
                  value &&
                  setPanels((state) => {
                    state.invite.role = value;
                  })
                }
                itemComponent={(item) => <SelectItem item={item.item}>{t(ROLE_LABELS[item.item.rawValue])}</SelectItem>}
              >
                <SelectTrigger class="server-settings-role-select" size="sm" aria-label={t("server.invite.role")}>
                  <SelectValue<InviteRole>>{(state) => t(ROLE_LABELS[state.selectedOption()])}</SelectValue>
                </SelectTrigger>
                <SelectContent mount={host.menuMount()} />
              </Select>
              <Show when={panels.invite.mode !== "app"}>
                <Show
                  when={panels.invite.mode === "email" && panels.invite.email ? null : panels.invite.result}
                  fallback={
                    <Button
                      type="button"
                      size="sm"
                      variant="default"
                      loading={busy() === "invite"}
                      disabled={!canInvite()}
                      onClick={() => void createInvite()}
                    >
                      {t("server.invite.createLink")}
                    </Button>
                  }
                >
                  {(result) => (
                    <div class="server-settings-invite-share">
                      <Show when={panels.invite.mode !== "email"}>
                        <Button
                          size="sm"
                          variant="ghost"
                          class="server-settings-invite-new-link"
                          aria-label={t("server.invite.createNewLinkLabel")}
                          title={t("server.invite.createNewLink")}
                          loading={busy() === "invite"}
                          disabled={!canInvite()}
                          onClick={() => void createInvite()}
                        >
                          <RefreshCw />
                          {t("server.invite.newLink")}
                        </Button>
                      </Show>
                      <Show when={!inviteUsed() && !inviteExpired()}>
                        <CopyButton
                          class="server-settings-invite-copy"
                          value={result().inviteUrl}
                          label={t("server.invite.copyLink")}
                          copiedLabel={t("common.copied")}
                          size="sm"
                          variant="default"
                          onCopy={() => trackInvite("invite_link_copied")}
                          onCopyError={host.showCopyError}
                        />
                        <ShareLinkToggle share={inviteShare} />
                        <Button
                          size="icon-sm"
                          variant="default"
                          aria-label={t("server.invite.showQr")}
                          aria-expanded={panels.invite.showQr ? "true" : "false"}
                          onClick={() => {
                            if (!panels.invite.showQr) trackInvite("invite_qr_shown");
                            setPanels((state) => {
                              state.invite.showQr = !state.invite.showQr;
                            });
                          }}
                        >
                          <ScanLine />
                        </Button>
                      </Show>
                    </div>
                  )}
                </Show>
              </Show>
            </div>
            <Show when={panels.invite.mode === "app" && appSupported() && !inviteBlocked() ? appInvites() : undefined}>
              {(app) => (
                <>
                  <GroupPeoplePicker
                    members={[]}
                    selected={[]}
                    onToggle={() => undefined}
                    idPrefix="server-app-invite"
                    people={appPeople()}
                    taken={memberEmails()}
                    invite={{
                      chatName: () => props.server.name,
                      stateOf: (row) => app().store.stateOf(row),
                      onInvite: (row) => {
                        if (published()) void app().store.invite(row, panels.invite.role);
                      },
                      onUndo: (row) => void app().store.undo(row),
                      onCopyError: host.showCopyError,
                    }}
                  />
                  <ServerAppInviteList
                    store={app().store}
                    memberEmails={memberEmails()}
                    serverName={props.server.name}
                    role={panels.invite.role}
                    onCopyError={host.showCopyError}
                  />
                </>
              )}
            </Show>
            <ShareLinkChoices share={inviteShare} />
            <Show when={panels.invite.mode === "email" && !inviteBlocked() ? knownPeople() : undefined}>
              {(known) => (
                <>
                  <PersonSuggestionList
                    query={panels.invite.email}
                    known={known()}
                    members={memberEmails()}
                    disabled={!canInvite()}
                    onPick={(email) =>
                      setPanels((state) => {
                        state.invite.email = email;
                        state.invite.result = null;
                      })
                    }
                    onInvite={() => void createInvite()}
                  />
                  <Show when={!panels.invite.result}>
                    <Text variant="caption" tone="muted" class="server-settings-invite-hint">
                      {published() ? t("server.invite.emailHint") : t("people.publish.needed")}
                    </Text>
                  </Show>
                </>
              )}
            </Show>
            <Show when={panels.invite.mode === "perma" && !inviteBlocked()}>
              <Text variant="caption" tone="muted" class="server-settings-invite-hint">
                {t("server.invite.permaHint")}
              </Text>
            </Show>
            <Show when={inviteBlocked()}>
              <Text variant="caption" tone="muted" class="server-settings-invite-hint">
                {t("server.invite.full", { count: memberLimit() ?? DEFAULT_TEAM_MEMBER_LIMIT })}
              </Text>
            </Show>
            <Show when={panels.invite.showQr && !inviteUsed() && !inviteExpired() && panels.invite.result}>
              {(result) => (
                <div class="server-settings-invite-qr">
                  <QrCode value={result().inviteUrl} label={t("server.invite.qrLabel")} />
                  <Text variant="caption" tone="muted">
                    {t("server.invite.qrDescription")}
                  </Text>
                </div>
              )}
            </Show>
            <Show when={panels.invite.result && !panels.invite.result.permanent ? panels.invite.result : null}>
              {(result) => (
                <Alert class="server-settings-invite-result" tone="success" role="status">
                  <AlertIcon>
                    <Check />
                  </AlertIcon>
                  <AlertContent>
                    <AlertTitle>
                      {inviteUsed()
                        ? t("server.invite.accepted")
                        : inviteExpired()
                          ? t("server.invite.expired")
                          : result().email
                            ? t("server.invite.emailLinkReady", { email: result().email ?? "" })
                            : t("server.invite.linkReady")}
                    </AlertTitle>
                    <AlertDescription>
                      {inviteUsed()
                        ? t("server.invite.acceptedDescription")
                        : inviteExpired()
                          ? t("server.invite.expiredDescription")
                          : result().email
                            ? t("server.invite.emailLinkReadyDescription")
                            : t("server.invite.linkReadyDescription")}
                    </AlertDescription>
                  </AlertContent>
                </Alert>
              )}
            </Show>
          </Card>
        </SettingsSection>
      </SlidingTabs.Root>
    );
  }

  function memberRow(member: TeamPresenceMember) {
    return (
      <Item class="server-settings-member-row" data-disabled={member.disabled ? "" : undefined}>
        <ItemMedia>
          <TeamPersonAvatar member={member} />
        </ItemMedia>
        <ItemContent>
          <ItemTitle>{teamMemberName(member)}</ItemTitle>
          <Show when={memberContact(member)}>
            {(contact) => <ItemDescription class="server-settings-member-meta">{contact()}</ItemDescription>}
          </Show>
        </ItemContent>
        <ItemActions class="server-settings-member-actions">
          <Show when={member.role !== "owner"} fallback={<Badge variant="primary-light">{t(ROLE_LABELS.owner)}</Badge>}>
            <Show
              when={
                canManage() && actionsAvailable() && !member.disabled && member.role !== "owner" ? member.role : null
              }
              fallback={
                <Text variant="label-sm" tone="secondary">
                  {t(ROLE_LABELS[member.role])}
                </Text>
              }
            >
              {(serverRole) => (
                <MemberRoleMenu
                  memberId={member.id}
                  memberName={teamMemberName(member)}
                  serverRole={serverRole()}
                  roles={roles.roles()}
                  disabled={Boolean(busy())}
                  mount={host.menuMount()}
                  onServerRole={(role, trigger) => {
                    trigger.focus({ preventScroll: true });
                    setPanels((state) => {
                      state.members.roleChange = { memberId: member.id, role };
                    });
                  }}
                  onToggleRole={(roleId, on) => roles.setMemberRole(roleId, member.id, on)}
                />
              )}
            </Show>
            <Show when={canManage() && actionsAvailable()}>
              <MemberActionsMenu
                member={member}
                mount={host.menuMount()}
                onRemove={(trigger) => {
                  trigger.focus({ preventScroll: true });
                  setPanels((state) => {
                    state.members.removeId = member.id;
                  });
                }}
              />
            </Show>
          </Show>
        </ItemActions>
      </Item>
    );
  }

  function inviteRow(invite: TeamInviteSummary, action: JSX.Element) {
    return (
      <Item class="server-settings-invite-row">
        <ItemContent>
          <ItemTitle>
            {invite.email ?? (invite.permanent ? t("server.invite.permanentLink") : t("server.invite.privateLink"))}
          </ItemTitle>
          <ItemDescription>
            {t(ROLE_LABELS[invite.role])} ·{" "}
            {invite.permanent
              ? t("server.invite.neverExpires", { count: invite.useCount })
              : t("server.invite.expires", {
                  date: format.date(new Date(invite.expiresAt), {
                    month: "short",
                    day: "numeric",
                    hour: "2-digit",
                    minute: "2-digit",
                  }),
                })}
          </ItemDescription>
        </ItemContent>
        <ItemActions>{action}</ItemActions>
      </Item>
    );
  }

  function pendingInvites() {
    return (
      <SettingsSection
        title={t("server.invite.pendingTitle")}
        actions={
          <Show when={activeInvites().length > 0}>
            <Text variant="caption" tone="muted">
              {t("server.invite.pendingCount", { total: activeInvites().length })}
            </Text>
          </Show>
        }
      >
        <ItemGroup class="settings-modal-card server-settings-invites-list">
          <Show
            when={activeInvites().length > 0}
            fallback={
              <ServerInvitesEmpty
                samples={sampleInvites()}
                row={(invite) =>
                  inviteRow(
                    invite,
                    <span class={buttonVariants({ size: "sm", variant: "destructive-ghost" })}>
                      {t("server.invite.revoke")}
                    </span>,
                  )
                }
                disabled={!published() || inviteBlocked()}
                onInvite={startLinkInvite}
              />
            }
          >
            <For each={activeInvites()}>
              {(invite) =>
                inviteRow(
                  invite,
                  <Button
                    type="button"
                    size="sm"
                    variant="destructive-ghost"
                    disabled={!actionsAvailable() || Boolean(busy())}
                    onClick={() =>
                      setPanels((state) => {
                        state.members.revokeInviteId = invite.id;
                      })
                    }
                  >
                    {t("server.invite.revoke")}
                  </Button>,
                )
              }
            </For>
          </Show>
        </ItemGroup>
      </SettingsSection>
    );
  }

  function ConfirmDialogs() {
    return (
      <>
        <RemoveDialog />
        <RoleDialog />
        <RevokeInviteDialog />
      </>
    );
  }

  function RoleDialog() {
    return (
      <Show when={roleChange()}>
        {(change) => (
          <ConfirmDialog
            open
            tone="default"
            initialFocus="cancel"
            pending={busy() === `member:${change().member.id}`}
            title={t(change().role === "admin" ? "server.members.makeAdminTitle" : "server.members.makeMemberTitle", {
              name: teamMemberName(change().member),
            })}
            description={t("server.members.roleChangeDescription", { name: teamMemberName(change().member) })}
            confirmLabel={t(change().role === "admin" ? "server.members.makeAdmin" : "server.members.makeMember")}
            onCancel={() =>
              setPanels((state) => {
                state.members.roleChange = null;
              })
            }
            onConfirm={async () => {
              const { member, role } = change();
              await run(`member:${member.id}`, async () => {
                await props.onUpdateMember({ memberId: member.id, role });
                setPanels((state) => {
                  state.members.roleChange = null;
                });
              });
            }}
          />
        )}
      </Show>
    );
  }

  function RevokeInviteDialog() {
    return (
      <Show when={revokeInvite()}>
        {(invite) => (
          <ConfirmDialog
            open
            initialFocus="cancel"
            pending={busy() === `invite:${invite().id}`}
            title={t("server.invite.revokeTitle")}
            description={t("server.invite.revokeDescription")}
            confirmLabel={t("server.invite.revoke")}
            onCancel={() =>
              setPanels((state) => {
                state.members.revokeInviteId = null;
              })
            }
            onConfirm={async () => {
              const id = invite().id;
              await run(`invite:${id}`, async () => {
                await props.onRevokeInvite(id);
                setPanels((state) => {
                  state.members.revokeInviteId = null;
                });
              });
            }}
          />
        )}
      </Show>
    );
  }

  function RemoveDialog() {
    const keepId = createUniqueId();
    return (
      <Show when={removeMember()}>
        {(member) => {
          const name = () => teamMemberName(member());
          const guestChats = () => panels.members.removeGuestChats;
          const count = () => guestChats()?.length ?? 0;
          const keeps = () => local() && count() > 0 && panels.members.removeKeepChats;
          return (
            <ConfirmDialog
              open
              initialFocus="cancel"
              pending={busy() === `remove:${member().id}`}
              title={t("server.members.removeTitle", { name: name() })}
              description={t("server.members.removeDescription", { name: name() })}
              confirmLabel={t("server.members.remove")}
              pendingLabel={t("common.removing")}
              onCancel={() =>
                setPanels((state) => {
                  state.members.removeId = null;
                })
              }
              onConfirm={async () => {
                const keepChats = keeps();
                await run(`remove:${member().id}`, async () => {
                  await props.onRemoveMember(member().id, { keepChats });
                  setPanels((state) => {
                    state.members.removeId = null;
                  });
                });
              }}
            >
              <div class="server-settings-remove-member-chats">
                <Show
                  when={count() > 0}
                  fallback={
                    <Show when={guestChats() === null}>
                      <Text variant="body-sm" tone="secondary">
                        {t("server.members.removeGuestChatsUnknown", { name: name() })}
                      </Text>
                    </Show>
                  }
                >
                  <Text variant="body-sm" tone="secondary">
                    {t(keeps() ? "server.members.removeGuestChatsKept" : "server.members.removeGuestChats", {
                      name: name(),
                      count: count(),
                      chats: removeGuestChatNames(),
                    })}
                  </Text>
                  <Show when={local()}>
                    <div class="server-settings-remove-member-keep">
                      <Checkbox
                        id={keepId}
                        checked={panels.members.removeKeepChats}
                        onChange={(event) => {
                          const checked = event.currentTarget.checked;
                          setPanels((state) => {
                            state.members.removeKeepChats = checked;
                          });
                        }}
                      />
                      <label for={keepId}>
                        {t("server.members.removeKeepChats", { name: name(), count: count() })}
                      </label>
                    </div>
                  </Show>
                </Show>
              </div>
            </ConfirmDialog>
          );
        }}
      </Show>
    );
  }

  return { Panel, ConfirmDialogs, resetForServer };
}

function MemberActionsMenu(props: {
  member: TeamPresenceMember;
  mount: HTMLElement | undefined;
  onRemove: (trigger: HTMLElement) => void;
}) {
  const { t } = useText();
  const name = () => teamMemberName(props.member);
  let triggerElement: HTMLElement | undefined;
  return (
    <DropdownMenu.Root placement="bottom-end" gutter={4} modal={false}>
      <DropdownMenu.Trigger
        ref={(element) => (triggerElement = element)}
        class={`${buttonVariants({ variant: "ghost", size: "icon-sm" })} ui-icon-button server-settings-member-menu-trigger`}
        aria-label={t("server.members.actionsFor", { name: name() })}
      >
        <Ellipsis aria-hidden="true" />
      </DropdownMenu.Trigger>
      <DropdownMenu.Portal mount={props.mount ?? document.body}>
        <DropdownMenu.Content class="server-settings-member-menu">
          <DropdownMenu.Item
            class="ui-action-menu-danger"
            onSelect={() => triggerElement && props.onRemove(triggerElement)}
          >
            <Trash2 aria-hidden="true" />
            {t("server.members.remove")}
          </DropdownMenu.Item>
        </DropdownMenu.Content>
      </DropdownMenu.Portal>
    </DropdownMenu.Root>
  );
}

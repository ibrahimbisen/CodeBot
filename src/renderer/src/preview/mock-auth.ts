import {
  type AccountSession,
  type CentralAuthState,
  type CentralAuthUser,
  type CodeBotDesktopApi,
  type CompanySignInSettings,
  DEFAULT_ACCOUNT_SERVICE_URL,
  type MobileConnectLink,
} from "@codebot/contracts/ipc";
import type { OwnerTransfer } from "@codebot/contracts/owner-transfer";
import { sourceText } from "@codebot/i18n/source";
import { clone, type Listener, type MockRuntime } from "./mock-support";

export interface MockAuthOptions {
  authState?: CentralAuthState;
  incomingOwnerTransfers?: OwnerTransfer[];
}

export function createMockAuth(options: MockAuthOptions, { emit }: MockRuntime) {
  const defaultAuthState: CentralAuthState = {
    status: "signed_in",
    user: {
      id: "user-1",
      email: "person@example.com",
      name: "Norbert",
      avatarUrl: null,
    },
  };
  let authState = clone<CentralAuthState>(options.authState ?? defaultAuthState);
  let mobileConnectLink: MobileConnectLink | null = null;
  let serviceUrl: string = DEFAULT_ACCOUNT_SERVICE_URL;
  let accountSessions: AccountSession[] = [
    {
      sessionId: "22222222-2222-4222-8222-222222222222",
      name: "This desktop",
      kind: "desktop",
      current: true,
      connectedAt: Date.now() - 86_400_000,
      lastActiveAt: Date.now(),
    },
    {
      sessionId: "33333333-3333-4333-8333-333333333333",
      name: "Desktop",
      kind: "desktop",
      current: false,
      connectedAt: Date.now() - 172_800_000,
      lastActiveAt: Date.now() - 3_600_000,
    },
    {
      sessionId: "44444444-4444-4444-8444-444444444444",
      name: "Research server",
      kind: "desktop",
      current: false,
      connectedAt: Date.now() - 259_200_000,
      lastActiveAt: Date.now() - 300_000,
      hostedServer: true,
    },
    {
      sessionId: "11111111-1111-4111-8111-111111111111",
      name: "Norbert’s iPhone",
      kind: "mobile",
      current: false,
      connectedAt: Date.now() - 86_400_000,
      lastActiveAt: Date.now() - 60_000,
    },
  ];
  let companySignIn: CompanySignInSettings = {
    redirectUri: "https://api.codebot.example/v1/auth/company/callback",
    scimUrl: "https://api.codebot.example/scim/v2",
    domainRecord: { name: "_codebot", value: "codebot-domain=preview" },
    domainCheck: false,
    connection: null,
  };
  let incomingOwnerTransfers = clone(options.incomingOwnerTransfers ?? []);
  const authListeners = new Set<Listener<CentralAuthState>>();
  function emitAuthState(state: CentralAuthState): void {
    authState = clone(state);
    emit(authListeners, state);
  }

  const auth: CodeBotDesktopApi["auth"] = {
    getState: async () => clone(authState),
    retry: async () => clone(authState),
    signIn: async () => {
      const user: CentralAuthUser = {
        id: "user-1",
        email: "person@example.com",
        name: "Norbert",
        avatarUrl: null,
      };
      emitAuthState({ status: "signed_in", user });
      return clone(authState);
    },
    passwordSignIn: async (input) => {
      if (input.password !== "password") return { ok: false, problem: "wrong_password" };
      const user: CentralAuthUser = {
        id: "user-1",
        email: input.email,
        name: input.name?.trim() || null,
        avatarUrl: null,
      };
      emitAuthState({ status: "signed_in", user });
      return { ok: true, state: clone(authState) };
    },
    cancelSignIn: async () => {
      emitAuthState({ status: "signed_out" });
      return clone(authState);
    },
    getServiceSettings: async () => ({ url: serviceUrl, fixedByEnvironment: false }),
    setServiceUrl: async (url) => {
      serviceUrl = url ?? DEFAULT_ACCOUNT_SERVICE_URL;
      return { url: serviceUrl, fixedByEnvironment: false };
    },
    checkServiceUrl: async (input) => {
      const address = input.trim();
      if (address === "") throw new Error(sourceText("error.auth.accountServiceAddressInvalid"));
      const url = address.includes("://") ? address : `https://${address}`;
      return { url: new URL(url).origin, providerName: null, canCreateAccount: true, passwordSignIn: true };
    },
    updateName: async (name) => {
      if (authState.status !== "signed_in") return clone(authState);
      authState = { ...authState, user: { ...authState.user, name } };
      emitAuthState(authState);
      return clone(authState);
    },
    updateAvatar: async (image) => {
      if (authState.status !== "signed_in") return clone(authState);
      const avatarUrl = image
        ? `data:${image.mimeType};base64,${btoa(Array.from(image.bytes, (byte) => String.fromCharCode(byte)).join(""))}`
        : null;
      authState = { ...authState, user: { ...authState.user, avatarUrl } };
      emitAuthState(authState);
      return clone(authState);
    },
    updateChatColor: async (chatColor) => {
      if (authState.status !== "signed_in") return clone(authState);
      authState = { ...authState, user: { ...authState.user, chatColor } };
      emitAuthState(authState);
      return clone(authState);
    },
    createMobileConnect: async () => ({
      qrData:
        "codebot://mobile-connect?api=https%3A%2F%2Fapi.codebot.example&ticket=preview-mobile-ticket_1234567890abcdef",
      expiresAt: Date.now() + 120_000,
    }),
    cancelMobileConnect: async () => undefined,
    getMobileConnectLink: async () => clone(mobileConnectLink),
    createMobileConnectLink: async () => {
      mobileConnectLink = {
        url: `codebot://mobile-connect?api=https%3A%2F%2Fapi.codebot.example&ticket=preview-mobile-link_${crypto.randomUUID().replaceAll("-", "")}`,
        createdAt: Date.now(),
      };
      return clone(mobileConnectLink);
    },
    revokeMobileConnectLink: async () => {
      mobileConnectLink = null;
    },
    listMobileConnectedDevices: async () =>
      accountSessions
        .filter((session) => session.kind === "mobile")
        .map((session) => ({
          sessionId: session.sessionId,
          name: session.name,
          platform: "ios",
          connectedAt: session.connectedAt,
          lastActiveAt: session.lastActiveAt,
          via: "code",
        })),
    revokeMobileConnectedDevice: async (sessionId) => {
      accountSessions = accountSessions.filter(
        (session) => session.kind !== "mobile" || session.sessionId !== sessionId,
      );
    },
    listAccountSessions: async () => clone(accountSessions),
    revokeAccountSession: async (sessionId) => {
      accountSessions = accountSessions.filter((session) => session.sessionId !== sessionId);
    },
    logout: async () => {
      authState = { status: "signed_out" };
      emitAuthState(authState);
      return clone(authState);
    },
    getCompanySignIn: async () => clone(companySignIn),
    testCompanySignIn: async (input) => {
      companySignIn = {
        ...companySignIn,
        connection: {
          issuer: input.issuer,
          clientId: input.clientId,
          domains: input.domains,
          enabled: companySignIn.connection?.enabled ?? false,
          testedAt: Date.now(),
          scimTokenCreatedAt: companySignIn.connection?.scimTokenCreatedAt ?? null,
        },
      };
      return { email: `admin@${input.domains[0] ?? "example.com"}` };
    },
    cancelCompanySignInTest: async () => undefined,
    setCompanySignInEnabled: async ({ enabled }) => {
      if (companySignIn.connection) {
        companySignIn = { ...companySignIn, connection: { ...companySignIn.connection, enabled } };
      }
      return clone(companySignIn);
    },
    removeCompanySignIn: async () => {
      companySignIn = { ...companySignIn, connection: null };
      return clone(companySignIn);
    },
    createCompanySignInScimToken: async () => {
      const createdAt = Date.now();
      if (companySignIn.connection) {
        companySignIn = {
          ...companySignIn,
          connection: { ...companySignIn.connection, scimTokenCreatedAt: createdAt },
        };
      }
      return { token: `obscim_${crypto.randomUUID().replaceAll("-", "")}`, createdAt };
    },
    revokeCompanySignInScimToken: async () => {
      if (companySignIn.connection) {
        companySignIn = { ...companySignIn, connection: { ...companySignIn.connection, scimTokenCreatedAt: null } };
      }
      return clone(companySignIn);
    },
    listOwnerTransfers: async () => clone(incomingOwnerTransfers),
    acceptOwnerTransfer: async (transferId) => {
      const transfer = incomingOwnerTransfers.find((candidate) => candidate.transferId === transferId);
      if (!transfer) throw new Error(sourceText("error.remote.ownerTransferInvalid"));
      incomingOwnerTransfers = incomingOwnerTransfers.filter((candidate) => candidate.transferId !== transferId);
      return { hostId: transfer.hostId, hostName: transfer.hostName };
    },
    declineOwnerTransfer: async (transferId) => {
      incomingOwnerTransfers = incomingOwnerTransfers.filter((candidate) => candidate.transferId !== transferId);
    },
    onEvent: (listener) => {
      authListeners.add(listener);
      return () => authListeners.delete(listener);
    },
    onOwnerTransfersChanged: () => () => undefined,
    createServerClaim: async () => ({ claim: "preview-claim-0123456789abcdef", expiresAt: Date.now() + 15 * 60_000 }),
    refreshServers: async () => undefined,
  };

  return {
    auth,
    emitAuthState,
    dispose: () => authListeners.clear(),
  };
}

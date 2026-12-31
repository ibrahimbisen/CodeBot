// Own accounts of the account service (no identity provider): create an account and sign in with an email
// address and a password on the pages of the service, in the app flow (loopback redirect) and the device flow.
import { join } from "node:path";
import {
  type AccountService,
  api,
  browserGet,
  browserPost,
  Checks,
  clientState,
  closeAll,
  errorCode,
  freePort,
  hiddenField,
  loopbackReceiver,
  objectField,
  pkcePair,
  ROOT,
  startAccountService,
  textField,
} from "./account-e2e-support";

const checks = new Checks();
const ADMIN_ENTRY = join(ROOT, "apps/auth-api/src/bun/admin.ts");
const PASSWORD = "e2e-own-password-7c1d";
const services: AccountService[] = [];

async function startOwnLogin(
  service: AccountService,
  redirectUri: string,
  screen?: "create-account",
): Promise<{ authorizationUrl: string; state: string; verifier: string }> {
  const pkce = pkcePair();
  const state = clientState();
  const started = await api(service.origin, "/v1/auth/oidc/start", {
    body: { redirectUri, codeChallenge: pkce.challenge, state, ...(screen ? { screen } : {}) },
  });
  return { authorizationUrl: textField(started.body, "authorizationUrl"), state, verifier: pkce.verifier };
}

function formFields(html: string): { state: string; screen: string } {
  return { state: hiddenField(html, "state") ?? "", screen: hiddenField(html, "screen") ?? "" };
}

async function run(): Promise<void> {
  const port = await freePort();
  const service = await startAccountService({ port, provider: null, clientId: "", clientSecret: "" });
  services.push(service);
  const receiver = await loopbackReceiver();
  try {
    const config = await api(service.origin, "/v1/auth/config");
    const login = objectField(config.body, "login");
    checks.add(
      "config: own accounts with sign-up and no provider name",
      login?.kind === "password" && login.providerName === null && login.signUp === true,
      config.body,
    );

    const created = await startOwnLogin(service, receiver.redirectUri, "create-account");
    const createUrl = new URL(created.authorizationUrl);
    checks.add(
      "start: the sign-in page is a page of the service",
      createUrl.origin === service.origin &&
        createUrl.pathname === "/login" &&
        createUrl.searchParams.get("screen") === "create-account",
      created.authorizationUrl,
    );
    const page = await browserGet(created.authorizationUrl);
    const csp = await fetch(created.authorizationUrl).then((response) =>
      response.headers.get("Content-Security-Policy"),
    );
    checks.add(
      "create page: form and loopback form target",
      page.status === 200 &&
        page.html.includes("Create a CodeBot account") &&
        (csp ?? "").includes("http://127.0.0.1:*") &&
        !page.html.includes("Nextcloud"),
    );
    const fields = formFields(page.html);
    const email = `e2e-${Date.now()}@example.com`;
    const short = await browserPost(`${service.origin}/login`, {
      ...fields,
      email,
      password: "short",
      passwordAgain: "short",
      name: "",
    });
    checks.add("create: a short password is refused", short.status === 400 && short.html.includes("at least 8"));
    const mismatch = await browserPost(`${service.origin}/login`, {
      ...fields,
      email,
      password: PASSWORD,
      passwordAgain: `${PASSWORD}x`,
      name: "",
    });
    checks.add("create: two different passwords are refused", mismatch.status === 400);
    const made = await browserPost(`${service.origin}/login`, {
      ...fields,
      email: email.toUpperCase(),
      password: PASSWORD,
      passwordAgain: PASSWORD,
      name: "E2E Person",
    });
    checks.add(
      "create: redirect to the app",
      made.status === 302 && (made.location ?? "").startsWith(receiver.redirectUri),
    );
    await fetch(made.location ?? "");
    const returned = await receiver.next();
    checks.add("create: the state comes back", returned.get("state") === created.state);
    const exchanged = await api(service.origin, "/v1/auth/oidc/exchange", {
      body: { code: returned.get("code") ?? "", codeVerifier: created.verifier },
    });
    const token = textField(exchanged.body, "sessionToken");
    const me = await api(service.origin, "/v1/me", { token });
    const user = me.body;
    checks.add(
      "create: session works and the account has the email and the name",
      exchanged.status === 200 &&
        me.status === 200 &&
        JSON.stringify(user).includes(email) &&
        JSON.stringify(user).includes("E2E Person"),
      me.body,
    );
    const replay = await browserPost(`${service.origin}/login`, {
      ...fields,
      email,
      password: PASSWORD,
      passwordAgain: PASSWORD,
      name: "",
    });
    checks.add("create: a used sign-in page cannot be used again", replay.status === 400);

    const again = await startOwnLogin(service, receiver.redirectUri, "create-account");
    const taken = await browserPost(`${service.origin}/login`, {
      ...formFields((await browserGet(again.authorizationUrl)).html),
      email,
      password: PASSWORD,
      passwordAgain: PASSWORD,
      name: "",
    });
    checks.add("create: the same email address is refused", taken.status === 409);

    const signIn = await startOwnLogin(service, receiver.redirectUri);
    const signInPage = await browserGet(signIn.authorizationUrl);
    checks.add(
      "sign-in page: form with a link to create an account",
      signInPage.status === 200 &&
        signInPage.html.includes("Sign in to CodeBot") &&
        signInPage.html.includes("Create an account"),
    );
    const wrong = await browserPost(`${service.origin}/login`, {
      ...formFields(signInPage.html),
      email,
      password: "not-the-password",
    });
    checks.add("sign in: a wrong password is refused", wrong.status === 400 && wrong.html.includes("not correct"));
    const unknown = await browserPost(`${service.origin}/login`, {
      ...formFields(signInPage.html),
      email: "nobody@example.com",
      password: PASSWORD,
    });
    checks.add(
      "sign in: an unknown email address gets the same answer",
      unknown.status === 400 && unknown.html.includes("not correct"),
    );
    const right = await browserPost(`${service.origin}/login`, {
      ...formFields(signInPage.html),
      email,
      password: PASSWORD,
    });
    await fetch(right.location ?? "");
    const signedParams = await receiver.next();
    const second = await api(service.origin, "/v1/auth/oidc/exchange", {
      body: { code: signedParams.get("code") ?? "", codeVerifier: signIn.verifier },
    });
    const secondUser = objectField(second.body, "user");
    const firstUser = objectField(exchanged.body, "user");
    checks.add(
      "sign in: the same account",
      second.status === 200 && secondUser?.id === firstUser?.id && typeof secondUser?.id === "string",
    );

    const device = await api(service.origin, "/v1/auth/device/start", { body: { deviceName: "E2E phone" } });
    const deviceCode = textField(device.body, "deviceCode");
    const devicePage = await browserPost(`${service.origin}/device`, { code: textField(device.body, "userCode") });
    const deviceLogin = await browserGet(new URL(devicePage.location ?? "", service.origin).toString());
    const deviceSigned = await browserPost(`${service.origin}/login`, {
      ...formFields(deviceLogin.html),
      email,
      password: PASSWORD,
    });
    const approval = hiddenField(deviceSigned.html, "approval") ?? "";
    await browserPost(`${service.origin}/device/decision`, { approval, decision: "allow" });
    await new Promise((done) => setTimeout(done, 5_000));
    const polled = await api(service.origin, "/v1/auth/device/poll", { body: { deviceCode } });
    checks.add(
      "device flow: sign in on the page of the service",
      deviceSigned.status === 200 && polled.status === 200 && textField(polled.body, "sessionToken") !== "",
      { status: polled.status, error: errorCode(polled) },
    );
    const inApp = objectField(login, "inApp");
    checks.add(
      "config: in-app sign-in and sign-up addresses",
      inApp?.signIn === "/v1/auth/password/sign-in" && inApp.signUp === "/v1/auth/password/sign-up",
      config.body,
    );
    const appEmail = `e2e-app-${Date.now()}@example.com`;
    const appCreated = await api(service.origin, "/v1/auth/password/sign-up", {
      body: { email: appEmail, password: PASSWORD, name: "App Person" },
    });
    const appMe = await api(service.origin, "/v1/me", { token: textField(appCreated.body, "sessionToken") });
    checks.add(
      "in-app sign-up: a session for the new account",
      appCreated.status === 200 && appMe.status === 200 && JSON.stringify(appMe.body).includes(appEmail),
      { status: appCreated.status, error: errorCode(appCreated) },
    );
    const appTaken = await api(service.origin, "/v1/auth/password/sign-up", {
      body: { email: appEmail, password: PASSWORD },
    });
    checks.add(
      "in-app sign-up: the same email is refused",
      appTaken.status === 409 && errorCode(appTaken) === "email_taken",
    );
    const appShort = await api(service.origin, "/v1/auth/password/sign-up", {
      body: { email: `x-${appEmail}`, password: "short" },
    });
    checks.add("in-app sign-up: a short password is refused", errorCode(appShort) === "password_short");
    const appWrong = await api(service.origin, "/v1/auth/password/sign-in", {
      body: { email: appEmail, password: "not-the-password" },
    });
    checks.add(
      "in-app sign-in: a wrong password is refused",
      appWrong.status === 401 && errorCode(appWrong) === "wrong_password",
    );
    const appSigned = await api(service.origin, "/v1/auth/password/sign-in", {
      body: { email: appEmail.toUpperCase(), password: PASSWORD },
    });
    const appUserId = objectField(appCreated.body, "user")?.id;
    checks.add(
      "in-app sign-in: a session for the same account",
      appSigned.status === 200 &&
        typeof appUserId === "string" &&
        objectField(appSigned.body, "user")?.id === appUserId,
      { status: appSigned.status, error: errorCode(appSigned) },
    );
    const appPlain = await api(service.origin, "/v1/auth/password/sign-in", {
      body: { email: appEmail, password: PASSWORD },
      headers: { "X-Forwarded-Proto": "http" },
    });
    checks.add("in-app sign-in: plain HTTP is refused", errorCode(appPlain) === "https_required");
    const appDevice = { deviceId: crypto.randomUUID(), deviceName: "Chrome extension", platform: "unknown" };
    const deviceSignIn = await api(service.origin, "/v1/auth/password/sign-in", {
      body: { email: appEmail, password: PASSWORD, ...appDevice },
    });
    const deviceToken = textField(deviceSignIn.body, "sessionToken");
    const deviceSession = await api(service.origin, "/v1/mobile-auth/session", { token: deviceToken });
    const deviceHosts = await api(service.origin, "/v2/remote/hosts", { token: deviceToken });
    const plainSession = await api(service.origin, "/v1/mobile-auth/session", {
      token: textField(appSigned.body, "sessionToken"),
    });
    checks.add(
      "in-app sign-in with a device: a mobile session that lists the computers",
      deviceSignIn.status === 200 && deviceSession.status === 200 && deviceHosts.status === 200,
      { signIn: deviceSignIn.status, session: deviceSession.status, hosts: deviceHosts.status },
    );
    checks.add("in-app sign-in without a device: no mobile session", plainSession.status === 401, plainSession.status);
    const deviceAgain = await api(service.origin, "/v1/auth/password/sign-in", {
      body: { email: appEmail, password: PASSWORD, ...appDevice },
    });
    const replaced = await api(service.origin, "/v1/mobile-auth/session", { token: deviceToken });
    checks.add(
      "in-app sign-in with a device: a new sign-in of the same device ends the old session",
      deviceAgain.status === 200 && replaced.status === 401,
      replaced.status,
    );
    const badDevice = await api(service.origin, "/v1/auth/password/sign-in", {
      body: { email: appEmail, password: PASSWORD, deviceId: "x", deviceName: "y", platform: "unknown" },
    });
    checks.add(
      "in-app sign-in: a device that is not valid is refused",
      errorCode(badDevice) === "invalid_mobile_device",
    );
    const leaked = service.logs.some((line) => line.includes(PASSWORD));
    checks.add("logs: no password", !leaked);

    const admin = (args: string[], input?: string) => {
      const child = Bun.spawnSync(["bun", "--no-env-file", ADMIN_ENTRY, ...args], {
        env: { ...process.env, ACCOUNT_DATA_DIR: service.dataDir },
        ...(input === undefined ? {} : { stdin: new TextEncoder().encode(input) }),
      });
      return { code: child.exitCode, out: `${child.stdout.toString()}${child.stderr.toString()}` };
    };
    const reset = admin(["set-password", "--email", email], "e2e-new-password-9f\n");
    const resetLogin = await startOwnLogin(service, receiver.redirectUri);
    const withNew = await browserPost(`${service.origin}/login`, {
      ...formFields((await browserGet(resetLogin.authorizationUrl)).html),
      email,
      password: "e2e-new-password-9f",
    });
    if (withNew.location) await fetch(withNew.location);
    if (withNew.status === 302) await receiver.next();
    checks.add("admin: set-password changes the password", reset.code === 0 && withNew.status === 302, reset.out);
    const removed = admin(["delete-account", "--email", email]);
    const afterDelete = await api(service.origin, "/v1/me", { token });
    checks.add(
      "admin: delete-account removes the account and its sessions",
      removed.code === 0 && afterDelete.status === 401,
      { out: removed.out, status: afterDelete.status },
    );
  } finally {
    await receiver.close();
  }
}

await checks.scenario("own accounts", run);
await closeAll({ services });
const passed = await checks.writeReport("account-own-login");
process.exit(passed ? 0 : 1);

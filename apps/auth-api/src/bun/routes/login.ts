import { isString } from "@codebot/contracts/runtime-values";
import { Effect, Result } from "effect";
import { runApiEffect, runApiResponse } from "../../server/effect-runtime";
import { readJsonObject, readRequestBytes } from "../../server/json-body";
import type { MobileAuthDeviceIdentity } from "../../server/types";
import { apiError, json } from "../http/responses";
import type { RouteHandler, Router } from "../http/router";
import {
  CALLBACK_PATH,
  type CallbackResult,
  DEVICE_PATH,
  LoginError,
  type LoginScreen,
  type LoginService,
  OWN_LOGIN_PATH,
  type OwnLoginProblem,
  PASSWORD_MIN_LENGTH,
} from "../login/login-service";
import {
  deviceApprovalPage,
  deviceCodePage,
  deviceDecisionPage,
  htmlResponse,
  loginFailedPage,
  ownLoginPage,
} from "../login/pages";
import type { AccountServices } from "../services";

const FORM_BODY_LIMIT = 4 * 1024;
const PASSWORD_LOGIN_BODY_LIMIT = 4 * 1024;

const PASSWORD_PROBLEM_STATUS: Record<OwnLoginProblem, number> = {
  wrong_password: 401,
  email_invalid: 400,
  email_taken: 409,
  password_short: 400,
  password_long: 400,
  password_mismatch: 400,
  name_invalid: 400,
  sign_up_closed: 403,
  rate_limited: 429,
};

const PASSWORD_PROBLEM_MESSAGE: Record<OwnLoginProblem, string> = {
  wrong_password: "The email or password is wrong.",
  email_invalid: "Enter a valid email address.",
  email_taken: "An account with this email already exists. Sign in instead.",
  password_short: `Use at least ${PASSWORD_MIN_LENGTH} characters for the password.`,
  password_long: "The password is too long.",
  password_mismatch: "The passwords are not the same.",
  name_invalid: "The name is not valid.",
  sign_up_closed: "This server does not let new users create an account.",
  rate_limited: "Too many sign-in attempts. Try again later.",
};

function plainHttpRequest(request: Request): boolean {
  return request.headers.get("X-Forwarded-Proto")?.split(",")[0]?.trim().toLowerCase() === "http";
}

// The sign-in form ends with a redirect to the loopback address of the app or to the app link. form-action
// applies to that redirect too.
const OWN_FORM_TARGETS = ["http://127.0.0.1:*", "codebot:"];

function loginScreen(value: unknown): LoginScreen {
  return value === "create-account" ? "create-account" : "sign-in";
}

function mobileDevice(body: {
  readonly deviceId?: unknown;
  readonly deviceName?: unknown;
  readonly platform?: unknown;
}): MobileAuthDeviceIdentity | null | "invalid" {
  const { deviceId, deviceName, platform } = body;
  if (deviceId === undefined && deviceName === undefined && platform === undefined) return null;
  if (!isString(deviceId) || !isString(deviceName)) return "invalid";
  if (platform !== "ios" && platform !== "android" && platform !== "unknown") return "invalid";
  return { id: deviceId, name: deviceName, platform };
}

const readForm = Effect.fn("LoginRoutes.readForm")(function* (request: Request) {
  const contentType = request.headers.get("Content-Type") ?? "";
  if (!contentType.toLowerCase().startsWith("application/x-www-form-urlencoded")) return new URLSearchParams();
  const bytes = yield* readRequestBytes(request, FORM_BODY_LIMIT);
  return new URLSearchParams(new TextDecoder().decode(bytes));
});

export function registerLoginRoutes(router: Router, services: AccountServices, login: LoginService): void {
  const failure = (error: unknown): Response => {
    if (error instanceof LoginError) {
      const response = apiError(error.status, error.code, error.message);
      if (error.retryAfterSeconds !== undefined) response.headers.set("Retry-After", String(error.retryAfterSeconds));
      return response;
    }
    return services.respondToError(error);
  };
  const providerOrigins = async (): Promise<string[]> => {
    const origin = await runApiEffect(login.providerOrigin());
    return origin ? [origin] : [];
  };

  const callbackResponse = (result: CallbackResult): Response => {
    if (result.kind === "redirect") {
      return new Response(null, {
        status: 302,
        headers: { Location: result.location, "Cache-Control": "no-store", "Referrer-Policy": "no-referrer" },
      });
    }
    if (result.kind === "approval") return htmlResponse(deviceApprovalPage(result), 200);
    return htmlResponse(loginFailedPage({ providerName: login.signInName, code: result.code }), 400);
  };

  router.get("/v1/auth/config", () =>
    json({
      login: login.ownAccounts
        ? {
            kind: "password",
            providerName: null,
            signUp: login.signUp,
            inApp: { signIn: "/v1/auth/password/sign-in", signUp: login.signUp ? "/v1/auth/password/sign-up" : null },
            passwordMinLength: PASSWORD_MIN_LENGTH,
          }
        : { kind: "oidc", providerName: login.providerName },
    }),
  );

  router.post("/v1/auth/oidc/start", ({ request, sourceIp }) =>
    runApiResponse(
      Effect.gen(function* () {
        const body = yield* readJsonObject(request);
        if (!isString(body.redirectUri) || !isString(body.codeChallenge) || !isString(body.state)) {
          return apiError(400, "invalid_login_request", "The sign-in request is not valid.");
        }
        return json(
          yield* login.start({
            redirectUri: body.redirectUri,
            codeChallenge: body.codeChallenge,
            state: body.state,
            sourceIp,
            screen: loginScreen(body.screen),
          }),
        );
      }),
      failure,
    ),
  );

  const passwordLogin =
    (screen: LoginScreen): RouteHandler =>
    ({ request, sourceIp }) =>
      runApiResponse(
        Effect.gen(function* () {
          if (plainHttpRequest(request)) {
            return apiError(400, "https_required", "Send the sign-in over HTTPS.");
          }
          const body = yield* readJsonObject(request, PASSWORD_LOGIN_BODY_LIMIT);
          const name = body.name ?? "";
          if (!isString(body.email) || !isString(body.password) || !isString(name)) {
            return apiError(400, "invalid_login_request", "The sign-in request is not valid.");
          }
          const device = mobileDevice(body);
          if (device === "invalid") return apiError(400, "invalid_mobile_device", "The mobile device is not valid.");
          const result = yield* login.passwordLogin({
            screen,
            email: body.email,
            password: body.password,
            name,
            sourceIp,
            ...(device ? { device } : {}),
          });
          if (typeof result !== "string") return json(result);
          return apiError(PASSWORD_PROBLEM_STATUS[result], result, PASSWORD_PROBLEM_MESSAGE[result]);
        }),
        failure,
      );

  if (login.ownAccounts) {
    router.post("/v1/auth/password/sign-in", passwordLogin("sign-in"));
    router.post("/v1/auth/password/sign-up", passwordLogin("create-account"));
  }

  router.get(CALLBACK_PATH, ({ url }) =>
    runApiResponse(
      Effect.gen(function* () {
        return callbackResponse(yield* login.finish(url.searchParams));
      }),
      failure,
    ),
  );

  router.post("/v1/auth/oidc/exchange", ({ request, sourceIp }) =>
    runApiResponse(
      Effect.gen(function* () {
        const body = yield* readJsonObject(request);
        if (!isString(body.code) || !isString(body.codeVerifier)) {
          return apiError(400, "invalid_login_code", "The sign-in did not finish. Start again.");
        }
        const device = mobileDevice(body);
        if (device === "invalid") return apiError(400, "invalid_mobile_device", "The mobile device is not valid.");
        return json(
          yield* login.exchange({
            code: body.code,
            codeVerifier: body.codeVerifier,
            sourceIp,
            ...(device ? { device } : {}),
          }),
        );
      }),
      failure,
    ),
  );

  router.post("/v1/auth/device/start", ({ request, sourceIp }) =>
    runApiResponse(
      Effect.gen(function* () {
        const hasBody = request.body !== null && request.headers.get("Content-Length") !== "0";
        const body = hasBody ? yield* readJsonObject(request) : {};
        const deviceName = "deviceName" in body ? body.deviceName : undefined;
        if (deviceName !== undefined && !isString(deviceName)) {
          return apiError(400, "invalid_login_request", "The device name is not valid.");
        }
        return json(yield* login.deviceStart({ deviceName: deviceName ?? null, sourceIp }));
      }),
      failure,
    ),
  );

  router.post("/v1/auth/device/poll", ({ request, sourceIp }) =>
    runApiResponse(
      Effect.gen(function* () {
        const body = yield* readJsonObject(request);
        if (!isString(body.deviceCode)) {
          return apiError(400, "device_login_invalid", "This device sign-in is not valid. Start again.");
        }
        return json(yield* login.devicePoll({ deviceCode: body.deviceCode, sourceIp }));
      }),
      failure,
    ),
  );

  router.get(DEVICE_PATH, async ({ url }) =>
    htmlResponse(
      deviceCodePage({
        providerName: login.signInName,
        code: (url.searchParams.get("code") ?? "").slice(0, 12),
        problem: null,
      }),
      200,
      await providerOrigins(),
    ),
  );

  router.post(DEVICE_PATH, ({ request, sourceIp }) =>
    runApiResponse(
      Effect.gen(function* () {
        const form = yield* readForm(request);
        const code = (form.get("code") ?? "").slice(0, 12);
        const begun = yield* Effect.result(login.deviceBegin({ userCode: code, sourceIp }));
        if (Result.isSuccess(begun)) {
          return new Response(null, {
            status: 303,
            headers: {
              Location: begun.success.authorizationUrl,
              "Cache-Control": "no-store",
              "Referrer-Policy": "no-referrer",
            },
          });
        }
        const error = begun.failure;
        if (!(error instanceof LoginError)) return yield* error;
        if (error.code === "provider_unreachable") {
          return htmlResponse(loginFailedPage({ providerName: login.signInName, code: error.code }), 502);
        }
        const origins = yield* Effect.promise(providerOrigins);
        return htmlResponse(
          deviceCodePage({
            providerName: login.signInName,
            code,
            problem: error.code === "rate_limited" ? "rate_limited" : "invalid",
          }),
          error.code === "rate_limited" ? 429 : 400,
          origins,
        );
      }),
      failure,
    ),
  );

  if (login.ownAccounts) {
    const ownPage = (input: {
      state: string;
      screen: LoginScreen;
      email: string;
      name: string;
      problem: Parameters<typeof ownLoginPage>[0]["problem"];
    }) => ownLoginPage({ ...input, signUp: login.signUp, passwordMinLength: PASSWORD_MIN_LENGTH });

    router.get(OWN_LOGIN_PATH, ({ url }) =>
      runApiResponse(
        Effect.gen(function* () {
          const state = (url.searchParams.get("state") ?? "").slice(0, 128);
          if (!(yield* login.ownFlowOpen(state))) {
            return htmlResponse(loginFailedPage({ providerName: login.signInName, code: "login_expired" }), 400);
          }
          const screen = loginScreen(url.searchParams.get("screen"));
          return htmlResponse(ownPage({ state, screen, email: "", name: "", problem: null }), 200, OWN_FORM_TARGETS);
        }),
        failure,
      ),
    );

    router.post(OWN_LOGIN_PATH, ({ request, sourceIp }) =>
      runApiResponse(
        Effect.gen(function* () {
          const form = yield* readForm(request);
          const state = (form.get("state") ?? "").slice(0, 128);
          const screen = loginScreen(form.get("screen"));
          const result = yield* login.ownSubmit({
            state,
            screen,
            email: form.get("email") ?? "",
            password: form.get("password") ?? "",
            passwordAgain: form.get("passwordAgain") ?? "",
            name: form.get("name") ?? "",
            sourceIp,
          });
          if (result.kind !== "problem") return callbackResponse(result);
          const status = result.problem === "rate_limited" ? 429 : result.problem === "email_taken" ? 409 : 400;
          return htmlResponse(
            ownPage({ state, screen, email: result.email, name: result.name, problem: result.problem }),
            status,
            OWN_FORM_TARGETS,
          );
        }),
        failure,
      ),
    );
  }

  router.post("/device/decision", ({ request }) =>
    runApiResponse(
      Effect.gen(function* () {
        const form = yield* readForm(request);
        const decided = yield* Effect.result(
          login.deviceDecide({ approval: form.get("approval") ?? "", approve: form.get("decision") === "allow" }),
        );
        if (Result.isSuccess(decided)) return htmlResponse(deviceDecisionPage(decided.success), 200);
        const error = decided.failure;
        if (!(error instanceof LoginError)) return yield* error;
        return htmlResponse(loginFailedPage({ providerName: login.signInName, code: error.code }), 400);
      }),
      failure,
    ),
  );
}

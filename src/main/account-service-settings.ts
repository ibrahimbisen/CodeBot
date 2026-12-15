import { mkdirSync, readFileSync, renameSync, writeFileSync } from "node:fs";
import { dirname } from "node:path";
import {
  type AccountServiceCheck,
  type AccountServiceSettings,
  DEFAULT_ACCOUNT_SERVICE_URL,
} from "@codebot/contracts/ipc";
import { type DynamicRecord, isDynamicRecord, isString } from "@codebot/contracts/runtime-values";
import { sourceText } from "@codebot/i18n/source";

export const ACCOUNT_SERVICE_FILE = "codebot-account-service-v1.json";
const ACCOUNT_SERVICE_CHECK_TIMEOUT_MS = 10_000;
const PROVIDER_NAME_LIMIT = 60;

type AccountServiceFetch = (input: string, init?: RequestInit) => Promise<Response>;

function normalizeAccountServiceUrl(value: string): string {
  let url: URL;
  try {
    url = new URL(value.trim());
  } catch {
    throw new Error(sourceText("error.auth.accountServiceUrlInvalid"));
  }
  const loopback = url.hostname === "127.0.0.1" || url.hostname === "localhost" || url.hostname === "[::1]";
  const secure = url.protocol === "https:" || (url.protocol === "http:" && loopback);
  if (!secure || url.pathname !== "/" || url.search !== "" || url.hash !== "" || url.username !== "") {
    throw new Error(sourceText("error.auth.accountServiceUrlInvalid"));
  }
  return url.origin;
}

export function accountServiceAddressUrl(input: string): string {
  const trimmed = input.trim();
  if (trimmed.includes("://")) return normalizeAccountServiceUrl(trimmed);
  const invalid = () => new Error(sourceText("error.auth.accountServiceAddressInvalid"));
  if (trimmed === "") throw invalid();
  try {
    return normalizeAccountServiceUrl(`https://${trimmed}`);
  } catch {
    throw invalid();
  }
}

async function readServiceJson(fetcher: AccountServiceFetch, url: string): Promise<DynamicRecord | null> {
  try {
    const response = await fetcher(url, {
      redirect: "error",
      signal: AbortSignal.timeout(ACCOUNT_SERVICE_CHECK_TIMEOUT_MS),
    });
    if (!response.ok) return null;
    const body = await response.json();
    return isDynamicRecord(body) ? body : null;
  } catch {
    return null;
  }
}

function serviceSignUp(body: DynamicRecord | null): boolean {
  return body !== null && isDynamicRecord(body.login) && body.login.signUp === true;
}

function serviceProviderName(body: DynamicRecord | null): string | null {
  if (body === null || !isDynamicRecord(body.login)) return null;
  const name = body.login.providerName;
  if (!isString(name)) return null;
  const trimmed = name.trim();
  return trimmed !== "" && trimmed.length <= PROVIDER_NAME_LIMIT ? trimmed : null;
}

export async function checkAccountService(input: string, fetcher: AccountServiceFetch): Promise<AccountServiceCheck> {
  const url = accountServiceAddressUrl(input);
  const config = await readServiceJson(fetcher, new URL("/v1/auth/config", url).href);
  const providerName = serviceProviderName(config);
  const canCreateAccount = serviceSignUp(config);
  if (providerName !== null || canCreateAccount) return { url, providerName, canCreateAccount, passwordSignIn: false };
  const live = await readServiceJson(fetcher, new URL("/health/live", url).href);
  if (live?.status === "ok") return { url, providerName: null, canCreateAccount: false, passwordSignIn: false };
  throw new Error(sourceText("error.auth.accountServiceNotFound"));
}

function readStoredUrl(path: string): string {
  try {
    const parsed = JSON.parse(readFileSync(path, "utf8"));
    if (!isDynamicRecord(parsed) || !isString(parsed.url)) return DEFAULT_ACCOUNT_SERVICE_URL;
    return normalizeAccountServiceUrl(parsed.url);
  } catch {
    return DEFAULT_ACCOUNT_SERVICE_URL;
  }
}

export class AccountServiceSettingsStore {
  readonly #path: string;
  readonly #environmentUrl: string | null;

  constructor(path: string, environmentValue: string | undefined) {
    this.#path = path;
    const trimmed = environmentValue?.trim();
    this.#environmentUrl = trimmed ? normalizeAccountServiceUrl(trimmed) : null;
  }

  read(): AccountServiceSettings {
    if (this.#environmentUrl !== null) return { url: this.#environmentUrl, fixedByEnvironment: true };
    return { url: readStoredUrl(this.#path), fixedByEnvironment: false };
  }

  write(value: string | null): AccountServiceSettings {
    if (this.#environmentUrl !== null) throw new Error(sourceText("error.auth.accountServiceFixed"));
    const url = value === null || value.trim() === "" ? null : normalizeAccountServiceUrl(value);
    mkdirSync(dirname(this.#path), { recursive: true });
    const temporary = `${this.#path}.tmp`;
    writeFileSync(temporary, JSON.stringify({ url }), "utf8");
    renameSync(temporary, this.#path);
    return { url: url ?? DEFAULT_ACCOUNT_SERVICE_URL, fixedByEnvironment: false };
  }
}

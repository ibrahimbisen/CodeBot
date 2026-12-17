import { MAX_PROVIDER_ACCOUNTS, MAX_USAGE_GROUPS } from "../ipc-agent-status";
import { type AdminDecoder, count, fields, list, nullable, string } from "./admin-wire";
import { PROVIDER_ACCOUNT_ID, PROVIDER_ACCOUNTS_ROUTES } from "./provider-accounts-v1";

export const PROVIDER_ACCOUNT_USAGE_DETAILS_CAPABILITY = "provider-account-usage-details-v1";

const PROVIDER_LIMIT = 64;
const NAME_LIMIT = 128;
const ACCOUNT_KEY_LIMIT = 16;

const finite: AdminDecoder = (value) => {
  if (typeof value !== "number" || !Number.isFinite(value)) throw new Error("Invalid admin number.");
  return value;
};
const yes: AdminDecoder = (value) => {
  if (value !== true) throw new Error("Invalid admin flag.");
  return true;
};
const window = fields({ usedPercent: finite, windowDurationMins: nullable(count), resetsAt: nullable(finite) });
const group = fields({
  name: string(NAME_LIMIT),
  models: list(string(NAME_LIMIT), MAX_USAGE_GROUPS),
  primary: nullable(window),
  secondary: nullable(window),
});
const reading = { id: string(PROVIDER_LIMIT), primary: nullable(window), secondary: nullable(window) };
const details = {
  tertiary: window,
  groups: list(group, MAX_USAGE_GROUPS),
  readFailed: yes,
  signInRequired: yes,
  readAt: count,
  accountKey: string(ACCOUNT_KEY_LIMIT),
};

const usageDetails = fields({
  limits: list(fields({ ...reading, accountId: PROVIDER_ACCOUNT_ID }, details), PROVIDER_LIMIT * MAX_PROVIDER_ACCOUNTS),
  signIns: list(fields(reading, details), PROVIDER_LIMIT),
});

export function providerAccountUsageDetailsResponse(path: string): AdminDecoder | null {
  return new URL(path, "http://codebot.invalid").pathname === PROVIDER_ACCOUNTS_ROUTES.usage ? usageDetails : null;
}

import { existsSync, readFileSync } from "node:fs";
import { resolve } from "node:path";
import { APP_SURFACES, type AppSurface } from "@codebot/contracts/app-minimum-version";
import { createCodeBotLogger } from "@codebot/logging";
import { type ChangelogPlatform, type ChangelogRelease, parseChangelog } from "../apps/auth-api/src/lib/changelog";
import { APP_MINIMUM_VERSIONS } from "../apps/auth-api/src/server/app-minimum-version";

const SUPPORT_DAYS = 60;
const DAY_MS = 24 * 60 * 60 * 1000;
const OTA_VERSION = /^\d+\.\d+\.\d+\.\d+$/;

/**
 * The phone app's changelog: CODEBOT_PHONE_CHANGELOG, else the copy that the account service shows
 * (apps/auth-api/mobile-CHANGELOG.md, from ibrahimbisen/CodeBot-Phone). Null when neither is here: then only the
 * desktop minimums are checked.
 */
export function phoneChangelogPath(root: string): string | null {
  const path = process.env.CODEBOT_PHONE_CHANGELOG || resolve(root, "apps", "auth-api", "mobile-CHANGELOG.md");
  return existsSync(path) ? path : null;
}

/** The minimums to check: without the phone's changelog, the phone minimums are not checked. */
export function checkedMinimumVersions(
  versions: Readonly<Record<AppSurface, string | null>>,
  phone: boolean,
): Record<AppSurface, string | null> {
  const checked = { ...versions };
  if (!phone) {
    checked.ios = null;
    checked.android = null;
  }
  return checked;
}

export function appMinimumVersionProblems(
  versions: Readonly<Record<AppSurface, string | null>>,
  releases: Readonly<Record<ChangelogPlatform, readonly ChangelogRelease[]>>,
  today: string,
): string[] {
  const latestDate = new Date(Date.parse(`${today}T00:00:00Z`) - SUPPORT_DAYS * DAY_MS).toISOString().slice(0, 10);
  const problems: string[] = [];
  for (const surface of APP_SURFACES) {
    const version = versions[surface];
    if (version === null) continue;
    const mobile = surface === "ios" || surface === "android";
    const release = releases[mobile ? "mobile" : "desktop"].find((entry) => entry.version === version);
    let date = release?.date ?? "";
    if (mobile)
      date = OTA_VERSION.test(version) ? "" : (release?.stores.find((store) => store.store === surface)?.date ?? "");
    if (!date) problems.push(`${surface}: ${version} is not a released ${mobile ? "store " : ""}version.`);
    else if (date > latestDate)
      problems.push(
        `${surface}: ${version} was released on ${date}; the minimum must be released on ${latestDate} or before.`,
      );
  }
  return problems;
}

if (import.meta.main) {
  const root = resolve(import.meta.dirname, "..");
  const read = (path: string) => readFileSync(resolve(root, path), "utf8");
  const phone = phoneChangelogPath(root);
  const releases = {
    desktop: parseChangelog(read("CHANGELOG.md")),
    mobile: phone ? parseChangelog(readFileSync(phone, "utf8"), { stores: true }) : [],
  };
  const logger = createCodeBotLogger("check-app-minimum-version");
  if (!phone)
    logger.warn("The phone changelog is not here (CODEBOT_PHONE_CHANGELOG), so the phone minimums are not checked.");
  const versions = checkedMinimumVersions(APP_MINIMUM_VERSIONS, phone !== null);
  const problems = appMinimumVersionProblems(versions, releases, new Date().toISOString().slice(0, 10));
  for (const problem of problems) logger.error(problem);
  if (problems.length > 0) process.exit(1);
  logger.info(`Minimum app versions are allowed: ${JSON.stringify(APP_MINIMUM_VERSIONS)}`);
}

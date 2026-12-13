// Copies the shared code of this repository into a checkout of one of the split repositories, so that their copies
// stay equal to the Mac app's packages. The Mac app repository is the source of truth: change the shared code here,
// then run this script and commit the result in the other repository.
//
//   bun scripts/sync-shared-packages.ts <phone|servers|extension> <path to the checkout>
//   bun scripts/sync-shared-packages.ts phone-changelog <path to the CodeBot-Phone checkout>
//
// - phone:     ibrahimbisen/CodeBot-Phone (apps/mobile, apps/mobile-updates)
// - servers:   ibrahimbisen/CodeBot-Servers (remote/, apps/status, ...)
// - extension: ibrahimbisen/CodeBot-Extension (apps/browser-extension)
//
// Each listed folder is deleted in the checkout and written again from the files that git tracks here. Nothing is
// committed. The file SHARED-PACKAGES.md in the checkout records the source commit.
//
// phone-changelog goes the other way: it copies apps/mobile/CHANGELOG.md of the phone repository to
// apps/auth-api/mobile-CHANGELOG.md here, which the account service shows and check-app-minimum-version reads. Run it
// after a phone release.
import { execFileSync } from "node:child_process";
import { cpSync, existsSync, mkdirSync, rmSync, writeFileSync } from "node:fs";
import { dirname, join, resolve } from "node:path";

const PACKAGES = [
  "packages/brand",
  "packages/contracts",
  "packages/i18n",
  "packages/logging",
  "packages/team-client",
  "packages/telemetry",
  "packages/ui",
  "packages/user-errors",
];

// apps/auth-api: the account service. The phone release scripts read its mobile feature list and changelog parser,
// and the home stack of the servers builds its Docker image (remote/account/Dockerfile). apps/site-router: the sites
// router, which the account service Worker also serves (src/server/worker-handler.ts).
const SHARED: Record<string, readonly string[]> = {
  phone: [...PACKAGES, "apps/auth-api"],
  servers: [...PACKAGES, "apps/auth-api", "apps/site-router"],
  extension: PACKAGES,
};

const ROOT = resolve(import.meta.dirname, "..");
const PHONE_CHANGELOG = "apps/mobile/CHANGELOG.md";
const PHONE_CHANGELOG_COPY = "apps/auth-api/mobile-CHANGELOG.md";

function git(args: string[], cwd = ROOT): string {
  return execFileSync("git", args, { cwd, encoding: "utf8", maxBuffer: 64 * 1024 * 1024 });
}

function main(): void {
  const [target, checkout] = process.argv.slice(2);
  if (target === "phone-changelog" && checkout) {
    cpSync(join(resolve(checkout), PHONE_CHANGELOG), join(ROOT, PHONE_CHANGELOG_COPY));
    process.stdout.write(`Copied ${PHONE_CHANGELOG} to ${PHONE_CHANGELOG_COPY}. Commit it here.\n`);
    return;
  }
  const folders = target ? SHARED[target] : undefined;
  if (!folders || !checkout) {
    process.stderr.write(
      "Usage: bun scripts/sync-shared-packages.ts <phone|servers|extension|phone-changelog> <path to the checkout>\n",
    );
    process.exit(2);
  }
  const destination = resolve(checkout);
  if (!existsSync(join(destination, ".git"))) throw new Error(`${destination} is not a git checkout.`);
  if (destination === ROOT) throw new Error("The checkout must be another repository.");
  for (const folder of folders) {
    rmSync(join(destination, folder), { recursive: true, force: true });
    const files = git(["ls-files", "-z", "--", folder]).split("\0").filter(Boolean);
    for (const file of files) {
      const to = join(destination, file);
      mkdirSync(dirname(to), { recursive: true });
      cpSync(join(ROOT, file), to);
    }
    process.stdout.write(`${folder}: ${files.length} files\n`);
  }
  const commit = git(["rev-parse", "HEAD"]).trim();
  writeFileSync(
    join(destination, "SHARED-PACKAGES.md"),
    [
      "# Shared packages",
      "",
      "These folders are copies from the Mac app repository",
      "[ibrahimbisen/CodeBot](https://github.com/ibrahimbisen/CodeBot). Do not change them here: change them",
      "there, then run `bun scripts/sync-shared-packages.ts <target> <path to this checkout>` in that repository",
      "and commit the result here.",
      "",
      ...folders.map((folder) => `- \`${folder}\``),
      "",
      `Source commit: \`${commit}\``,
      "",
    ].join("\n"),
  );
  process.stdout.write(`Copied from ${commit}. Run bun install in the checkout, then commit.\n`);
}

main();

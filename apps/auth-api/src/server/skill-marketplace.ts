import { createHash } from "node:crypto";
import {
  isAgentTemplateCardPng,
  isSkillCategory,
  type MarketplaceSkillSort,
  SKILL_DESCRIPTION_MAX_LENGTH,
  type SkillCategory,
} from "@codebot/contracts/ipc";
import { isDynamicRecord, isString } from "@codebot/contracts/runtime-values";
import { Effect, Result, Schema } from "effect";
import { unzipSync } from "fflate";
import { parse as parseYaml } from "yaml";
import {
  decodeMarketplaceCursor,
  encodeMarketplaceCursor,
  type MarketplaceSort,
  marketplaceCreatorName,
  marketplaceLikePattern,
  normalizeMarketplaceLimit,
  normalizeMarketplaceQuery,
} from "./marketplace-pagination";
import { MarketplaceStorage } from "./marketplace-storage";
import type { AuthUser, WorkerBindings } from "./types";

const MAX_ARCHIVE_BYTES = 10 * 1024 * 1024;
const MAX_FILES = 200;
const MAX_ICON_BYTES = 1024 * 1024;
const MAX_SKILLS_PER_USER = 5;
const MAX_VERSIONS_PER_SKILL = 5;
const NEW_SKILL_WINDOW_MS = 30 * 24 * 60 * 60 * 1000;
const CATALOG_OWNER_ID = "codebot-production-catalog";
const FORBIDDEN_NAMES = new Set([".env", ".env.local", "id_rsa", "id_ed25519"]);
// Files that a community skill may hold: text, data, scripts that are plain text, and images. Executable binaries
// are refused by extension and by their first bytes.
const ALLOWED_EXTENSIONS = new Set([
  "md",
  "markdown",
  "txt",
  "json",
  "yaml",
  "yml",
  "toml",
  "csv",
  "tsv",
  "xml",
  "html",
  "htm",
  "css",
  "ini",
  "cfg",
  "py",
  "js",
  "mjs",
  "cjs",
  "ts",
  "tsx",
  "jsx",
  "sh",
  "rb",
  "sql",
  "rst",
  "tex",
  "svg",
  "png",
  "jpg",
  "jpeg",
  "gif",
  "webp",
  "pdf",
  "j2",
  "jinja",
  "tmpl",
  "template",
  "prompt",
  "gitignore",
  "lock",
]);
const EXTENSIONLESS_TEXT = new Set(["license", "licence", "notice", "readme", "makefile", "dockerfile", "changelog"]);
const BINARY_MAGIC: readonly (readonly number[])[] = [
  [0x7f, 0x45, 0x4c, 0x46], // ELF
  [0xfe, 0xed, 0xfa, 0xce], // Mach-O
  [0xfe, 0xed, 0xfa, 0xcf],
  [0xce, 0xfa, 0xed, 0xfe],
  [0xcf, 0xfa, 0xed, 0xfe],
  [0xca, 0xfe, 0xba, 0xbe], // Mach-O fat or Java class
];
const NESTED_ARCHIVE = /\.(?:zip|tar|tgz|gz|7z|rar)$/iu;

interface ApprovedRow {
  creator_avatar_url: string | null;
  show_creator_avatar: number;
  id: string;
  slug: string;
  installs: number;
  featured: number;
  verified: number;
  name: string;
  description: string;
  category: string;
  version: number;
  version_id: string;
  bundle_key: string;
  bundle_sha256: string;
  files_json: string;
  icon_key: string | null;
  card_key?: string | null;
  updated_at: number;
  creator_name: string | null;
}

interface SubmissionRow {
  show_creator_avatar?: number;
  id: string;
  skill_id: string;
  slug: string;
  name: string;
  description: string;
  category: string;
  version: number;
  status: "pending" | "approved" | "rejected";
  rejection_note: string | null;
  icon_key: string | null;
  created_at: number;
}

interface SkillArchivePreview {
  name: string;
  description: string;
  slug: string;
  files: string[];
  instructions: string;
  examplePrompt?: string;
}

export class SkillMarketplace {
  // `autoApprove`: the account service of one family has no reviewer. A submission is listed at once, as a
  // community skill (verified stays 0). Without it, a submission waits for an admin.
  constructor(
    private readonly bindings: Pick<WorkerBindings, "DB" | "SKILLS">,
    private readonly options: { autoApprove?: boolean } = {},
  ) {}

  list(input: {
    query?: string | undefined;
    category?: string | undefined;
    featured?: boolean;
    verified?: boolean | undefined;
    sort?: MarketplaceSkillSort | undefined;
    cursor?: string | undefined;
    limit?: number;
  }) {
    return Effect.fn("SkillMarketplace.list")(() =>
      Effect.gen({ self: this }, function* () {
        const bindings = yield* MarketplaceStorage;

        const clauses = ["skills.approved_version_id = versions.id"];
        const values: unknown[] = [];
        const queryInput = normalizeMarketplaceQuery(input.query);
        if (queryInput) {
          clauses.push(
            "(lower(versions.name) LIKE ? ESCAPE '\\' OR lower(versions.description) LIKE ? ESCAPE '\\' OR lower(coalesce(users.name, '')) LIKE ? ESCAPE '\\')",
          );
          const query = marketplaceLikePattern(queryInput);
          values.push(query, query, query);
        }
        if (input.category) {
          if (!isSkillCategory(input.category))
            return yield* Effect.fail(
              marketplaceError(new SkillMarketplaceError(400, "invalid_category", "Unknown skill category.")),
            );
          clauses.push("versions.category = ?");
          values.push(input.category);
        }
        if (input.featured) clauses.push("skills.featured = 1");
        if (input.verified !== undefined) clauses.push(`skills.verified = ${input.verified ? 1 : 0}`);
        const limit = normalizeMarketplaceLimit(input.limit);
        const order = skillListOrder(input.sort, input.cursor);
        if (order.clause) {
          clauses.push(order.clause.sql);
          values.push(...order.clause.values);
        }
        values.push(limit + 1);
        const result = yield* marketplaceCall(() =>
          bindings.DB.prepare(
            `SELECT skills.id, skills.slug, skills.installs, skills.featured, skills.verified, skills.updated_at,
              versions.id AS version_id, versions.name, versions.description, versions.category,
              versions.version, versions.bundle_sha256, versions.files_json, versions.icon_key,
              skills.show_creator_avatar, users.avatar_url AS creator_avatar_url, users.name AS creator_name
       FROM marketplace_skills skills
       JOIN marketplace_skill_versions versions ON ${clauses.join(" AND ")}
       JOIN users ON users.id = skills.owner_user_id
       ORDER BY ${order.orderBy}
       LIMIT ?`,
          )
            .bind(...values)
            .all<ApprovedRow>(),
        );
        const rows = result.results;
        const page = rows.slice(0, limit);
        const last = page.at(-1);
        return {
          skills: yield* marketplaceDecode(() => page.map(publicSummary)),
          nextCursor: rows.length > limit && last ? order.nextCursor(last) : null,
        };
      }),
    )().pipe(Effect.provide(MarketplaceStorage.layer(this.bindings)));
  }

  get(skillId: string) {
    return Effect.fn("SkillMarketplace.get")(() =>
      Effect.gen({ self: this }, function* () {
        const bindings = yield* MarketplaceStorage;

        const row = yield* this.approvedRowEffect(skillId);
        if (!row)
          return yield* Effect.fail(
            marketplaceError(new SkillMarketplaceError(404, "skill_not_found", "The skill was not found.")),
          );
        const object = yield* marketplaceCall(() => bindings.SKILLS.get(row.bundle_key));
        if (!object)
          return yield* Effect.fail(
            marketplaceError(new SkillMarketplaceError(404, "bundle_not_found", "The skill bundle is unavailable.")),
          );
        const archiveBytes = yield* marketplaceCall(() => object.arrayBuffer());
        const preview = yield* marketplaceDecode(() => inspectSkillArchive(new Uint8Array(archiveBytes)));
        return {
          ...(yield* marketplaceDecode(() => publicSummary(row))),
          versionId: row.version_id,
          bundleSha256: row.bundle_sha256,
          files: yield* marketplaceDecode(() => parseFiles(row.files_json)),
          instructions: preview.instructions,
          ...(preview.examplePrompt ? { examplePrompt: preview.examplePrompt } : {}),
          cardUrl: row.card_key ? `/v1/skills/${row.id}/card?v=${row.version_id}` : null,
        };
      }),
    )().pipe(Effect.provide(MarketplaceStorage.layer(this.bindings)));
  }

  getBySlug(slug: string) {
    return this.approvedIdBySlug(slug).pipe(Effect.flatMap((skillId) => this.get(skillId)));
  }

  pageBySlug(slug: string) {
    return Effect.fn("SkillMarketplace.pageBySlug")(() =>
      Effect.gen({ self: this }, function* () {
        const skillId = yield* this.approvedIdBySlug(slug);
        const row = yield* this.approvedRowEffect(skillId);
        if (!row)
          return yield* Effect.fail(
            marketplaceError(new SkillMarketplaceError(404, "skill_not_found", "The skill was not found.")),
          );
        return {
          ...(yield* marketplaceDecode(() => publicSummary(row))),
          cardUrl: row.card_key ? `/v1/skills/${row.id}/card?v=${row.version_id}` : null,
        };
      }),
    )().pipe(Effect.provide(MarketplaceStorage.layer(this.bindings)));
  }

  summariesByIds(skillIds: readonly string[]) {
    return Effect.fn("SkillMarketplace.summariesByIds")(() =>
      Effect.gen(function* () {
        if (skillIds.length === 0) return [];
        const bindings = yield* MarketplaceStorage;
        const result = yield* marketplaceCall(() =>
          bindings.DB.prepare(
            `SELECT skills.id, skills.slug, skills.installs, skills.featured, skills.verified, skills.updated_at,
              versions.id AS version_id, versions.name, versions.description, versions.category,
              versions.version, versions.bundle_sha256, versions.files_json, versions.icon_key,
              skills.show_creator_avatar, users.avatar_url AS creator_avatar_url, users.name AS creator_name
       FROM marketplace_skills skills
       JOIN marketplace_skill_versions versions ON versions.id = skills.approved_version_id
       JOIN users ON users.id = skills.owner_user_id
       WHERE skills.id IN (${skillIds.map(() => "?").join(", ")})`,
          )
            .bind(...skillIds)
            .all<ApprovedRow>(),
        );
        const rows = new Map(result.results.map((row) => [row.id, row]));
        const found = skillIds.flatMap((id) => rows.get(id) ?? []);
        return yield* marketplaceDecode(() => found.map(publicSummary));
      }),
    )().pipe(Effect.provide(MarketplaceStorage.layer(this.bindings)));
  }

  private approvedIdBySlug(slug: string) {
    return Effect.fn("SkillMarketplace.approvedIdBySlug")(() =>
      Effect.gen(function* () {
        const bindings = yield* MarketplaceStorage;
        const row = yield* marketplaceCall(() =>
          bindings.DB.prepare("SELECT id FROM marketplace_skills WHERE slug = ? AND approved_version_id IS NOT NULL")
            .bind(slug)
            .first<{ id: string }>(),
        );
        if (!row)
          return yield* Effect.fail(
            marketplaceError(new SkillMarketplaceError(404, "skill_not_found", "The skill was not found.")),
          );
        return row.id;
      }),
    )().pipe(Effect.provide(MarketplaceStorage.layer(this.bindings)));
  }

  card(skillId: string, conditions?: Headers) {
    return Effect.fn("SkillMarketplace.card")(() =>
      Effect.gen({ self: this }, function* () {
        const bindings = yield* MarketplaceStorage;

        const key = (yield* this.approvedRowEffect(skillId))?.card_key;
        if (!key)
          return yield* Effect.fail(
            marketplaceError(new SkillMarketplaceError(404, "card_not_found", "The share card was not found.")),
          );
        const object = yield* marketplaceCall(() =>
          bindings.SKILLS.get(key, conditions ? { onlyIf: conditions } : undefined),
        );
        if (!object)
          return yield* Effect.fail(
            marketplaceError(new SkillMarketplaceError(404, "card_not_found", "The share card was not found.")),
          );
        return object;
      }),
    )().pipe(Effect.provide(MarketplaceStorage.layer(this.bindings)));
  }

  setCard(versionId: string, card: Uint8Array) {
    return Effect.fn("SkillMarketplace.setCard")(() =>
      Effect.gen({ self: this }, function* () {
        const bindings = yield* MarketplaceStorage;

        if (!isAgentTemplateCardPng(card))
          return yield* Effect.fail(
            marketplaceError(
              new SkillMarketplaceError(400, "invalid_card", "The share card must be a 1200 × 630 PNG."),
            ),
          );
        const row = yield* marketplaceCall(() =>
          bindings.DB.prepare("SELECT skill_id FROM marketplace_skill_versions WHERE id = ? AND status = 'approved'")
            .bind(versionId)
            .first<{ skill_id: string }>(),
        );
        if (!row)
          return yield* Effect.fail(
            marketplaceError(
              new SkillMarketplaceError(404, "skill_version_not_found", "The approved skill version was not found."),
            ),
          );
        const key = `skills/${row.skill_id}/versions/${versionId}.card.png`;
        yield* marketplaceCall(() => bindings.SKILLS.put(key, card, { httpMetadata: { contentType: "image/png" } }));
        yield* marketplaceCall(() =>
          bindings.DB.prepare("UPDATE marketplace_skill_versions SET card_key = ? WHERE id = ?")
            .bind(key, versionId)
            .run(),
        );
      }),
    )().pipe(Effect.provide(MarketplaceStorage.layer(this.bindings)));
  }

  getVersion(skillId: string, versionId: string) {
    return Effect.fn("SkillMarketplace.getVersion")(() =>
      Effect.gen({ self: this }, function* () {
        const bindings = yield* MarketplaceStorage;

        const row = yield* this.approvedVersionRowEffect(skillId, versionId);
        if (!row)
          return yield* Effect.fail(
            marketplaceError(
              new SkillMarketplaceError(404, "skill_version_not_found", "The approved skill version was not found."),
            ),
          );
        const object = yield* marketplaceCall(() => bindings.SKILLS.get(row.bundle_key));
        if (!object)
          return yield* Effect.fail(
            marketplaceError(new SkillMarketplaceError(404, "bundle_not_found", "The skill bundle is unavailable.")),
          );
        const archiveBytes = yield* marketplaceCall(() => object.arrayBuffer());
        const preview = yield* marketplaceDecode(() => inspectSkillArchive(new Uint8Array(archiveBytes)));
        return {
          ...(yield* marketplaceDecode(() => publicSummary(row))),
          versionId: row.version_id,
          bundleSha256: row.bundle_sha256,
          files: yield* marketplaceDecode(() => parseFiles(row.files_json)),
          instructions: preview.instructions,
          ...(preview.examplePrompt ? { examplePrompt: preview.examplePrompt } : {}),
        };
      }),
    )().pipe(Effect.provide(MarketplaceStorage.layer(this.bindings)));
  }

  setCreatorAvatar(userId: string, listingId: string, show: boolean) {
    return Effect.fn("SkillMarketplace.setCreatorAvatar")(() =>
      Effect.gen({ self: this }, function* () {
        const bindings = yield* MarketplaceStorage;

        const result = yield* marketplaceCall(() =>
          bindings.DB.prepare(
            "UPDATE marketplace_skills SET show_creator_avatar = ? WHERE id = ? AND owner_user_id = ?",
          )
            .bind(show ? 1 : 0, listingId, userId)
            .run(),
        );
        if (!result.meta.changes)
          return yield* Effect.fail(
            marketplaceError(new SkillMarketplaceError(404, "skill_not_found", "The owned skill was not found.")),
          );
      }),
    )().pipe(Effect.provide(MarketplaceStorage.layer(this.bindings)));
  }

  mine(userId: string) {
    return Effect.fn("SkillMarketplace.mine")(() =>
      Effect.gen({ self: this }, function* () {
        const bindings = yield* MarketplaceStorage;

        const result = yield* marketplaceCall(() =>
          bindings.DB.prepare(
            `SELECT versions.id, versions.skill_id, skills.slug, versions.name, versions.description,
              versions.category, versions.version, versions.status, versions.rejection_note,
              versions.icon_key, versions.created_at, skills.show_creator_avatar
       FROM marketplace_skill_versions versions
       JOIN marketplace_skills skills ON skills.id = versions.skill_id
       WHERE skills.owner_user_id = ?
       ORDER BY versions.created_at DESC`,
          )
            .bind(userId)
            .all<SubmissionRow>(),
        );
        return yield* marketplaceDecode(() => result.results.map(submission));
      }),
    )().pipe(Effect.provide(MarketplaceStorage.layer(this.bindings)));
  }

  submit(input: {
    user: AuthUser;
    archive: Uint8Array;
    category: SkillCategory;
    icon: { bytes: Uint8Array; mimeType: string } | null;
    skillId?: string;
    showCreatorAvatar?: boolean;
  }) {
    return Effect.fn("SkillMarketplace.submit")(() =>
      Effect.gen({ self: this }, function* () {
        const bindings = yield* MarketplaceStorage;

        if (!isSkillCategory(input.category))
          return yield* Effect.fail(
            marketplaceError(new SkillMarketplaceError(400, "invalid_category", "Unknown skill category.")),
          );
        const recent = yield* marketplaceCall(() =>
          bindings.DB.prepare(
            `SELECT count(*) AS count FROM marketplace_skill_submissions WHERE user_id = ? AND created_at >= ?`,
          )
            .bind(input.user.id, Date.now() - 24 * 60 * 60 * 1000)
            .first<{ count: number }>(),
        );
        if ((recent?.count ?? 0) >= 10) {
          return yield* Effect.fail(
            marketplaceError(
              new SkillMarketplaceError(429, "submission_limit", "You can submit up to 10 skill versions per day."),
            ),
          );
        }
        const preview = yield* marketplaceDecode(() => inspectSkillArchive(input.archive, true));
        const now = Date.now();
        const skillId = input.skillId ?? crypto.randomUUID();
        let version = 1;
        // A new skill, or an update that changes the name, must pass the name rules. An update that keeps the name of
        // the last version passes: skills published before the rules (accents, other scripts) can still publish.
        let nameIsNew = true;
        let prunedVersions: { id: string; bundle_key: string; icon_key: string | null; card_key: string | null }[] = [];
        if (input.skillId) {
          const owned = yield* marketplaceCall(() =>
            bindings.DB.prepare("SELECT id, slug FROM marketplace_skills WHERE id = ? AND owner_user_id = ?")
              .bind(input.skillId, input.user.id)
              .first<{ id: string; slug: string }>(),
          );
          if (!owned)
            return yield* Effect.fail(
              marketplaceError(new SkillMarketplaceError(404, "skill_not_found", "The owned skill was not found.")),
            );
          // The name of a published skill is fixed at the first publish.
          if (owned.slug !== preview.slug)
            return yield* Effect.fail(
              marketplaceError(
                new SkillMarketplaceError(
                  409,
                  "skill_renamed",
                  "A published skill keeps its name. Use the first name, or share a new skill.",
                ),
              ),
            );
          const latest = yield* marketplaceCall(() =>
            bindings.DB.prepare(
              "SELECT version, name FROM marketplace_skill_versions WHERE skill_id = ? ORDER BY version DESC LIMIT 1",
            )
              .bind(skillId)
              .first<{ version: number | null; name: string | null }>(),
          );
          version = (latest?.version ?? 0) + 1;
          nameIsNew = latest?.name !== preview.name;
          // Keep at most MAX_VERSIONS_PER_SKILL versions: the oldest one that no skill or agent listing uses goes first.
          const kept = yield* marketplaceCall(() =>
            bindings.DB.prepare(
              `SELECT versions.id, versions.bundle_key, versions.icon_key, versions.card_key
       FROM marketplace_skill_versions versions
       JOIN marketplace_skills skills ON skills.id = versions.skill_id
       WHERE versions.skill_id = ? AND versions.id IS NOT COALESCE(skills.approved_version_id, '')
         AND NOT EXISTS (SELECT 1 FROM marketplace_agent_versions agent_versions
           WHERE instr(agent_versions.skills_json, versions.id) > 0)
       ORDER BY versions.version ASC`,
            )
              .bind(skillId)
              .all<{ id: string; bundle_key: string; icon_key: string | null; card_key: string | null }>(),
          );
          const total = yield* marketplaceCall(() =>
            bindings.DB.prepare("SELECT count(*) AS count FROM marketplace_skill_versions WHERE skill_id = ?")
              .bind(skillId)
              .first<{ count: number }>(),
          );
          const excess = (total?.count ?? 0) - MAX_VERSIONS_PER_SKILL + 1;
          if (excess > kept.results.length)
            yield* marketplaceDecode(() => enforceSubmissionLimits({ versionCount: MAX_VERSIONS_PER_SKILL }));
          prunedVersions = kept.results.slice(0, Math.max(0, excess));
        } else {
          const owned = yield* marketplaceCall(() =>
            bindings.DB.prepare("SELECT count(*) AS count FROM marketplace_skills WHERE owner_user_id = ?")
              .bind(input.user.id)
              .first<{ count: number }>(),
          );
          // Also count the new skills of the last 30 days, so that an unpublish does not reset the limit.
          const recentNew = yield* marketplaceCall(() =>
            bindings.DB.prepare(
              "SELECT count(*) AS count FROM marketplace_skill_submissions WHERE user_id = ? AND is_new_skill = 1 AND created_at >= ?",
            )
              .bind(input.user.id, Date.now() - NEW_SKILL_WINDOW_MS)
              .first<{ count: number }>(),
          );
          yield* marketplaceDecode(() =>
            enforceSubmissionLimits({ skillCount: Math.max(owned?.count ?? 0, recentNew?.count ?? 0) }),
          );
          const duplicate = yield* marketplaceCall(() =>
            bindings.DB.prepare("SELECT id FROM marketplace_skills WHERE slug = ?").bind(preview.slug).first(),
          );
          if (duplicate)
            return yield* Effect.fail(
              marketplaceError(new SkillMarketplaceError(409, "slug_taken", "A skill with this name already exists.")),
            );
        }
        // A name that equals or looks like the name of a Verified or catalog skill is refused (case and punctuation
        // are ignored). An update of the skill itself is checked against the other skills only.
        const reserved = yield* marketplaceCall(() =>
          bindings.DB.prepare(
            `SELECT skills.slug, versions.name
       FROM marketplace_skills skills
       JOIN marketplace_skill_versions versions ON versions.id = skills.approved_version_id
       WHERE (skills.verified = 1 OR skills.owner_user_id = ?) AND skills.id <> ?`,
          )
            .bind(CATALOG_OWNER_ID, skillId)
            .all<{ slug: string; name: string }>(),
        );
        if (nameIsNew && !/^[A-Za-z0-9][A-Za-z0-9 -]*$/u.test(preview.name))
          return yield* Effect.fail(
            marketplaceError(
              new SkillMarketplaceError(
                400,
                "invalid_name",
                "A published skill name can have only English letters, digits, spaces and hyphens.",
              ),
            ),
          );
        const wanted = looseName(preview.name);
        if (nameIsNew && reserved.results.some((row) => nameTooClose(wanted, looseName(row.name), looseName(row.slug))))
          return yield* Effect.fail(
            marketplaceError(
              new SkillMarketplaceError(
                409,
                "name_reserved",
                "This name is too close to the name of a Verified CodeBot skill. Choose another name.",
              ),
            ),
          );
        const autoApprove = this.options.autoApprove === true;
        const versionId = crypto.randomUUID();
        const bundleKey = `skills/${skillId}/versions/${versionId}.zip`;
        const iconKey = input.icon ? `skills/${skillId}/versions/${versionId}.icon` : null;
        if (
          input.icon &&
          (input.icon.bytes.byteLength > MAX_ICON_BYTES ||
            !["image/png", "image/jpeg", "image/webp"].includes(input.icon.mimeType))
        ) {
          return yield* Effect.fail(
            marketplaceError(
              new SkillMarketplaceError(400, "invalid_icon", "The icon must be a PNG, JPEG, or WebP image under 1 MB."),
            ),
          );
        }
        yield* marketplaceCall(() =>
          bindings.SKILLS.put(bundleKey, input.archive, { httpMetadata: { contentType: "application/zip" } }),
        );
        const icon = input.icon;
        if (icon && iconKey) {
          yield* marketplaceCall(() =>
            bindings.SKILLS.put(iconKey, icon.bytes, { httpMetadata: { contentType: icon.mimeType } }),
          );
        }
        const operationResult = yield* Effect.gen({ self: this }, function* () {
          if (!input.skillId) {
            yield* marketplaceCall(() =>
              bindings.DB.prepare(
                `INSERT INTO marketplace_skills(id, slug, owner_user_id, created_at, updated_at)
           VALUES (?, ?, ?, ?, ?)`,
              )
                .bind(skillId, preview.slug, input.user.id, now, now)
                .run(),
            );
          }
          yield* marketplaceCall(() =>
            bindings.DB.prepare(
              `INSERT INTO marketplace_skill_versions(
          id, skill_id, version, name, description, category, status, bundle_key,
          bundle_sha256, files_json, icon_key, created_at
        ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)`,
            )
              .bind(
                versionId,
                skillId,
                version,
                preview.name,
                preview.description,
                input.category,
                autoApprove ? "approved" : "pending",
                bundleKey,
                sha256(input.archive),
                JSON.stringify(preview.files),
                iconKey,
                now,
              )
              .run(),
          );
          yield* marketplaceCall(() =>
            bindings.DB.prepare(
              "INSERT INTO marketplace_skill_submissions(id, user_id, is_new_skill, created_at) VALUES (?, ?, ?, ?)",
            )
              .bind(versionId, input.user.id, input.skillId ? 0 : 1, now)
              .run(),
          );
          if (input.showCreatorAvatar !== undefined)
            yield* this.setCreatorAvatar(input.user.id, skillId, input.showCreatorAvatar);
          if (autoApprove) {
            yield* marketplaceCall(() =>
              bindings.DB.prepare("UPDATE marketplace_skill_versions SET reviewed_at = ? WHERE id = ?")
                .bind(now, versionId)
                .run(),
            );
            yield* marketplaceCall(() =>
              bindings.DB.prepare(
                "UPDATE marketplace_skills SET approved_version_id = ?, updated_at = ? WHERE id = ? AND owner_user_id = ?",
              )
                .bind(versionId, now, skillId, input.user.id)
                .run(),
            );
          }
          yield* marketplaceCall(() =>
            bindings.DB.prepare("UPDATE marketplace_skills SET updated_at = ? WHERE id = ?").bind(now, skillId).run(),
          );
        }).pipe(Effect.result);
        if (Result.isFailure(operationResult)) {
          const error = operationResult.failure;
          yield* marketplaceCall(() =>
            Promise.allSettled([
              bindings.SKILLS.delete(bundleKey),
              ...(iconKey ? [bindings.SKILLS.delete(iconKey)] : []),
            ]),
          );
          if (!input.skillId) {
            yield* marketplaceCall(() =>
              bindings.DB.prepare("DELETE FROM marketplace_skills WHERE id = ? AND approved_version_id IS NULL")
                .bind(skillId)
                .run(),
            );
          }
          return yield* Effect.fail(marketplaceError(error));
        }
        if (prunedVersions.length > 0) {
          const old = prunedVersions;
          yield* marketplaceCall(() =>
            Promise.all(
              old.map((row) =>
                bindings.DB.prepare("DELETE FROM marketplace_skill_versions WHERE id = ?").bind(row.id).run(),
              ),
            ),
          );
          yield* marketplaceCall(() =>
            Promise.allSettled(
              old.flatMap((row) =>
                [row.bundle_key, row.icon_key, row.card_key].flatMap((key) =>
                  key ? [bindings.SKILLS.delete(key)] : [],
                ),
              ),
            ),
          );
        }
        const submitted: SubmissionRow = {
          id: versionId,
          skill_id: skillId,
          slug: preview.slug,
          name: preview.name,
          description: preview.description,
          category: input.category,
          version,
          status: autoApprove ? "approved" : "pending",
          rejection_note: null,
          icon_key: iconKey,
          created_at: now,
          show_creator_avatar:
            input.showCreatorAvatar === undefined
              ? ((yield* marketplaceCall(() =>
                  bindings.DB.prepare("SELECT show_creator_avatar FROM marketplace_skills WHERE id = ?")
                    .bind(skillId)
                    .first<{ show_creator_avatar: number }>(),
                ))?.show_creator_avatar ?? 0)
              : Number(input.showCreatorAvatar),
        };
        return yield* marketplaceDecode(() => submission(submitted));
      }),
    )().pipe(Effect.provide(MarketplaceStorage.layer(this.bindings)));
  }

  content(skillId: string) {
    return Effect.fn("SkillMarketplace.content")(() =>
      Effect.gen({ self: this }, function* () {
        const bindings = yield* MarketplaceStorage;

        const row = yield* this.approvedRowEffect(skillId);
        if (!row)
          return yield* Effect.fail(
            marketplaceError(new SkillMarketplaceError(404, "skill_not_found", "The skill was not found.")),
          );
        const version = yield* marketplaceCall(() =>
          bindings.DB.prepare("SELECT bundle_key FROM marketplace_skill_versions WHERE id = ?")
            .bind(row.version_id)
            .first<{ bundle_key: string }>(),
        );
        const object = version ? yield* marketplaceCall(() => bindings.SKILLS.get(version.bundle_key)) : null;
        if (!object)
          return yield* Effect.fail(
            marketplaceError(new SkillMarketplaceError(404, "bundle_not_found", "The skill bundle is unavailable.")),
          );
        return object;
      }),
    )().pipe(Effect.provide(MarketplaceStorage.layer(this.bindings)));
  }

  versionContent(skillId: string, versionId: string) {
    return Effect.fn("SkillMarketplace.versionContent")(() =>
      Effect.gen({ self: this }, function* () {
        const bindings = yield* MarketplaceStorage;

        const row = yield* this.approvedVersionRowEffect(skillId, versionId);
        if (!row)
          return yield* Effect.fail(
            marketplaceError(
              new SkillMarketplaceError(404, "skill_version_not_found", "The approved skill version was not found."),
            ),
          );
        const object = yield* marketplaceCall(() => bindings.SKILLS.get(row.bundle_key));
        if (!object)
          return yield* Effect.fail(
            marketplaceError(new SkillMarketplaceError(404, "bundle_not_found", "The skill bundle is unavailable.")),
          );
        return object;
      }),
    )().pipe(Effect.provide(MarketplaceStorage.layer(this.bindings)));
  }

  icon(skillId: string) {
    return Effect.fn("SkillMarketplace.icon")(() =>
      Effect.gen({ self: this }, function* () {
        const bindings = yield* MarketplaceStorage;

        const row = yield* this.approvedRowEffect(skillId);
        const iconKey = row?.icon_key;
        if (!iconKey) return null;
        return yield* marketplaceCall(() => bindings.SKILLS.get(iconKey));
      }),
    )().pipe(Effect.provide(MarketplaceStorage.layer(this.bindings)));
  }

  recordInstall(skillId: string, userId: string, receiptId: string) {
    return Effect.fn("SkillMarketplace.recordInstall")(() =>
      Effect.gen({ self: this }, function* () {
        const bindings = yield* MarketplaceStorage;

        const row = yield* this.approvedRowEffect(skillId);
        if (!row)
          return yield* Effect.fail(
            marketplaceError(new SkillMarketplaceError(404, "skill_not_found", "The skill was not found.")),
          );
        const inserted = yield* marketplaceCall(() =>
          bindings.DB.prepare(
            "INSERT OR IGNORE INTO marketplace_skill_install_receipts(receipt_id, skill_id, user_id, created_at) VALUES (?, ?, ?, ?)",
          )
            .bind(receiptId, skillId, userId, Date.now())
            .run(),
        );
        if (inserted.meta.changes === 1) {
          yield* marketplaceCall(() =>
            bindings.DB.prepare("UPDATE marketplace_skills SET installs = installs + 1 WHERE id = ?")
              .bind(skillId)
              .run(),
          );
        }
      }),
    )().pipe(Effect.provide(MarketplaceStorage.layer(this.bindings)));
  }

  review(versionId: string, action: "approve" | "reject", rejectionNote?: string) {
    return Effect.fn("SkillMarketplace.review")(() =>
      Effect.gen({ self: this }, function* () {
        const bindings = yield* MarketplaceStorage;

        const now = Date.now();
        const row = yield* marketplaceCall(() =>
          bindings.DB.prepare("SELECT skill_id, status FROM marketplace_skill_versions WHERE id = ?")
            .bind(versionId)
            .first<{ skill_id: string; status: string }>(),
        );
        if (!row)
          return yield* Effect.fail(
            marketplaceError(new SkillMarketplaceError(404, "submission_not_found", "The submission was not found.")),
          );
        if (row.status !== "pending")
          return yield* Effect.fail(
            marketplaceError(
              new SkillMarketplaceError(409, "already_reviewed", "The submission was already reviewed."),
            ),
          );
        if (action === "reject" && !rejectionNote?.trim()) {
          return yield* Effect.fail(
            marketplaceError(
              new SkillMarketplaceError(400, "rejection_note_required", "A rejection note is required."),
            ),
          );
        }
        const reviewed = yield* marketplaceCall(() =>
          bindings.DB.prepare(
            "UPDATE marketplace_skill_versions SET status = ?, rejection_note = ?, reviewed_at = ? WHERE id = ? AND status = 'pending' RETURNING id",
          )
            .bind(
              action === "approve" ? "approved" : "rejected",
              action === "reject" ? rejectionNote?.trim() : null,
              now,
              versionId,
            )
            .first<{ id: string }>(),
        );
        if (!reviewed)
          return yield* Effect.fail(
            marketplaceError(
              new SkillMarketplaceError(409, "already_reviewed", "The submission was already reviewed."),
            ),
          );
        if (action === "approve") {
          yield* marketplaceCall(() =>
            bindings.DB.prepare("UPDATE marketplace_skills SET approved_version_id = ?, updated_at = ? WHERE id = ?")
              .bind(versionId, now, row.skill_id)
              .run(),
          );
        }
      }),
    )().pipe(Effect.provide(MarketplaceStorage.layer(this.bindings)));
  }

  /** Unpublish: only the owner removes a listing. A missing or foreign listing answers 404 in both cases. */
  remove(userId: string, skillId: string) {
    return Effect.fn("SkillMarketplace.remove")(() =>
      Effect.gen({ self: this }, function* () {
        const bindings = yield* MarketplaceStorage;

        const versions = yield* marketplaceCall(() =>
          bindings.DB.prepare(
            `SELECT versions.bundle_key, versions.icon_key, versions.card_key
       FROM marketplace_skill_versions versions
       JOIN marketplace_skills skills ON skills.id = versions.skill_id
       WHERE skills.id = ? AND skills.owner_user_id = ?`,
          )
            .bind(skillId, userId)
            .all<{ bundle_key: string; icon_key: string | null; card_key: string | null }>(),
        );
        const deleted = yield* marketplaceCall(() =>
          bindings.DB.prepare("DELETE FROM marketplace_skills WHERE id = ? AND owner_user_id = ?")
            .bind(skillId, userId)
            .run(),
        );
        if (!deleted.meta.changes)
          return yield* Effect.fail(
            marketplaceError(new SkillMarketplaceError(404, "skill_not_found", "The owned skill was not found.")),
          );
        yield* marketplaceCall(() =>
          Promise.allSettled(
            versions.results.flatMap((row) => [
              bindings.SKILLS.delete(row.bundle_key),
              ...(row.icon_key ? [bindings.SKILLS.delete(row.icon_key)] : []),
              ...(row.card_key ? [bindings.SKILLS.delete(row.card_key)] : []),
            ]),
          ),
        );
      }),
    )().pipe(Effect.provide(MarketplaceStorage.layer(this.bindings)));
  }

  pending() {
    return Effect.fn("SkillMarketplace.pending")(() =>
      Effect.gen({ self: this }, function* () {
        const bindings = yield* MarketplaceStorage;

        const result = yield* marketplaceCall(() =>
          bindings.DB.prepare(
            `SELECT versions.id, versions.skill_id, skills.slug, versions.name, versions.description,
              versions.category, versions.version, versions.status, versions.rejection_note,
              versions.icon_key, versions.created_at, skills.show_creator_avatar
       FROM marketplace_skill_versions versions JOIN marketplace_skills skills ON skills.id = versions.skill_id
       WHERE versions.status = 'pending' ORDER BY versions.created_at`,
          ).all<SubmissionRow>(),
        );
        return yield* marketplaceDecode(() => result.results.map(submission));
      }),
    )().pipe(Effect.provide(MarketplaceStorage.layer(this.bindings)));
  }

  setFeatured(skillId: string, featured: boolean) {
    return Effect.fn("SkillMarketplace.setFeatured")(() =>
      Effect.gen({ self: this }, function* () {
        const bindings = yield* MarketplaceStorage;

        const result = yield* marketplaceCall(() =>
          bindings.DB.prepare(
            "UPDATE marketplace_skills SET featured = ? WHERE id = ? AND approved_version_id IS NOT NULL",
          )
            .bind(featured ? 1 : 0, skillId)
            .run(),
        );
        if (result.meta.changes !== 1)
          return yield* Effect.fail(
            marketplaceError(new SkillMarketplaceError(404, "skill_not_found", "The skill was not found.")),
          );
      }),
    )().pipe(Effect.provide(MarketplaceStorage.layer(this.bindings)));
  }

  setVerified(skillId: string, verified: boolean) {
    return Effect.fn("SkillMarketplace.setVerified")(() =>
      Effect.gen({ self: this }, function* () {
        const bindings = yield* MarketplaceStorage;

        const result = yield* marketplaceCall(() =>
          bindings.DB.prepare(
            "UPDATE marketplace_skills SET verified = ? WHERE id = ? AND approved_version_id IS NOT NULL",
          )
            .bind(verified ? 1 : 0, skillId)
            .run(),
        );
        if (result.meta.changes !== 1)
          return yield* Effect.fail(
            marketplaceError(new SkillMarketplaceError(404, "skill_not_found", "The skill was not found.")),
          );
      }),
    )().pipe(Effect.provide(MarketplaceStorage.layer(this.bindings)));
  }

  private approvedRowEffect(
    skillId: string,
  ): Effect.Effect<ApprovedRow | null, SkillMarketplaceError | SkillMarketplaceStorageError, MarketplaceStorage> {
    return Effect.fn("SkillMarketplace.approvedRow")(() =>
      Effect.gen({ self: this }, function* () {
        const bindings = yield* MarketplaceStorage;

        return yield* marketplaceCall(() =>
          bindings.DB.prepare(
            `SELECT skills.id, skills.slug, skills.installs, skills.featured, skills.verified, skills.updated_at,
              versions.id AS version_id, versions.name, versions.description, versions.category,
              versions.version, versions.bundle_key, versions.bundle_sha256, versions.files_json, versions.icon_key, versions.card_key,
              skills.show_creator_avatar, users.avatar_url AS creator_avatar_url, users.name AS creator_name
       FROM marketplace_skills skills
       JOIN marketplace_skill_versions versions ON versions.id = skills.approved_version_id
       JOIN users ON users.id = skills.owner_user_id
       WHERE skills.id = ?`,
          )
            .bind(skillId)
            .first<ApprovedRow>(),
        );
      }),
    )();
  }

  private approvedVersionRowEffect(
    skillId: string,
    versionId: string,
  ): Effect.Effect<ApprovedRow | null, SkillMarketplaceError | SkillMarketplaceStorageError, MarketplaceStorage> {
    return Effect.fn("SkillMarketplace.approvedVersionRow")(() =>
      Effect.gen({ self: this }, function* () {
        const bindings = yield* MarketplaceStorage;

        return yield* marketplaceCall(() =>
          bindings.DB.prepare(
            `SELECT skills.id, skills.slug, skills.installs, skills.featured, skills.verified, skills.updated_at,
              versions.name, versions.description, versions.category, versions.version,
              versions.id AS version_id, versions.bundle_key, versions.bundle_sha256,
              versions.files_json, versions.icon_key, skills.show_creator_avatar, users.avatar_url AS creator_avatar_url, users.name AS creator_name
       FROM marketplace_skills skills
       JOIN marketplace_skill_versions versions ON versions.skill_id = skills.id
       JOIN users ON users.id = skills.owner_user_id
       WHERE skills.id = ? AND versions.id = ? AND versions.status = 'approved'`,
          )
            .bind(skillId, versionId)
            .first<ApprovedRow>(),
        );
      }),
    )();
  }
}

export class SkillMarketplaceError extends Schema.TaggedError<SkillMarketplaceError>()("SkillMarketplaceError", {
  status: Schema.Number,
  code: Schema.String,
  message: Schema.String,
}) {
  constructor(status: number, code: string, message: string) {
    super({ status, code, message });
  }
}

function enforceSubmissionLimits(input: { skillCount?: number; versionCount?: number }): void {
  if ((input.skillCount ?? 0) >= MAX_SKILLS_PER_USER) {
    throw new SkillMarketplaceError(409, "skill_limit", `You can submit up to ${MAX_SKILLS_PER_USER} skills.`);
  }
  if ((input.versionCount ?? 0) >= MAX_VERSIONS_PER_SKILL) {
    throw new SkillMarketplaceError(
      409,
      "skill_version_limit",
      `Each skill can have up to ${MAX_VERSIONS_PER_SKILL} submitted versions.`,
    );
  }
}

// `upload`: the file rules for a new community skill. Stored skills (the catalog) are read without them.
function inspectSkillArchive(bytes: Uint8Array, upload = false): SkillArchivePreview {
  if (bytes.byteLength === 0 || bytes.byteLength > MAX_ARCHIVE_BYTES) {
    throw new SkillMarketplaceError(413, "bundle_too_large", "The skill bundle must be under 10 MB.");
  }
  let entries: Record<string, Uint8Array>;
  let expandedSize = 0;
  let fileCount = 0;
  let limitsExceeded = false;
  try {
    entries = unzipSync(bytes, {
      filter: (file) => {
        fileCount += 1;
        expandedSize += file.originalSize;
        limitsExceeded = fileCount > MAX_FILES || expandedSize > MAX_ARCHIVE_BYTES;
        if (limitsExceeded) throw new Error("Archive limits exceeded.");
        return true;
      },
    });
  } catch {
    if (limitsExceeded)
      throw new SkillMarketplaceError(413, "bundle_too_large", "The expanded skill exceeds marketplace limits.");
    throw new SkillMarketplaceError(400, "invalid_archive", "The skill ZIP is invalid.");
  }
  const rawFiles = Object.entries(entries).filter(([name]) => !name.endsWith("/"));
  if (rawFiles.length === 0 || rawFiles.length > MAX_FILES) {
    throw new SkillMarketplaceError(400, "invalid_archive", `A skill must contain between 1 and ${MAX_FILES} files.`);
  }
  const root = commonWrapper(rawFiles.map(([name]) => name));
  const normalized = rawFiles.map(([name, data]) => [root ? name.slice(root.length + 1) : name, data] as const);
  let total = 0;
  for (const [name, data] of normalized) {
    total += data.byteLength;
    validateArchivePath(name);
    if (total > MAX_ARCHIVE_BYTES)
      throw new SkillMarketplaceError(413, "bundle_too_large", "The expanded skill must be under 10 MB.");
  }
  const skillFile = normalized.find(([name]) => name === "SKILL.md")?.[1];
  if (!skillFile)
    throw new SkillMarketplaceError(400, "skill_file_missing", "The bundle must contain SKILL.md at its root.");
  if (upload) for (const [name, data] of normalized) validateArchiveContent(name, data);
  const text = new TextDecoder("utf-8", { fatal: true }).decode(skillFile);
  const metadata = parseSkillMetadata(text);
  return { ...metadata, slug: slugify(metadata.name), files: normalized.map(([name]) => name).sort() };
}

function parseSkillMetadata(
  text: string,
): Pick<SkillArchivePreview, "name" | "description" | "instructions" | "examplePrompt"> {
  const match = text.match(/^---\s*\r?\n([\s\S]*?)\r?\n---(?:\r?\n|$)/u);
  if (!match) throw new SkillMarketplaceError(400, "invalid_skill", "SKILL.md must begin with YAML frontmatter.");
  let value: unknown;
  try {
    value = parseYaml(match[1] ?? "");
  } catch {
    throw new SkillMarketplaceError(400, "invalid_skill", "SKILL.md frontmatter is invalid.");
  }
  if (!isDynamicRecord(value)) throw new SkillMarketplaceError(400, "invalid_skill", "SKILL.md metadata is invalid.");
  const name = isString(value.name) ? value.name.trim() : "";
  const description = isString(value.description) ? value.description.trim() : "";
  if (
    name.length < 2 ||
    [...name].some((char) => char.charCodeAt(0) < 32 || char === "\u007f" || char === "<" || char === ">")
  ) {
    throw new SkillMarketplaceError(
      400,
      "invalid_skill",
      "The skill name needs 2 to 80 characters, with no control characters or angle brackets.",
    );
  }
  if (!name || name.length > 80 || !description || description.length > SKILL_DESCRIPTION_MAX_LENGTH) {
    throw new SkillMarketplaceError(
      400,
      "invalid_skill",
      "SKILL.md needs a name and description within marketplace limits.",
    );
  }
  const example = value["example-prompt"];
  const examplePrompt = isString(example) ? example.trim() : "";
  return {
    name,
    description,
    instructions: text.slice(match[0].length).trim(),
    ...(examplePrompt && examplePrompt.length <= 1_000 ? { examplePrompt } : {}),
  };
}

function validateArchivePath(name: string): void {
  const normalized = name.replaceAll("\\", "/");
  const parts = normalized.split("/");
  if (!name || normalized.startsWith("/") || parts.some((part) => !part || part === "." || part === "..")) {
    throw new SkillMarketplaceError(400, "unsafe_archive", "The skill contains an unsafe path.");
  }
  const basename = parts.at(-1)?.toLowerCase() ?? "";
  if (
    parts.includes(".git") ||
    parts.includes("node_modules") ||
    FORBIDDEN_NAMES.has(basename) ||
    NESTED_ARCHIVE.test(basename) ||
    /private.*key/iu.test(basename)
  ) {
    throw new SkillMarketplaceError(400, "unsafe_archive", `The skill contains a forbidden file: ${name}`);
  }
}

function validateArchiveContent(name: string, data: Uint8Array): void {
  const basename = (name.replaceAll("\\", "/").split("/").at(-1) ?? "").toLowerCase();
  const dot = basename.lastIndexOf(".");
  const extension = dot > 0 ? basename.slice(dot + 1) : dot === 0 ? basename.slice(1) : "";
  const allowed = extension ? ALLOWED_EXTENSIONS.has(extension) : EXTENSIONLESS_TEXT.has(basename);
  if (!allowed) {
    throw new SkillMarketplaceError(
      400,
      "unsupported_file",
      `The skill contains a file type that is not allowed: ${name}`,
    );
  }
  const isImageOrPdf = ["png", "jpg", "jpeg", "gif", "webp", "pdf"].includes(extension);
  const executable =
    BINARY_MAGIC.some((magic) => magic.every((byte, index) => data[index] === byte)) ||
    (data[0] === 0x4d && data[1] === 0x5a && data.subarray(2, 64).includes(0)); // Windows PE ("MZ")
  if (executable) {
    throw new SkillMarketplaceError(400, "executable_file", `The skill contains an executable binary: ${name}`);
  }
  // A text file holds no NUL byte. An image or a PDF is binary by nature.
  if (!isImageOrPdf && data.subarray(0, 8192).includes(0)) {
    throw new SkillMarketplaceError(400, "executable_file", `The skill contains a binary file: ${name}`);
  }
}

function commonWrapper(names: string[]): string | null {
  const roots = new Set(names.map((name) => name.replaceAll("\\", "/").split("/")[0]));
  return roots.size === 1 && names.every((name) => name.includes("/")) ? ([...roots][0] ?? null) : null;
}

/** A name without case and punctuation: "Meeting-Actions!" and "meeting actions" are the same. */
function looseName(name: string): string {
  return name
    .normalize("NFKC")
    .toLowerCase()
    .replace(/[^a-z0-9]+/gu, "");
}

/** True when a name equals, starts with, contains or nearly equals (1 or 2 letters off) a reserved name. */
function nameTooClose(wanted: string, ...reserved: string[]): boolean {
  return reserved.some((other) => {
    if (!other) return false;
    if (wanted === other) return true;
    if (other.length >= 4 && wanted.includes(other)) return true;
    return wanted.length >= 6 && other.length >= 6 && editDistance(wanted, other) <= 2;
  });
}

function editDistance(a: string, b: string): number {
  if (Math.abs(a.length - b.length) > 2) return 3;
  let previous = Array.from({ length: b.length + 1 }, (_, index) => index);
  for (let row = 1; row <= a.length; row += 1) {
    const current = [row];
    for (let col = 1; col <= b.length; col += 1) {
      const cost = a[row - 1] === b[col - 1] ? 0 : 1;
      current[col] = Math.min((previous[col] ?? 0) + 1, (current[col - 1] ?? 0) + 1, (previous[col - 1] ?? 0) + cost);
    }
    previous = current;
  }
  return previous[b.length] ?? 3;
}

function slugify(name: string): string {
  const slug = name
    .toLowerCase()
    .normalize("NFKD")
    .replace(/[^a-z0-9]+/gu, "-")
    .replace(/^-|-$/gu, "")
    .slice(0, 64);
  if (!slug) throw new SkillMarketplaceError(400, "invalid_skill", "The skill name cannot form a valid slug.");
  return slug;
}

function sha256(bytes: Uint8Array): string {
  return createHash("sha256").update(bytes).digest("hex");
}
function parseFiles(value: string): string[] {
  const parsed = JSON.parse(value);
  return Array.isArray(parsed) ? parsed : [];
}
function iconUrl(row: {
  id?: string;
  skill_id?: string;
  version_id?: string;
  status?: string;
  icon_key: string | null;
}): string | null {
  if (!row.icon_key) return null;
  const skillId = row.skill_id ?? row.id;
  const versionId = row.version_id ?? (row.skill_id ? row.id : undefined);
  const cacheKey = row.status ? `${versionId}-${row.status}` : versionId;
  return `/v1/skills/${skillId}/icon${cacheKey ? `?v=${encodeURIComponent(cacheKey)}` : ""}`;
}
function skillListOrder(
  sort: MarketplaceSkillSort | undefined,
  value: string | undefined,
): {
  orderBy: string;
  clause: { sql: string; values: unknown[] } | null;
  nextCursor: (last: ApprovedRow) => string;
} {
  if (sort === "updated") {
    const cursor = decodeMarketplaceCursor(value, "recent");
    return {
      orderBy: "skills.updated_at DESC, skills.id DESC",
      clause: cursor
        ? {
            sql: "(skills.updated_at < ? OR (skills.updated_at = ? AND skills.id < ?))",
            values: [cursor.updatedAt, cursor.updatedAt, cursor.id],
          }
        : null,
      nextCursor: (last) => encodeMarketplaceCursor("recent", { updatedAt: last.updated_at, id: last.id }),
    };
  }
  if (sort === "name") {
    const cursor = decodeMarketplaceCursor(value, "name");
    return {
      orderBy: "lower(versions.name) ASC, skills.id ASC",
      clause: cursor
        ? {
            sql: "(lower(versions.name) > lower(?) OR (lower(versions.name) = lower(?) AND skills.id > ?))",
            values: [cursor.name, cursor.name, cursor.id],
          }
        : null,
      nextCursor: (last) => encodeMarketplaceCursor("name", { name: last.name, id: last.id }),
    };
  }
  const order: MarketplaceSort = sort === "installs" ? "installs" : "updated";
  const cursor = decodeMarketplaceCursor(value, order);
  const primary = order === "installs" ? "skills.installs" : "skills.featured";
  return {
    orderBy: `${primary} DESC, skills.updated_at DESC, skills.id DESC`,
    clause:
      cursor && !("legacyUpdatedAt" in cursor)
        ? {
            sql: `(${primary} < ? OR (${primary} = ? AND (skills.updated_at < ? OR (skills.updated_at = ? AND skills.id < ?))))`,
            values: [cursor.primary, cursor.primary, cursor.updatedAt, cursor.updatedAt, cursor.id],
          }
        : null,
    nextCursor: (last) =>
      encodeMarketplaceCursor(order, {
        primary: order === "installs" ? last.installs : last.featured,
        updatedAt: last.updated_at,
        id: last.id,
      }),
  };
}

function publicSummary(row: ApprovedRow) {
  return {
    id: row.id,
    slug: row.slug,
    name: row.name,
    description: row.description,
    category: row.category,
    creatorName: marketplaceCreatorName(row.creator_name),
    creatorAvatarUrl: row.show_creator_avatar === 1 ? row.creator_avatar_url : null,
    version: row.version,
    installs: row.installs,
    featured: row.featured === 1,
    verified: row.verified === 1,
    iconUrl: iconUrl(row),
    updatedAt: new Date(row.updated_at).toISOString(),
  };
}
function submission(row: SubmissionRow) {
  return {
    id: row.id,
    skillId: row.skill_id,
    showCreatorAvatar: row.show_creator_avatar === 1,
    slug: row.slug,
    name: row.name,
    description: row.description,
    category: row.category,
    version: row.version,
    status: row.status,
    rejectionNote: row.rejection_note,
    iconUrl: iconUrl(row),
    createdAt: new Date(row.created_at).toISOString(),
  };
}

class SkillMarketplaceStorageError extends Schema.TaggedError<SkillMarketplaceStorageError>()(
  "SkillMarketplaceStorageError",
  { message: Schema.String },
) {}
const marketplaceError = (error: unknown): SkillMarketplaceError | SkillMarketplaceStorageError =>
  error instanceof SkillMarketplaceError
    ? error
    : new SkillMarketplaceStorageError({
        message: error instanceof Error ? error.message : "Marketplace operation failed.",
      });
const marketplaceCall = <A>(operation: () => Promise<A>) =>
  Effect.tryPromise({ try: operation, catch: marketplaceError });
const marketplaceDecode = <A>(operation: () => A) => Effect.try({ try: operation, catch: marketplaceError });

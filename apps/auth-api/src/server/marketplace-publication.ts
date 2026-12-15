import { readFile } from "node:fs/promises";
import { join } from "node:path";
import { isDynamicRecord, isNumber, isString } from "@codebot/contracts/runtime-values";

// The approved CodeBot launch catalog (marketplace/production-catalog, built by scripts/build-production-catalog.ts):
// reading the built artifacts and the SQL that publishes them. The Worker publisher and the Bun account service
// seed (src/bun/marketplace-seed.ts) share it.

export const owner = {
  id: "codebot-production-catalog",
  identityKey: "codebot-production-catalog",
  email: "catalog@codebot.example",
  name: "CodeBot",
  avatarUrl: "https://codebot.example/icon-192x192.png",
} as const;

export interface PublishedSkill {
  featured: boolean;
  id: string;
  versionId: string;
  icon: string;
  slug: string;
  name: string;
  description: string;
  category: string;
  version: number;
  bundle: string;
  bundleSha256: string;
  files: string[];
}

export interface PublishedAgent {
  featured: boolean;
  category: string;
  id: string;
  versionId: string;
  name: string;
  title: string;
  description: string;
  avatarSeed: string;
  avatarHue: number;
  version: number;
  skills: unknown[];
  routines: unknown[];
}

export interface Publication {
  catalogVersion: string;
  skills: PublishedSkill[];
  agents: PublishedAgent[];
  retiredAgents: string[];
}

/** `verified` marks new listings "Verified by CodeBot"; a rerun keeps the current mark of each listing. */
export function createPublicationSql(
  publication: Publication,
  publishedAt: number,
  options: { verified?: boolean } = {},
): string {
  const verified = options.verified ? 1 : 0;
  const statements = [
    "PRAGMA foreign_keys = ON;",
    `INSERT INTO users(id, identity_key, email, name, avatar_url, created_at, updated_at) VALUES (${sql(owner.id)}, ${sql(owner.identityKey)}, ${sql(owner.email)}, ${sql(owner.name)}, ${sql(owner.avatarUrl)}, ${publishedAt}, ${publishedAt}) ON CONFLICT(id) DO UPDATE SET identity_key = excluded.identity_key, email = excluded.email, name = excluded.name, avatar_url = excluded.avatar_url, updated_at = excluded.updated_at;`,
  ];

  for (const skill of publication.skills) {
    const bundleKey = remoteBundleKey(skill);
    statements.push(
      `INSERT INTO marketplace_skills(id, slug, owner_user_id, approved_version_id, installs, featured, verified, show_creator_avatar, created_at, updated_at) VALUES (${sql(skill.id)}, ${sql(skill.slug)}, ${sql(owner.id)}, NULL, 0, ${skill.featured ? 1 : 0}, ${verified}, 1, ${publishedAt}, ${publishedAt}) ON CONFLICT(id) DO UPDATE SET slug = excluded.slug, owner_user_id = excluded.owner_user_id, show_creator_avatar = excluded.show_creator_avatar, updated_at = excluded.updated_at;`,
      `INSERT INTO marketplace_skill_versions(id, skill_id, version, name, description, category, status, rejection_note, bundle_key, bundle_sha256, files_json, icon_key, created_at, reviewed_at) VALUES (${sql(skill.versionId)}, ${sql(skill.id)}, ${skill.version}, ${sql(skill.name)}, ${sql(skill.description)}, ${sql(skill.category)}, 'approved', NULL, ${sql(bundleKey)}, ${sql(skill.bundleSha256)}, ${sql(JSON.stringify(skill.files))}, ${sql(remoteIconKey(skill))}, ${publishedAt}, ${publishedAt}) ON CONFLICT(id) DO NOTHING;`,
      `UPDATE marketplace_skill_versions SET icon_key = ${sql(remoteIconKey(skill))} WHERE id = ${sql(skill.versionId)};`,
      `UPDATE marketplace_skills SET approved_version_id = ${sql(skill.versionId)}, updated_at = ${publishedAt} WHERE id = ${sql(skill.id)} AND NOT EXISTS (SELECT 1 FROM marketplace_skill_versions current WHERE current.id = marketplace_skills.approved_version_id AND current.version > ${skill.version});`,
    );
  }

  for (const agent of publication.agents) {
    statements.push(
      `INSERT INTO marketplace_agents(id, owner_user_id, approved_version_id, installs, featured, verified, show_creator_avatar, created_at, updated_at) VALUES (${sql(agent.id)}, ${sql(owner.id)}, NULL, 0, ${agent.featured ? 1 : 0}, ${verified}, 1, ${publishedAt}, ${publishedAt}) ON CONFLICT(id) DO UPDATE SET owner_user_id = excluded.owner_user_id, show_creator_avatar = excluded.show_creator_avatar, updated_at = excluded.updated_at;`,
      `INSERT INTO marketplace_agent_versions(id, agent_id, version, name, title, description, avatar_seed, avatar_hue, avatar_key, skills_json, routines_json, category, status, rejection_note, created_at, reviewed_at) VALUES (${sql(agent.versionId)}, ${sql(agent.id)}, ${agent.version}, ${sql(agent.name)}, ${sql(agent.title)}, ${sql(agent.description)}, ${sql(agent.avatarSeed)}, ${agent.avatarHue}, NULL, ${sql(JSON.stringify(agent.skills))}, ${sql(JSON.stringify(agent.routines))}, ${sql(agent.category)}, 'approved', NULL, ${publishedAt}, ${publishedAt}) ON CONFLICT(id) DO NOTHING;`,
      `UPDATE marketplace_agents SET approved_version_id = ${sql(agent.versionId)}, updated_at = ${publishedAt} WHERE id = ${sql(agent.id)} AND NOT EXISTS (SELECT 1 FROM marketplace_agent_versions current WHERE current.id = marketplace_agents.approved_version_id AND current.version > ${agent.version});`,
    );
  }

  for (const slug of publication.retiredAgents) {
    statements.push(
      `UPDATE marketplace_agents SET approved_version_id = NULL, featured = 0, updated_at = ${publishedAt} WHERE id = ${sql(`codebot-curated-agent-${slug}`)} AND owner_user_id = ${sql(owner.id)};`,
    );
  }

  return `${statements.join("\n")}\n`;
}

export async function readPublication(root: string): Promise<Publication> {
  const [catalogText, agentText] = await Promise.all([
    readFile(join(root, "catalog.json"), "utf8"),
    readFile(join(root, "agents.json"), "utf8"),
  ]);
  const catalogValue = JSON.parse(catalogText);
  const agentValue = JSON.parse(agentText);
  if (!isDynamicRecord(catalogValue) || !isString(catalogValue.catalogVersion) || !Array.isArray(catalogValue.skills)) {
    throw new Error("Generated production skill catalog is invalid.");
  }
  if (
    !isDynamicRecord(agentValue) ||
    agentValue.catalogVersion !== catalogValue.catalogVersion ||
    !Array.isArray(agentValue.agents)
  ) {
    throw new Error("Generated production agent catalog is invalid.");
  }
  return {
    catalogVersion: catalogValue.catalogVersion,
    skills: catalogValue.skills.map(parseSkill),
    agents: agentValue.agents.map(parseAgent),
    retiredAgents: parseRetiredAgents(agentValue.retired),
  };
}

function parseRetiredAgents(value: unknown): string[] {
  if (value === undefined) return [];
  if (!isDynamicRecord(value) || !Array.isArray(value.agents) || !value.agents.every(isString)) {
    throw new Error("Generated production agent catalog has an invalid retired list.");
  }
  return value.agents;
}

function parseSkill(value: unknown): PublishedSkill {
  if (
    !isDynamicRecord(value) ||
    typeof value.featured !== "boolean" ||
    !isString(value.id) ||
    !isString(value.versionId) ||
    !isString(value.slug) ||
    !isString(value.name) ||
    !isString(value.description) ||
    !isString(value.category) ||
    !isNumber(value.version) ||
    !isString(value.bundle) ||
    !isString(value.icon) ||
    !isString(value.bundleSha256) ||
    !Array.isArray(value.files) ||
    !value.files.every(isString)
  ) {
    throw new Error("Generated production catalog contains an invalid skill.");
  }
  return {
    featured: value.featured,
    id: value.id,
    versionId: value.versionId,
    slug: value.slug,
    name: value.name,
    description: value.description,
    category: value.category,
    version: value.version,
    bundle: value.bundle,
    icon: value.icon,
    bundleSha256: value.bundleSha256,
    files: value.files,
  };
}

function parseAgent(value: unknown): PublishedAgent {
  if (
    !isDynamicRecord(value) ||
    typeof value.featured !== "boolean" ||
    !isString(value.id) ||
    !isString(value.versionId) ||
    !isString(value.name) ||
    !isString(value.title) ||
    !isString(value.category) ||
    !isString(value.description) ||
    !isString(value.avatarSeed) ||
    !isNumber(value.avatarHue) ||
    !isNumber(value.version) ||
    !Array.isArray(value.skills) ||
    !Array.isArray(value.routines)
  ) {
    throw new Error("Generated production catalog contains an invalid agent.");
  }
  return {
    featured: value.featured,
    id: value.id,
    versionId: value.versionId,
    name: value.name,
    title: value.title,
    category: value.category,
    description: value.description,
    avatarSeed: value.avatarSeed,
    avatarHue: value.avatarHue,
    version: value.version,
    skills: value.skills,
    routines: value.routines,
  };
}

export function remoteBundleKey(skill: PublishedSkill): string {
  return `skills/${skill.id}/versions/${skill.versionId}.zip`;
}

export function remoteIconKey(skill: PublishedSkill): string {
  return `skills/${skill.id}/versions/${skill.versionId}.icon`;
}

function sql(value: string): string {
  return `'${value.replaceAll("'", "''")}'`;
}

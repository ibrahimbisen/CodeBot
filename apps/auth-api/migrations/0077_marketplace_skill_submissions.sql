-- One row per submitted skill version. The daily and the new-skill limits count this table, so an unpublish or a
-- pruned version does not reset them.
CREATE TABLE IF NOT EXISTS marketplace_skill_submissions (
  id TEXT PRIMARY KEY,
  user_id TEXT NOT NULL,
  is_new_skill INTEGER NOT NULL DEFAULT 0 CHECK(is_new_skill IN (0, 1)),
  created_at INTEGER NOT NULL
);

CREATE INDEX IF NOT EXISTS marketplace_skill_submissions_user ON marketplace_skill_submissions(user_id, created_at DESC);

INSERT OR IGNORE INTO marketplace_skill_submissions(id, user_id, is_new_skill, created_at)
SELECT versions.id, skills.owner_user_id, CASE WHEN versions.version = 1 THEN 1 ELSE 0 END, versions.created_at
FROM marketplace_skill_versions versions
JOIN marketplace_skills skills ON skills.id = versions.skill_id
WHERE skills.owner_user_id <> 'codebot-production-catalog';

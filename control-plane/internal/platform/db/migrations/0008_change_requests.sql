CREATE TABLE IF NOT EXISTS spec_commits (
    id              TEXT PRIMARY KEY,
    author_id       TEXT NOT NULL,
    author_name     TEXT NOT NULL,
    base_generation INTEGER NOT NULL DEFAULT 0,
    mode            TEXT NOT NULL DEFAULT 'merge' CHECK (mode IN ('merge', 'replace')),
    message         TEXT NOT NULL,
    payload_json    TEXT NOT NULL,
    payload_hash    TEXT NOT NULL,
    summary         TEXT NOT NULL DEFAULT '',
    created_at      TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS spec_prs (
    id                 TEXT PRIMARY KEY,
    number             INTEGER NOT NULL UNIQUE,
    title              TEXT NOT NULL,
    description        TEXT NOT NULL DEFAULT '',
    commit_id          TEXT NOT NULL,
    author_id          TEXT NOT NULL,
    author_name        TEXT NOT NULL,
    base_generation    INTEGER NOT NULL DEFAULT 0,
    mode               TEXT NOT NULL DEFAULT 'merge' CHECK (mode IN ('merge', 'replace')),
    payload_json       TEXT NOT NULL,
    payload_hash       TEXT NOT NULL,
    summary            TEXT NOT NULL DEFAULT '',
    status             TEXT NOT NULL DEFAULT 'open' CHECK (status IN ('open', 'merged', 'closed')),
    reviewer_id        TEXT NOT NULL DEFAULT '',
    reviewer_name      TEXT NOT NULL DEFAULT '',
    review_note        TEXT NOT NULL DEFAULT '',
    applied_generation INTEGER NOT NULL DEFAULT 0,
    created_at         TEXT NOT NULL,
    updated_at         TEXT NOT NULL,
    merged_at          TEXT NOT NULL DEFAULT ''
);

CREATE TABLE IF NOT EXISTS spec_pr_comments (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    pr_id       TEXT NOT NULL REFERENCES spec_prs(id) ON DELETE CASCADE,
    author_id   TEXT NOT NULL,
    author_name TEXT NOT NULL,
    body        TEXT NOT NULL,
    created_at  TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_spec_commits_author ON spec_commits(author_id, created_at DESC);
CREATE INDEX IF NOT EXISTS idx_spec_prs_status ON spec_prs(status, number DESC);
CREATE INDEX IF NOT EXISTS idx_spec_pr_comments_pr ON spec_pr_comments(pr_id, id ASC);

-- Add GitOps PR permissions to built-in roles and seed built-in 'contributor' role
UPDATE auth_roles
SET permissions_json = '["routes:read","routes:write","listeners:read","listeners:write","upstreams:read","upstreams:write","plugins:read","plugins:write","etps:read","etps:write","ssls:read","ssls:write","releases:read","releases:rollback","config:read","config:write","audit:read","spec:write","pr:read","spec:apply"]'
WHERE id = 'operator' AND builtin = 1;

UPDATE auth_roles
SET permissions_json = '["routes:read","listeners:read","upstreams:read","plugins:read","etps:read","ssls:read","releases:read","config:read","audit:read","pr:read"]'
WHERE id = 'viewer' AND builtin = 1;

INSERT OR IGNORE INTO auth_roles (id, name, description, permissions_json, builtin, created_at, updated_at) VALUES
('contributor', 'Spec Contributor', 'Read gateway state, draft private spec commits, and open Pull Requests for review (cannot apply directly).', '["routes:read","listeners:read","upstreams:read","plugins:read","etps:read","ssls:read","releases:read","config:read","audit:read","spec:write","pr:read"]', 1, '2026-01-01T00:00:00.000Z', '2026-01-01T00:00:00.000Z');

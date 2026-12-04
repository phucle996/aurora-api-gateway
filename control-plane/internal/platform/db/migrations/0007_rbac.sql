CREATE TABLE IF NOT EXISTS auth_roles (
    id               TEXT PRIMARY KEY,
    name             TEXT NOT NULL UNIQUE,
    description      TEXT NOT NULL DEFAULT '',
    permissions_json TEXT NOT NULL DEFAULT '[]',
    builtin          INTEGER NOT NULL DEFAULT 0 CHECK (builtin IN (0, 1)),
    created_at       TEXT NOT NULL,
    updated_at       TEXT NOT NULL
);

INSERT OR IGNORE INTO auth_roles (id, name, description, permissions_json, builtin, created_at, updated_at) VALUES
('admin', 'Administrator', 'Full unrestricted access to all Control Plane resources, RBAC, tokens, and backups.', '["*"]', 1, '2026-01-01T00:00:00.000Z', '2026-01-01T00:00:00.000Z'),
('operator', 'Gateway Operator', 'Manage routes, listeners, upstreams, plugins, ETPs, SSLs, declarative config, and release rollbacks.', '["routes:read","routes:write","listeners:read","listeners:write","upstreams:read","upstreams:write","plugins:read","plugins:write","etps:read","etps:write","ssls:read","ssls:write","releases:read","releases:rollback","config:read","config:write","audit:read"]', 1, '2026-01-01T00:00:00.000Z', '2026-01-01T00:00:00.000Z'),
('viewer', 'Viewer', 'Read-only visibility into gateway configuration, Spec v5 releases, and audit logs.', '["routes:read","listeners:read","upstreams:read","plugins:read","etps:read","ssls:read","releases:read","config:read","audit:read"]', 1, '2026-01-01T00:00:00.000Z', '2026-01-01T00:00:00.000Z');

CREATE TABLE _tmp_auth_sessions AS SELECT id, user_id, token_hash, expires_at, revoked_at, created_at FROM auth_sessions;
DROP TABLE auth_sessions;

CREATE TABLE auth_users_new (
    id                   TEXT PRIMARY KEY,
    username             TEXT NOT NULL UNIQUE,
    password_hash        TEXT NOT NULL,
    role                 TEXT NOT NULL DEFAULT 'viewer' REFERENCES auth_roles(id),
    disabled             INTEGER NOT NULL DEFAULT 0 CHECK (disabled IN (0, 1)),
    must_change_password INTEGER NOT NULL DEFAULT 0 CHECK (must_change_password IN (0, 1)),
    created_at           TEXT NOT NULL,
    updated_at           TEXT NOT NULL
);

INSERT INTO auth_users_new (id, username, password_hash, role, disabled, must_change_password, created_at, updated_at)
SELECT id, username, password_hash, role, disabled, must_change_password, created_at, updated_at FROM auth_users;

DROP TABLE auth_users;
ALTER TABLE auth_users_new RENAME TO auth_users;

CREATE TABLE auth_sessions (
    id          TEXT PRIMARY KEY,
    user_id     TEXT NOT NULL REFERENCES auth_users(id) ON DELETE CASCADE,
    token_hash  TEXT NOT NULL UNIQUE,
    expires_at  TEXT NOT NULL,
    revoked_at  TEXT NOT NULL DEFAULT '',
    created_at  TEXT NOT NULL
);

INSERT INTO auth_sessions (id, user_id, token_hash, expires_at, revoked_at, created_at)
SELECT id, user_id, token_hash, expires_at, revoked_at, created_at FROM _tmp_auth_sessions;

DROP TABLE _tmp_auth_sessions;

CREATE INDEX IF NOT EXISTS idx_auth_sessions_user ON auth_sessions(user_id);
CREATE INDEX IF NOT EXISTS idx_auth_sessions_exp ON auth_sessions(expires_at);
CREATE INDEX IF NOT EXISTS idx_auth_users_role ON auth_users(role);

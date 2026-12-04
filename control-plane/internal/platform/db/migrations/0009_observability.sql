CREATE TABLE IF NOT EXISTS obs_connections (
    id                   TEXT PRIMARY KEY,
    name                 TEXT NOT NULL,
    signal               TEXT NOT NULL CHECK (signal IN ('metrics', 'logs', 'tracing')),
    provider             TEXT NOT NULL CHECK (provider IN ('prometheus', 'victoriametrics', 'loki', 'clickhouse', 'elasticsearch', 'tempo', 'jaeger')),
    base_url             TEXT NOT NULL,
    auth_type            TEXT NOT NULL DEFAULT 'none' CHECK (auth_type IN ('none', 'bearer', 'basic', 'header')),
    auth_header          TEXT NOT NULL DEFAULT '',
    auth_username        TEXT NOT NULL DEFAULT '',
    auth_secret          TEXT NOT NULL DEFAULT '',
    extra_headers_json   TEXT NOT NULL DEFAULT '{}',
    default_database     TEXT NOT NULL DEFAULT '',
    insecure_skip_verify INTEGER NOT NULL DEFAULT 0 CHECK (insecure_skip_verify IN (0, 1)),
    timeout_ms           INTEGER NOT NULL DEFAULT 10000 CHECK (timeout_ms BETWEEN 500 AND 60000),
    is_default           INTEGER NOT NULL DEFAULT 0 CHECK (is_default IN (0, 1)),
    enabled              INTEGER NOT NULL DEFAULT 1 CHECK (enabled IN (0, 1)),
    created_at           TEXT NOT NULL,
    updated_at           TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_obs_connections_signal ON obs_connections(signal, is_default DESC, name ASC);

-- Grant Observability RBAC permissions to built-in roles
UPDATE auth_roles
SET permissions_json = '["routes:read","routes:write","listeners:read","listeners:write","upstreams:read","upstreams:write","plugins:read","plugins:write","etps:read","etps:write","ssls:read","ssls:write","obs:metrics:read","obs:logs:read","obs:traces:read","obs:connections:read","obs:connections:write","releases:read","releases:rollback","config:read","config:write","audit:read","spec:write","pr:read","spec:apply"]'
WHERE id = 'operator' AND builtin = 1;

UPDATE auth_roles
SET permissions_json = '["routes:read","listeners:read","upstreams:read","plugins:read","etps:read","ssls:read","obs:metrics:read","obs:logs:read","obs:traces:read","obs:connections:read","releases:read","config:read","audit:read","pr:read"]'
WHERE id = 'viewer' AND builtin = 1;

UPDATE auth_roles
SET permissions_json = '["routes:read","listeners:read","upstreams:read","plugins:read","etps:read","ssls:read","obs:metrics:read","obs:logs:read","obs:traces:read","releases:read","config:read","audit:read","spec:write","pr:read"]'
WHERE id = 'contributor' AND builtin = 1;

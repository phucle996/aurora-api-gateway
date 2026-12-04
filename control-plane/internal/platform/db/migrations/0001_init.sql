CREATE TABLE IF NOT EXISTS ssls (
    id              TEXT PRIMARY KEY,
    name            TEXT NOT NULL DEFAULT '',
    snis_json       TEXT NOT NULL DEFAULT '[]',
    cert_pem        TEXT NOT NULL,
    key_pem         TEXT NOT NULL,
    mtls_enabled    INTEGER NOT NULL DEFAULT 0 CHECK (mtls_enabled IN (0, 1)),
    client_ca_pem   TEXT NOT NULL DEFAULT '',
    verify_depth    INTEGER NOT NULL DEFAULT 1 CHECK (verify_depth >= 1),
    enabled         INTEGER NOT NULL DEFAULT 1 CHECK (enabled IN (0, 1)),
    version         INTEGER NOT NULL DEFAULT 1,
    created_at      TEXT NOT NULL,
    updated_at      TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS upstreams (
    id              TEXT PRIMARY KEY,
    name            TEXT NOT NULL DEFAULT '',
    algorithm       TEXT NOT NULL DEFAULT 'round_robin' CHECK (algorithm IN ('round_robin', 'least_conn', 'ip_hash')),
    keepalive       INTEGER NOT NULL DEFAULT 32 CHECK (keepalive >= 0),
    servers_json    TEXT NOT NULL DEFAULT '[]',
    origin_tls_json TEXT NOT NULL DEFAULT '{}',
    enabled         INTEGER NOT NULL DEFAULT 1 CHECK (enabled IN (0, 1)),
    version         INTEGER NOT NULL DEFAULT 1,
    created_at      TEXT NOT NULL,
    updated_at      TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS etps (
    id              TEXT PRIMARY KEY,
    kind            TEXT NOT NULL,
    security        TEXT NOT NULL CHECK (security IN ('plain', 'tls', 'mtls', 'start_tls')),
    pool_json       TEXT NOT NULL DEFAULT '{}',
    tls_json        TEXT,
    settings_json   TEXT NOT NULL DEFAULT '{}',
    enabled         INTEGER NOT NULL DEFAULT 1 CHECK (enabled IN (0, 1)),
    version         INTEGER NOT NULL DEFAULT 1,
    created_at      TEXT NOT NULL,
    updated_at      TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS listeners (
    id                    TEXT PRIMARY KEY,
    name                  TEXT NOT NULL DEFAULT '',
    bind                  TEXT NOT NULL DEFAULT '0.0.0.0',
    port                  INTEGER NOT NULL CHECK (port BETWEEN 1 AND 65535),
    protocol              TEXT NOT NULL CHECK (protocol IN ('http', 'https', 'tcp', 'udp')),
    http2                 INTEGER NOT NULL DEFAULT 1 CHECK (http2 IN (0, 1)),
    http3                 INTEGER NOT NULL DEFAULT 0 CHECK (http3 IN (0, 1)),
    proxy_protocol        INTEGER NOT NULL DEFAULT 0 CHECK (proxy_protocol IN (0, 1)),
    default_ssl_id        TEXT NOT NULL DEFAULT '',
    forward_target_type   TEXT NOT NULL DEFAULT '' CHECK (forward_target_type IN ('', 'upstream', 'endpoint')),
    upstream_id           TEXT NOT NULL DEFAULT '',
    direct_endpoint       TEXT NOT NULL DEFAULT '',
    acl_json              TEXT NOT NULL DEFAULT '[]',
    proxy_timeout         TEXT NOT NULL DEFAULT '',
    proxy_connect_timeout TEXT NOT NULL DEFAULT '',
    enabled               INTEGER NOT NULL DEFAULT 1 CHECK (enabled IN (0, 1)),
    version               INTEGER NOT NULL DEFAULT 1,
    created_at            TEXT NOT NULL,
    updated_at            TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS plugins (
    id              TEXT PRIMARY KEY,
    kind            TEXT NOT NULL,
    phase           TEXT NOT NULL CHECK (phase IN ('ingress', 'egress', 'background')),
    config_json     TEXT NOT NULL DEFAULT '{}',
    etp_ids_json    TEXT NOT NULL DEFAULT '[]',
    enabled         INTEGER NOT NULL DEFAULT 1 CHECK (enabled IN (0, 1)),
    version         INTEGER NOT NULL DEFAULT 1,
    created_at      TEXT NOT NULL,
    updated_at      TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS routes (
    id                      TEXT PRIMARY KEY,
    name                    TEXT NOT NULL DEFAULT '',
    host                    TEXT NOT NULL,
    path                    TEXT NOT NULL DEFAULT '/',
    priority                INTEGER NOT NULL DEFAULT 0,
    strip_path              INTEGER NOT NULL DEFAULT 0 CHECK (strip_path IN (0, 1)),
    websocket               INTEGER NOT NULL DEFAULT 0 CHECK (websocket IN (0, 1)),
    max_compress_body_bytes INTEGER NOT NULL DEFAULT 0 CHECK (max_compress_body_bytes >= 0),
    listener_ids_json       TEXT NOT NULL DEFAULT '[]',
    upstream_id             TEXT NOT NULL DEFAULT '',
    extra_upstreams_json    TEXT NOT NULL DEFAULT '[]',
    ingress_ids_json        TEXT NOT NULL DEFAULT '[]',
    egress_ids_json         TEXT NOT NULL DEFAULT '[]',
    enabled                 INTEGER NOT NULL DEFAULT 1 CHECK (enabled IN (0, 1)),
    version                 INTEGER NOT NULL DEFAULT 1,
    created_at              TEXT NOT NULL,
    updated_at              TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS spec_releases (
    id             INTEGER PRIMARY KEY AUTOINCREMENT,
    generation     INTEGER NOT NULL UNIQUE,
    content_digest TEXT NOT NULL,
    digest         TEXT NOT NULL,
    spec_json      TEXT NOT NULL,
    summary        TEXT NOT NULL DEFAULT '',
    created_at     TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS spec_reports (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    release_id  INTEGER NOT NULL,
    hash        TEXT NOT NULL,
    status      TEXT NOT NULL,
    message     TEXT NOT NULL DEFAULT '',
    reported_at TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_listeners_port_proto ON listeners(port, protocol);
CREATE INDEX IF NOT EXISTS idx_plugins_phase ON plugins(phase);
CREATE INDEX IF NOT EXISTS idx_routes_host_priority ON routes(host, priority DESC);
CREATE INDEX IF NOT EXISTS idx_spec_releases_gen ON spec_releases(generation DESC);
CREATE INDEX IF NOT EXISTS idx_spec_reports_time ON spec_reports(id DESC);

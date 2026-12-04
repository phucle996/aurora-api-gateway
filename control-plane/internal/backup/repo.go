package backup

import (
	"context"
	"database/sql"
	"fmt"
	"os"
	"path/filepath"

	"github.com/phucle996/aurora-api-gateway/control-plane/internal/platform/db"
	"github.com/phucle996/aurora-api-gateway/control-plane/internal/platform/httpx"
	_ "modernc.org/sqlite"
)

var requiredTables = []string{"ssls", "upstreams", "etps", "listeners", "plugins", "routes"}

type RestoredCounts struct {
	SSLs      int `json:"ssls"`
	Upstreams int `json:"upstreams"`
	ETPs      int `json:"etps"`
	Listeners int `json:"listeners"`
	Plugins   int `json:"plugins"`
	Routes    int `json:"routes"`
}

type Repository struct {
	pools *db.Pools
}

func NewRepository(pools *db.Pools) *Repository {
	return &Repository{pools: pools}
}

func (r *Repository) SnapshotToFile(ctx context.Context, dstPath string) error {
	if _, err := r.pools.Writer.ExecContext(ctx, `VACUUM INTO ?`, dstPath); err != nil {
		return httpx.Internal("vacuum backup snapshot", err)
	}
	return nil
}

func (r *Repository) RestoreFromFile(ctx context.Context, srcPath string) (RestoredCounts, error) {
	if err := verifySQLiteBackup(ctx, srcPath); err != nil {
		return RestoredCounts{}, err
	}

	conn, err := r.pools.Writer.Conn(ctx)
	if err != nil {
		return RestoredCounts{}, httpx.Internal("acquire writer conn", err)
	}
	defer conn.Close()

	// QUIRK: SQLite forbids ATTACH/DETACH inside an active transaction.
	if _, err := conn.ExecContext(ctx, `ATTACH DATABASE ? AS backup_src`, srcPath); err != nil {
		return RestoredCounts{}, httpx.Internal("attach backup database", err)
	}
	defer func() {
		_, _ = conn.ExecContext(context.Background(), `DETACH DATABASE backup_src`)
	}()

	tx, err := conn.BeginTx(ctx, nil)
	if err != nil {
		return RestoredCounts{}, httpx.Internal("begin restore tx", err)
	}
	defer tx.Rollback()

	for _, tbl := range []string{"routes", "plugins", "listeners", "etps", "upstreams", "ssls"} {
		if _, err := tx.ExecContext(ctx, "DELETE FROM main."+tbl); err != nil {
			return RestoredCounts{}, httpx.Internal("clear table "+tbl, err)
		}
	}

	copyStmts := []struct {
		name string
		sql  string
	}{
		{"ssls", `INSERT INTO main.ssls (id, name, snis_json, cert_pem, key_pem, mtls_enabled, client_ca_pem, verify_depth, enabled, version, created_at, updated_at)
			SELECT id, name, snis_json, cert_pem, key_pem, mtls_enabled, client_ca_pem, verify_depth, enabled, version, created_at, updated_at FROM backup_src.ssls`},
		{"upstreams", `INSERT INTO main.upstreams (id, name, algorithm, keepalive, servers_json, origin_tls_json, enabled, version, created_at, updated_at)
			SELECT id, name, algorithm, keepalive, servers_json, origin_tls_json, enabled, version, created_at, updated_at FROM backup_src.upstreams`},
		{"etps", `INSERT INTO main.etps (id, kind, security, pool_json, tls_json, settings_json, enabled, version, created_at, updated_at)
			SELECT id, kind, security, pool_json, tls_json, settings_json, enabled, version, created_at, updated_at FROM backup_src.etps`},
		{"listeners", `INSERT INTO main.listeners (id, name, bind, port, protocol, http1, http2, http3, proxy_protocol, default_ssl_id, forward_target_type, upstream_id, direct_endpoint, acl_json, proxy_timeout, proxy_connect_timeout, enabled, version, created_at, updated_at)
			SELECT id, name, bind, port, protocol, http1, http2, http3, proxy_protocol, default_ssl_id, forward_target_type, upstream_id, direct_endpoint, acl_json, proxy_timeout, proxy_connect_timeout, enabled, version, created_at, updated_at FROM backup_src.listeners`},
		{"plugins", `INSERT INTO main.plugins (id, kind, phase, config_json, etp_ids_json, enabled, version, created_at, updated_at)
			SELECT id, kind, phase, config_json, etp_ids_json, enabled, version, created_at, updated_at FROM backup_src.plugins`},
		{"routes", `INSERT INTO main.routes (id, name, host, path, priority, strip_path, websocket, max_compress_body_bytes, listener_ids_json, upstream_id, extra_upstreams_json, ingress_ids_json, egress_ids_json, enabled, version, created_at, updated_at)
			SELECT id, name, host, path, priority, strip_path, websocket, max_compress_body_bytes, listener_ids_json, upstream_id, extra_upstreams_json, ingress_ids_json, egress_ids_json, enabled, version, created_at, updated_at FROM backup_src.routes`},
	}

	var counts RestoredCounts
	for _, stmt := range copyStmts {
		res, err := tx.ExecContext(ctx, stmt.sql)
		if err != nil {
			return RestoredCounts{}, httpx.Validation("restore_schema_mismatch", fmt.Sprintf("failed to restore table %s: %v", stmt.name, err))
		}
		n, _ := res.RowsAffected()
		switch stmt.name {
		case "ssls":
			counts.SSLs = int(n)
		case "upstreams":
			counts.Upstreams = int(n)
		case "etps":
			counts.ETPs = int(n)
		case "listeners":
			counts.Listeners = int(n)
		case "plugins":
			counts.Plugins = int(n)
		case "routes":
			counts.Routes = int(n)
		}
	}

	if err := tx.Commit(); err != nil {
		return RestoredCounts{}, httpx.Internal("commit backup restore", err)
	}
	return counts, nil
}

func verifySQLiteBackup(ctx context.Context, path string) error {
	absPath, err := filepath.Abs(path)
	if err != nil {
		return httpx.Internal("resolve backup path", err)
	}
	if _, err := os.Stat(absPath); err != nil {
		return httpx.Validation("invalid_backup", "backup file is unreadable")
	}

	dsn := fmt.Sprintf("file:%s?mode=ro&_pragma=query_only(1)", absPath)
	srcDB, err := sql.Open("sqlite", dsn)
	if err != nil {
		return httpx.Validation("invalid_sqlite", fmt.Sprintf("cannot open sqlite backup: %v", err))
	}
	defer srcDB.Close()

	var check string
	if err := srcDB.QueryRowContext(ctx, `PRAGMA integrity_check`).Scan(&check); err != nil {
		return httpx.Validation("corrupt_sqlite", fmt.Sprintf("sqlite integrity check failed: %v", err))
	}
	if check != "ok" {
		return httpx.Validation("corrupt_sqlite", fmt.Sprintf("sqlite integrity check returned %q", check))
	}

	rows, err := srcDB.QueryContext(ctx, `SELECT name FROM sqlite_master WHERE type = 'table'`)
	if err != nil {
		return httpx.Validation("invalid_sqlite", fmt.Sprintf("read sqlite schema: %v", err))
	}
	defer rows.Close()

	present := make(map[string]struct{}, 16)
	for rows.Next() {
		var name string
		if err := rows.Scan(&name); err != nil {
			return httpx.Validation("invalid_sqlite", fmt.Sprintf("scan sqlite schema: %v", err))
		}
		present[name] = struct{}{}
	}
	if err := rows.Err(); err != nil {
		return httpx.Validation("invalid_sqlite", fmt.Sprintf("iterate sqlite schema: %v", err))
	}

	for _, tbl := range requiredTables {
		if _, ok := present[tbl]; !ok {
			return httpx.Validation("missing_table", fmt.Sprintf("backup is missing required table %q", tbl))
		}
	}
	return nil
}

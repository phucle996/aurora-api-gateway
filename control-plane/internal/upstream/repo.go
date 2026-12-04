package upstream

import (
	"context"
	"database/sql"
	"encoding/json"
	"errors"
	"fmt"
	"strings"

	"github.com/phucle996/aurora-api-gateway/control-plane/internal/platform/db"
	"github.com/phucle996/aurora-api-gateway/control-plane/internal/platform/httpx"
)

type Repository struct {
	pools *db.Pools
}

func NewRepository(pools *db.Pools) *Repository {
	return &Repository{pools: pools}
}

func (r *Repository) List(ctx context.Context, page httpx.PageQuery) ([]Upstream, int, error) {
	rows, err := r.pools.Reader.QueryContext(ctx, `
		WITH filtered AS (
			SELECT id, name, algorithm, keepalive, servers_json, origin_tls_json,
			       enabled, version, created_at, updated_at
			FROM upstreams
			WHERE (? = -1 OR enabled = ?)
		),
		counted AS (
			SELECT COUNT(1) AS total FROM filtered
		)
		SELECT f.id, f.name, f.algorithm, f.keepalive, f.servers_json, f.origin_tls_json,
		       f.enabled, f.version, f.created_at, f.updated_at, c.total
		FROM filtered f
		CROSS JOIN counted c
		ORDER BY f.id ASC
		LIMIT ? OFFSET ?
	`, page.EnabledInt, page.EnabledInt, page.Limit, page.Offset)
	if err != nil {
		return nil, 0, httpx.Internal("list upstreams", err)
	}
	defer rows.Close()

	out := make([]Upstream, 0)
	total := 0
	for rows.Next() {
		var rec record
		var enabledInt int
		if err := rows.Scan(
			&rec.ID, &rec.Name, &rec.Algorithm, &rec.Keepalive,
			&rec.ServersJSON, &rec.OriginTLSJSON, &enabledInt,
			&rec.Version, &rec.CreatedAt, &rec.UpdatedAt, &total,
		); err != nil {
			return nil, 0, httpx.Internal("scan upstream", err)
		}
		rec.Enabled = enabledInt == 1
		out = append(out, toView(rec))
	}
	if err := rows.Err(); err != nil {
		return nil, 0, httpx.Internal("iterate upstreams", err)
	}
	if total == 0 && page.Offset > 0 {
		_ = r.pools.Reader.QueryRowContext(ctx, `SELECT COUNT(1) FROM upstreams WHERE (? = -1 OR enabled = ?)`, page.EnabledInt, page.EnabledInt).Scan(&total)
	}
	return out, total, nil
}

func (r *Repository) GetByID(ctx context.Context, id string) (*Upstream, error) {
	row := r.pools.Reader.QueryRowContext(ctx, `
		WITH target AS (
			SELECT id, name, algorithm, keepalive, servers_json, origin_tls_json,
			       enabled, version, created_at, updated_at
			FROM upstreams
			WHERE id = ?
		)
		SELECT id, name, algorithm, keepalive, servers_json, origin_tls_json,
		       enabled, version, created_at, updated_at
		FROM target
	`, id)
	rec, err := scanRecord(row)
	if errors.Is(err, sql.ErrNoRows) {
		return nil, httpx.NotFound("upstream_not_found", fmt.Sprintf("upstream %q not found", id))
	}
	if err != nil {
		return nil, httpx.Internal("get upstream", err)
	}
	v := toView(rec)
	return &v, nil
}

func (r *Repository) Create(ctx context.Context, in validatedInput) (*Upstream, error) {
	serversJSON, otlsJSON, err := marshalPayload(in)
	if err != nil {
		return nil, err
	}
	now := db.NowUTC()

	tx, err := r.pools.Writer.BeginTx(ctx, nil)
	if err != nil {
		return nil, httpx.Internal("begin tx", err)
	}
	defer tx.Rollback()

	var exists int
	if err := tx.QueryRowContext(ctx, `
		WITH existing AS (SELECT 1 FROM upstreams WHERE id = ?)
		SELECT COUNT(1) FROM existing
	`, in.ID).Scan(&exists); err != nil {
		return nil, httpx.Internal("check upstream exists", err)
	}
	if exists > 0 {
		return nil, httpx.Conflict("upstream_exists", fmt.Sprintf("upstream %q already exists", in.ID), nil)
	}

	row := tx.QueryRowContext(ctx, `
		INSERT INTO upstreams (
			id, name, algorithm, keepalive, servers_json, origin_tls_json,
			enabled, version, created_at, updated_at
		) VALUES (?, ?, ?, ?, ?, ?, ?, 1, ?, ?)
		RETURNING id, name, algorithm, keepalive, servers_json, origin_tls_json,
		          enabled, version, created_at, updated_at
	`, in.ID, in.Name, in.Algorithm, in.Keepalive, serversJSON, otlsJSON, boolToInt(in.Enabled), now, now)

	rec, err := scanRecord(row)
	if err != nil {
		return nil, httpx.Internal("insert upstream", err)
	}
	if err := tx.Commit(); err != nil {
		return nil, httpx.Internal("commit upstream create", err)
	}
	v := toView(rec)
	return &v, nil
}

func ApplyTx(ctx context.Context, tx *sql.Tx, req UpsertRequest) error {
	in, err := validateUpsert(strings.TrimSpace(req.ID), req)
	if err != nil {
		return err
	}
	serversJSON, otlsJSON, err := marshalPayload(in)
	if err != nil {
		return err
	}
	now := db.NowUTC()
	_, err = tx.ExecContext(ctx, `
		INSERT INTO upstreams (
			id, name, algorithm, keepalive, servers_json, origin_tls_json,
			enabled, version, created_at, updated_at
		) VALUES (?, ?, ?, ?, ?, ?, ?, 1, ?, ?)
		ON CONFLICT(id) DO UPDATE SET
			name            = excluded.name,
			algorithm       = excluded.algorithm,
			keepalive       = excluded.keepalive,
			servers_json    = excluded.servers_json,
			origin_tls_json = excluded.origin_tls_json,
			enabled         = excluded.enabled,
			version         = upstreams.version + 1,
			updated_at      = excluded.updated_at
	`, in.ID, in.Name, in.Algorithm, in.Keepalive, serversJSON, otlsJSON, boolToInt(in.Enabled), now, now)
	if err != nil {
		return httpx.Internal("apply upstream", err)
	}
	return nil
}

func (r *Repository) Upsert(ctx context.Context, in validatedInput, expectedVersion *int64) (*Upstream, bool, error) {
	serversJSON, otlsJSON, err := marshalPayload(in)
	if err != nil {
		return nil, false, err
	}
	now := db.NowUTC()

	tx, err := r.pools.Writer.BeginTx(ctx, nil)
	if err != nil {
		return nil, false, httpx.Internal("begin tx", err)
	}
	defer tx.Rollback()

	var exists int
	var currentVer int64
	if err := tx.QueryRowContext(ctx, `
		WITH existing AS (SELECT version FROM upstreams WHERE id = ?)
		SELECT (SELECT COUNT(1) FROM existing), COALESCE((SELECT version FROM existing LIMIT 1), 0)
	`, in.ID).Scan(&exists, &currentVer); err != nil {
		return nil, false, httpx.Internal("check upstream exists", err)
	}
	if expectedVersion != nil && (exists == 0 || currentVer != *expectedVersion) {
		return nil, false, httpx.PreconditionFailed("version_mismatch",
			fmt.Sprintf("upstream %q version mismatch (expected %d, current %d)", in.ID, *expectedVersion, currentVer))
	}

	row := tx.QueryRowContext(ctx, `
		INSERT INTO upstreams (
			id, name, algorithm, keepalive, servers_json, origin_tls_json,
			enabled, version, created_at, updated_at
		) VALUES (?, ?, ?, ?, ?, ?, ?, 1, ?, ?)
		ON CONFLICT(id) DO UPDATE SET
			name            = excluded.name,
			algorithm       = excluded.algorithm,
			keepalive       = excluded.keepalive,
			servers_json    = excluded.servers_json,
			origin_tls_json = excluded.origin_tls_json,
			enabled         = excluded.enabled,
			version         = upstreams.version + 1,
			updated_at      = excluded.updated_at
		RETURNING id, name, algorithm, keepalive, servers_json, origin_tls_json,
		          enabled, version, created_at, updated_at
	`, in.ID, in.Name, in.Algorithm, in.Keepalive, serversJSON, otlsJSON, boolToInt(in.Enabled), now, now)

	rec, err := scanRecord(row)
	if err != nil {
		return nil, false, httpx.Internal("upsert upstream", err)
	}
	if err := tx.Commit(); err != nil {
		return nil, false, httpx.Internal("commit upstream upsert", err)
	}
	v := toView(rec)
	return &v, exists == 0, nil
}

func (r *Repository) SetEnabled(ctx context.Context, id string, enabled bool, expectedVersion *int64) (*Upstream, error) {
	now := db.NowUTC()
	tx, err := r.pools.Writer.BeginTx(ctx, nil)
	if err != nil {
		return nil, httpx.Internal("begin tx", err)
	}
	defer tx.Rollback()

	var exists int
	var currentVer int64
	if err := tx.QueryRowContext(ctx, `
		WITH target AS (SELECT version FROM upstreams WHERE id = ?)
		SELECT (SELECT COUNT(1) FROM target), COALESCE((SELECT version FROM target LIMIT 1), 0)
	`, id).Scan(&exists, &currentVer); err != nil {
		return nil, httpx.Internal("check upstream version", err)
	}
	if exists == 0 {
		return nil, httpx.NotFound("upstream_not_found", fmt.Sprintf("upstream %q not found", id))
	}
	if expectedVersion != nil && currentVer != *expectedVersion {
		return nil, httpx.PreconditionFailed("version_mismatch",
			fmt.Sprintf("upstream %q version mismatch (expected %d, current %d)", id, *expectedVersion, currentVer))
	}

	row := tx.QueryRowContext(ctx, `
		UPDATE upstreams
		SET enabled = ?, version = version + 1, updated_at = ?
		WHERE id = ?
		RETURNING id, name, algorithm, keepalive, servers_json, origin_tls_json,
		          enabled, version, created_at, updated_at
	`, boolToInt(enabled), now, id)
	rec, err := scanRecord(row)
	if err != nil {
		return nil, httpx.Internal("toggle upstream", err)
	}
	if err := tx.Commit(); err != nil {
		return nil, httpx.Internal("commit toggle upstream", err)
	}
	v := toView(rec)
	return &v, nil
}

func (r *Repository) Delete(ctx context.Context, id string) error {
	tx, err := r.pools.Writer.BeginTx(ctx, nil)
	if err != nil {
		return httpx.Internal("begin tx", err)
	}
	defer tx.Rollback()

	var exists int
	var routesRefJSON, listenersRefJSON string
	if err := tx.QueryRowContext(ctx, `
		WITH target AS (
			SELECT id FROM upstreams WHERE id = ?
		),
		route_refs AS (
			SELECT DISTINCT r.id
			FROM routes r
			WHERE r.upstream_id = ?
			   OR EXISTS (
					SELECT 1 FROM json_each(r.extra_upstreams_json) j
					WHERE j.value = ?
			   )
			ORDER BY r.id ASC
		),
		listener_refs AS (
			SELECT id FROM listeners WHERE upstream_id = ?
			ORDER BY id ASC
		)
		SELECT (SELECT COUNT(1) FROM target),
		       COALESCE((SELECT json_group_array(id) FROM route_refs), '[]'),
		       COALESCE((SELECT json_group_array(id) FROM listener_refs), '[]')
	`, id, id, id, id).Scan(&exists, &routesRefJSON, &listenersRefJSON); err != nil {
		return httpx.Internal("check upstream delete guards", err)
	}
	if exists == 0 {
		return httpx.NotFound("upstream_not_found", fmt.Sprintf("upstream %q not found", id))
	}

	var routeRefs, listenerRefs []string
	_ = json.Unmarshal([]byte(routesRefJSON), &routeRefs)
	_ = json.Unmarshal([]byte(listenersRefJSON), &listenerRefs)
	if len(routeRefs) > 0 || len(listenerRefs) > 0 {
		details := map[string]any{}
		if len(routeRefs) > 0 {
			details["routes"] = routeRefs
		}
		if len(listenerRefs) > 0 {
			details["listeners"] = listenerRefs
		}
		return httpx.Conflict("upstream_in_use",
			fmt.Sprintf("upstream %q is still referenced by routes or listeners", id),
			details,
		)
	}

	if _, err := tx.ExecContext(ctx, `DELETE FROM upstreams WHERE id = ?`, id); err != nil {
		return httpx.Internal("delete upstream", err)
	}
	if err := tx.Commit(); err != nil {
		return httpx.Internal("commit upstream delete", err)
	}
	return nil
}

func marshalPayload(in validatedInput) (string, string, error) {
	serversBytes, err := json.Marshal(in.Servers)
	if err != nil {
		return "", "", httpx.Internal("marshal servers", err)
	}
	otlsJSON := "{}"
	if in.OriginTLS != nil {
		b, err := json.Marshal(in.OriginTLS)
		if err != nil {
			return "", "", httpx.Internal("marshal origin_tls", err)
		}
		otlsJSON = string(b)
	}
	return string(serversBytes), otlsJSON, nil
}

type rowScanner interface {
	Scan(dest ...any) error
}

func scanRecord(s rowScanner) (record, error) {
	var rec record
	var enabledInt int
	err := s.Scan(
		&rec.ID, &rec.Name, &rec.Algorithm, &rec.Keepalive,
		&rec.ServersJSON, &rec.OriginTLSJSON, &enabledInt,
		&rec.Version, &rec.CreatedAt, &rec.UpdatedAt,
	)
	if err != nil {
		return record{}, err
	}
	rec.Enabled = enabledInt == 1
	return rec, nil
}

func toView(rec record) Upstream {
	servers := make([]Server, 0)
	_ = json.Unmarshal([]byte(rec.ServersJSON), &servers)
	if servers == nil {
		servers = []Server{}
	}
	var otls *OriginTLS
	if rec.OriginTLSJSON != "" && rec.OriginTLSJSON != "{}" {
		var parsed OriginTLS
		if err := json.Unmarshal([]byte(rec.OriginTLSJSON), &parsed); err == nil && parsed.Enabled {
			otls = &parsed
		}
	}
	return Upstream{
		ID:        rec.ID,
		Name:      rec.Name,
		Algorithm: rec.Algorithm,
		Keepalive: rec.Keepalive,
		Servers:   servers,
		OriginTLS: otls,
		Enabled:   rec.Enabled,
		Version:   rec.Version,
		CreatedAt: rec.CreatedAt,
		UpdatedAt: rec.UpdatedAt,
	}
}

func boolToInt(v bool) int {
	if v {
		return 1
	}
	return 0
}

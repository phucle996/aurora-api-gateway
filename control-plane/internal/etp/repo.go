package etp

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

func (r *Repository) List(ctx context.Context, page httpx.PageQuery, kindFilter string) ([]ETP, int, error) {
	rows, err := r.pools.Reader.QueryContext(ctx, `
		WITH filtered AS (
			SELECT id, kind, security, pool_json, tls_json, settings_json,
			       enabled, version, created_at, updated_at
			FROM etps
			WHERE (? = -1 OR enabled = ?)
			  AND (? = '' OR kind = ?)
		),
		counted AS (
			SELECT COUNT(1) AS total FROM filtered
		)
		SELECT f.id, f.kind, f.security, f.pool_json, f.tls_json, f.settings_json,
		       f.enabled, f.version, f.created_at, f.updated_at, c.total
		FROM filtered f
		CROSS JOIN counted c
		ORDER BY f.id ASC
		LIMIT ? OFFSET ?
	`, page.EnabledInt, page.EnabledInt, kindFilter, kindFilter, page.Limit, page.Offset)
	if err != nil {
		return nil, 0, httpx.Internal("list etps", err)
	}
	defer rows.Close()

	out := make([]ETP, 0)
	total := 0
	for rows.Next() {
		var rec record
		var tlsNS sql.NullString
		var enabledInt int
		if err := rows.Scan(
			&rec.ID, &rec.Kind, &rec.Security, &rec.PoolJSON, &tlsNS, &rec.SettingsJSON,
			&enabledInt, &rec.Version, &rec.CreatedAt, &rec.UpdatedAt, &total,
		); err != nil {
			return nil, 0, httpx.Internal("scan etp", err)
		}
		if tlsNS.Valid {
			v := tlsNS.String
			rec.TLSJSON = &v
		}
		rec.Enabled = enabledInt == 1
		out = append(out, toView(rec))
	}
	if err := rows.Err(); err != nil {
		return nil, 0, httpx.Internal("iterate etps", err)
	}
	if total == 0 && page.Offset > 0 {
		_ = r.pools.Reader.QueryRowContext(ctx, `SELECT COUNT(1) FROM etps WHERE (? = -1 OR enabled = ?) AND (? = '' OR kind = ?)`, page.EnabledInt, page.EnabledInt, kindFilter, kindFilter).Scan(&total)
	}
	return out, total, nil
}

func (r *Repository) GetByID(ctx context.Context, id string) (*ETP, error) {
	row := r.pools.Reader.QueryRowContext(ctx, `
		WITH target AS (
			SELECT id, kind, security, pool_json, tls_json, settings_json,
			       enabled, version, created_at, updated_at
			FROM etps
			WHERE id = ?
		)
		SELECT id, kind, security, pool_json, tls_json, settings_json,
		       enabled, version, created_at, updated_at
		FROM target
	`, id)
	rec, err := scanRecord(row)
	if errors.Is(err, sql.ErrNoRows) {
		return nil, httpx.NotFound("etp_not_found", fmt.Sprintf("etp %q not found", id))
	}
	if err != nil {
		return nil, httpx.Internal("get etp", err)
	}
	v := toView(rec)
	return &v, nil
}

func (r *Repository) Create(ctx context.Context, in validatedInput) (*ETP, error) {
	poolJSON, tlsJSON, settingsJSON, err := marshalPayload(in)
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
		WITH existing AS (SELECT 1 FROM etps WHERE id = ?)
		SELECT COUNT(1) FROM existing
	`, in.ID).Scan(&exists); err != nil {
		return nil, httpx.Internal("check etp exists", err)
	}
	if exists > 0 {
		return nil, httpx.Conflict("etp_exists", fmt.Sprintf("etp %q already exists", in.ID), nil)
	}

	row := tx.QueryRowContext(ctx, `
		INSERT INTO etps (
			id, kind, security, pool_json, tls_json, settings_json,
			enabled, version, created_at, updated_at
		) VALUES (?, ?, ?, ?, ?, ?, ?, 1, ?, ?)
		RETURNING id, kind, security, pool_json, tls_json, settings_json,
		          enabled, version, created_at, updated_at
	`, in.ID, in.Kind, in.Security, poolJSON, tlsJSON, settingsJSON, boolToInt(in.Enabled), now, now)

	rec, err := scanRecord(row)
	if err != nil {
		return nil, httpx.Internal("insert etp", err)
	}
	if err := tx.Commit(); err != nil {
		return nil, httpx.Internal("commit etp create", err)
	}
	v := toView(rec)
	return &v, nil
}

func ApplyTx(ctx context.Context, tx *sql.Tx, req UpsertRequest) error {
	in, err := validateUpsert(strings.TrimSpace(req.ID), req)
	if err != nil {
		return err
	}
	poolJSON, tlsJSON, settingsJSON, err := marshalPayload(in)
	if err != nil {
		return err
	}
	now := db.NowUTC()
	_, err = tx.ExecContext(ctx, `
		INSERT INTO etps (
			id, kind, security, pool_json, tls_json, settings_json,
			enabled, version, created_at, updated_at
		) VALUES (?, ?, ?, ?, ?, ?, ?, 1, ?, ?)
		ON CONFLICT(id) DO UPDATE SET
			kind          = excluded.kind,
			security      = excluded.security,
			pool_json     = excluded.pool_json,
			tls_json      = excluded.tls_json,
			settings_json = excluded.settings_json,
			enabled       = excluded.enabled,
			version       = etps.version + 1,
			updated_at    = excluded.updated_at
	`, in.ID, in.Kind, in.Security, poolJSON, tlsJSON, settingsJSON, boolToInt(in.Enabled), now, now)
	if err != nil {
		return httpx.Internal("apply etp", err)
	}
	return nil
}

func (r *Repository) Upsert(ctx context.Context, in validatedInput, expectedVersion *int64) (*ETP, bool, error) {
	poolJSON, tlsJSON, settingsJSON, err := marshalPayload(in)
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
		WITH existing AS (SELECT version FROM etps WHERE id = ?)
		SELECT (SELECT COUNT(1) FROM existing), COALESCE((SELECT version FROM existing LIMIT 1), 0)
	`, in.ID).Scan(&exists, &currentVer); err != nil {
		return nil, false, httpx.Internal("check etp exists", err)
	}
	if expectedVersion != nil && (exists == 0 || currentVer != *expectedVersion) {
		return nil, false, httpx.PreconditionFailed("version_mismatch",
			fmt.Sprintf("etp %q version mismatch (expected %d, current %d)", in.ID, *expectedVersion, currentVer))
	}

	row := tx.QueryRowContext(ctx, `
		INSERT INTO etps (
			id, kind, security, pool_json, tls_json, settings_json,
			enabled, version, created_at, updated_at
		) VALUES (?, ?, ?, ?, ?, ?, ?, 1, ?, ?)
		ON CONFLICT(id) DO UPDATE SET
			kind          = excluded.kind,
			security      = excluded.security,
			pool_json     = excluded.pool_json,
			tls_json      = excluded.tls_json,
			settings_json = excluded.settings_json,
			enabled       = excluded.enabled,
			version       = etps.version + 1,
			updated_at    = excluded.updated_at
		RETURNING id, kind, security, pool_json, tls_json, settings_json,
		          enabled, version, created_at, updated_at
	`, in.ID, in.Kind, in.Security, poolJSON, tlsJSON, settingsJSON, boolToInt(in.Enabled), now, now)

	rec, err := scanRecord(row)
	if err != nil {
		return nil, false, httpx.Internal("upsert etp", err)
	}
	if err := tx.Commit(); err != nil {
		return nil, false, httpx.Internal("commit etp upsert", err)
	}
	v := toView(rec)
	return &v, exists == 0, nil
}

func (r *Repository) SetEnabled(ctx context.Context, id string, enabled bool, expectedVersion *int64) (*ETP, error) {
	now := db.NowUTC()
	tx, err := r.pools.Writer.BeginTx(ctx, nil)
	if err != nil {
		return nil, httpx.Internal("begin tx", err)
	}
	defer tx.Rollback()

	var exists int
	var currentVer int64
	if err := tx.QueryRowContext(ctx, `
		WITH target AS (SELECT version FROM etps WHERE id = ?)
		SELECT (SELECT COUNT(1) FROM target), COALESCE((SELECT version FROM target LIMIT 1), 0)
	`, id).Scan(&exists, &currentVer); err != nil {
		return nil, httpx.Internal("check etp version", err)
	}
	if exists == 0 {
		return nil, httpx.NotFound("etp_not_found", fmt.Sprintf("etp %q not found", id))
	}
	if expectedVersion != nil && currentVer != *expectedVersion {
		return nil, httpx.PreconditionFailed("version_mismatch",
			fmt.Sprintf("etp %q version mismatch (expected %d, current %d)", id, *expectedVersion, currentVer))
	}

	row := tx.QueryRowContext(ctx, `
		UPDATE etps
		SET enabled = ?, version = version + 1, updated_at = ?
		WHERE id = ?
		RETURNING id, kind, security, pool_json, tls_json, settings_json,
		          enabled, version, created_at, updated_at
	`, boolToInt(enabled), now, id)
	rec, err := scanRecord(row)
	if err != nil {
		return nil, httpx.Internal("toggle etp", err)
	}
	if err := tx.Commit(); err != nil {
		return nil, httpx.Internal("commit toggle etp", err)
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
	var pluginRefsJSON string
	if err := tx.QueryRowContext(ctx, `
		WITH target AS (
			SELECT id FROM etps WHERE id = ?
		),
		plugin_refs AS (
			SELECT DISTINCT p.id
			FROM plugins p
			WHERE EXISTS (
				SELECT 1 FROM json_each(p.etp_ids_json) j
				WHERE j.value = ?
			)
			ORDER BY p.id ASC
		)
		SELECT (SELECT COUNT(1) FROM target),
		       COALESCE((SELECT json_group_array(id) FROM plugin_refs), '[]')
	`, id, id).Scan(&exists, &pluginRefsJSON); err != nil {
		return httpx.Internal("check etp delete guards", err)
	}
	if exists == 0 {
		return httpx.NotFound("etp_not_found", fmt.Sprintf("etp %q not found", id))
	}

	var pluginRefs []string
	_ = json.Unmarshal([]byte(pluginRefsJSON), &pluginRefs)
	if len(pluginRefs) > 0 {
		return httpx.Conflict("etp_in_use",
			fmt.Sprintf("etp %q is still referenced by plugins", id),
			map[string]any{"plugins": pluginRefs},
		)
	}

	if _, err := tx.ExecContext(ctx, `DELETE FROM etps WHERE id = ?`, id); err != nil {
		return httpx.Internal("delete etp", err)
	}
	if err := tx.Commit(); err != nil {
		return httpx.Internal("commit etp delete", err)
	}
	return nil
}

func marshalPayload(in validatedInput) (string, sql.NullString, string, error) {
	poolBytes, err := json.Marshal(in.Pool)
	if err != nil {
		return "", sql.NullString{}, "", httpx.Internal("marshal pool", err)
	}
	var tlsVal sql.NullString
	if in.TLS != nil {
		b, err := json.Marshal(in.TLS)
		if err != nil {
			return "", sql.NullString{}, "", httpx.Internal("marshal tls", err)
		}
		tlsVal = sql.NullString{String: string(b), Valid: true}
	}
	settingsBytes, err := json.Marshal(in.Settings)
	if err != nil {
		return "", sql.NullString{}, "", httpx.Internal("marshal settings", err)
	}
	return string(poolBytes), tlsVal, string(settingsBytes), nil
}

type rowScanner interface {
	Scan(dest ...any) error
}

func scanRecord(s rowScanner) (record, error) {
	var rec record
	var tlsNS sql.NullString
	var enabledInt int
	err := s.Scan(
		&rec.ID, &rec.Kind, &rec.Security, &rec.PoolJSON, &tlsNS, &rec.SettingsJSON,
		&enabledInt, &rec.Version, &rec.CreatedAt, &rec.UpdatedAt,
	)
	if err != nil {
		return record{}, err
	}
	if tlsNS.Valid {
		v := tlsNS.String
		rec.TLSJSON = &v
	}
	rec.Enabled = enabledInt == 1
	return rec, nil
}

func toView(rec record) ETP {
	var pool PoolSettings
	_ = json.Unmarshal([]byte(rec.PoolJSON), &pool)
	var tlsCfg *TLSConfig
	if rec.TLSJSON != nil && *rec.TLSJSON != "" {
		var parsed TLSConfig
		if err := json.Unmarshal([]byte(*rec.TLSJSON), &parsed); err == nil {
			tlsCfg = &parsed
		}
	}
	settings := map[string]any{}
	_ = json.Unmarshal([]byte(rec.SettingsJSON), &settings)
	if settings == nil {
		settings = map[string]any{}
	}
	return ETP{
		ID:        rec.ID,
		Kind:      rec.Kind,
		Security:  rec.Security,
		Pool:      pool,
		TLS:       tlsCfg,
		Settings:  settings,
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

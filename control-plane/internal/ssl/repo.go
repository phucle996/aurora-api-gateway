package ssl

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

func (r *Repository) List(ctx context.Context, page httpx.PageQuery) ([]SSL, int, error) {
	rows, err := r.pools.Reader.QueryContext(ctx, `
		WITH filtered AS (
			SELECT id, name, snis_json, cert_pem, key_pem, mtls_enabled, client_ca_pem,
			       verify_depth, enabled, version, created_at, updated_at
			FROM ssls
			WHERE (? = -1 OR enabled = ?)
		),
		counted AS (
			SELECT COUNT(1) AS total FROM filtered
		)
		SELECT f.id, f.name, f.snis_json, f.cert_pem, f.key_pem, f.mtls_enabled, f.client_ca_pem,
		       f.verify_depth, f.enabled, f.version, f.created_at, f.updated_at, c.total
		FROM filtered f
		CROSS JOIN counted c
		ORDER BY f.id ASC
		LIMIT ? OFFSET ?
	`, page.EnabledInt, page.EnabledInt, page.Limit, page.Offset)
	if err != nil {
		return nil, 0, httpx.Internal("list ssls", err)
	}
	defer rows.Close()

	out := make([]SSL, 0)
	total := 0
	for rows.Next() {
		var rec record
		var mtlsInt, enabledInt int
		if err := rows.Scan(
			&rec.ID, &rec.Name, &rec.SNIsJSON, &rec.CertPEM, &rec.KeyPEM,
			&mtlsInt, &rec.ClientCAPEM, &rec.VerifyDepth, &enabledInt,
			&rec.Version, &rec.CreatedAt, &rec.UpdatedAt, &total,
		); err != nil {
			return nil, 0, httpx.Internal("scan ssl", err)
		}
		rec.MTLSEnabled = mtlsInt == 1
		rec.Enabled = enabledInt == 1
		out = append(out, toView(rec))
	}
	if err := rows.Err(); err != nil {
		return nil, 0, httpx.Internal("iterate ssls", err)
	}
	if total == 0 && page.Offset > 0 {
		_ = r.pools.Reader.QueryRowContext(ctx, `SELECT COUNT(1) FROM ssls WHERE (? = -1 OR enabled = ?)`, page.EnabledInt, page.EnabledInt).Scan(&total)
	}
	return out, total, nil
}

func (r *Repository) GetByID(ctx context.Context, id string) (*SSL, string, error) {
	row := r.pools.Reader.QueryRowContext(ctx, `
		WITH target AS (
			SELECT id, name, snis_json, cert_pem, key_pem, mtls_enabled, client_ca_pem,
			       verify_depth, enabled, version, created_at, updated_at
			FROM ssls
			WHERE id = ?
		)
		SELECT id, name, snis_json, cert_pem, key_pem, mtls_enabled, client_ca_pem,
		       verify_depth, enabled, version, created_at, updated_at
		FROM target
	`, id)
	rec, err := scanRecord(row)
	if errors.Is(err, sql.ErrNoRows) {
		return nil, "", httpx.NotFound("ssl_not_found", fmt.Sprintf("ssl %q not found", id))
	}
	if err != nil {
		return nil, "", httpx.Internal("get ssl", err)
	}
	v := toView(rec)
	return &v, rec.KeyPEM, nil
}

func (r *Repository) Create(ctx context.Context, in validatedInput) (*SSL, error) {
	snisBytes, err := json.Marshal(in.SNIs)
	if err != nil {
		return nil, httpx.Internal("marshal snis", err)
	}
	now := db.NowUTC()

	tx, err := r.pools.Writer.BeginTx(ctx, nil)
	if err != nil {
		return nil, httpx.Internal("begin tx", err)
	}
	defer tx.Rollback()

	var exists int
	if err := tx.QueryRowContext(ctx, `
		WITH existing AS (SELECT 1 FROM ssls WHERE id = ?)
		SELECT COUNT(1) FROM existing
	`, in.ID).Scan(&exists); err != nil {
		return nil, httpx.Internal("check ssl exists", err)
	}
	if exists > 0 {
		return nil, httpx.Conflict("ssl_exists", fmt.Sprintf("ssl %q already exists", in.ID), nil)
	}

	row := tx.QueryRowContext(ctx, `
		INSERT INTO ssls (
			id, name, snis_json, cert_pem, key_pem, mtls_enabled, client_ca_pem,
			verify_depth, enabled, version, created_at, updated_at
		) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, 1, ?, ?)
		RETURNING id, name, snis_json, cert_pem, key_pem, mtls_enabled, client_ca_pem,
		          verify_depth, enabled, version, created_at, updated_at
	`, in.ID, in.Name, string(snisBytes), in.CertPEM, in.KeyPEM, boolToInt(in.MTLSEnabled),
		in.ClientCAPEM, in.VerifyDepth, boolToInt(in.Enabled), now, now)

	rec, err := scanRecord(row)
	if err != nil {
		return nil, httpx.Internal("insert ssl", err)
	}
	if err := tx.Commit(); err != nil {
		return nil, httpx.Internal("commit ssl create", err)
	}
	v := toView(rec)
	return &v, nil
}

func ApplyTx(ctx context.Context, tx *sql.Tx, req UpsertRequest) error {
	id := strings.TrimSpace(req.ID)
	existingKey := ""
	if strings.TrimSpace(req.KeyPEM) == "" && id != "" {
		_ = tx.QueryRowContext(ctx, `SELECT key_pem FROM ssls WHERE id = ?`, id).Scan(&existingKey)
	}
	in, err := validateUpsert(id, req, existingKey)
	if err != nil {
		return err
	}
	snisBytes, err := json.Marshal(in.SNIs)
	if err != nil {
		return httpx.Internal("marshal snis", err)
	}
	now := db.NowUTC()
	_, err = tx.ExecContext(ctx, `
		INSERT INTO ssls (
			id, name, snis_json, cert_pem, key_pem, mtls_enabled, client_ca_pem,
			verify_depth, enabled, version, created_at, updated_at
		) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, 1, ?, ?)
		ON CONFLICT(id) DO UPDATE SET
			name          = excluded.name,
			snis_json     = excluded.snis_json,
			cert_pem      = excluded.cert_pem,
			key_pem       = excluded.key_pem,
			mtls_enabled  = excluded.mtls_enabled,
			client_ca_pem = excluded.client_ca_pem,
			verify_depth  = excluded.verify_depth,
			enabled       = excluded.enabled,
			version       = ssls.version + 1,
			updated_at    = excluded.updated_at
	`, in.ID, in.Name, string(snisBytes), in.CertPEM, in.KeyPEM, boolToInt(in.MTLSEnabled),
		in.ClientCAPEM, in.VerifyDepth, boolToInt(in.Enabled), now, now)
	if err != nil {
		return httpx.Internal("apply ssl", err)
	}
	return nil
}

func (r *Repository) Upsert(ctx context.Context, in validatedInput, expectedVersion *int64) (*SSL, bool, error) {
	snisBytes, err := json.Marshal(in.SNIs)
	if err != nil {
		return nil, false, httpx.Internal("marshal snis", err)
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
		WITH existing AS (SELECT version FROM ssls WHERE id = ?)
		SELECT (SELECT COUNT(1) FROM existing), COALESCE((SELECT version FROM existing LIMIT 1), 0)
	`, in.ID).Scan(&exists, &currentVer); err != nil {
		return nil, false, httpx.Internal("check ssl exists", err)
	}
	if expectedVersion != nil && (exists == 0 || currentVer != *expectedVersion) {
		return nil, false, httpx.PreconditionFailed("version_mismatch",
			fmt.Sprintf("ssl %q version mismatch (expected %d, current %d)", in.ID, *expectedVersion, currentVer))
	}

	row := tx.QueryRowContext(ctx, `
		INSERT INTO ssls (
			id, name, snis_json, cert_pem, key_pem, mtls_enabled, client_ca_pem,
			verify_depth, enabled, version, created_at, updated_at
		) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, 1, ?, ?)
		ON CONFLICT(id) DO UPDATE SET
			name          = excluded.name,
			snis_json     = excluded.snis_json,
			cert_pem      = excluded.cert_pem,
			key_pem       = excluded.key_pem,
			mtls_enabled  = excluded.mtls_enabled,
			client_ca_pem = excluded.client_ca_pem,
			verify_depth  = excluded.verify_depth,
			enabled       = excluded.enabled,
			version       = ssls.version + 1,
			updated_at    = excluded.updated_at
		RETURNING id, name, snis_json, cert_pem, key_pem, mtls_enabled, client_ca_pem,
		          verify_depth, enabled, version, created_at, updated_at
	`, in.ID, in.Name, string(snisBytes), in.CertPEM, in.KeyPEM, boolToInt(in.MTLSEnabled),
		in.ClientCAPEM, in.VerifyDepth, boolToInt(in.Enabled), now, now)

	rec, err := scanRecord(row)
	if err != nil {
		return nil, false, httpx.Internal("upsert ssl", err)
	}
	if err := tx.Commit(); err != nil {
		return nil, false, httpx.Internal("commit ssl upsert", err)
	}
	v := toView(rec)
	return &v, exists == 0, nil
}

func (r *Repository) SetEnabled(ctx context.Context, id string, enabled bool, expectedVersion *int64) (*SSL, error) {
	now := db.NowUTC()
	tx, err := r.pools.Writer.BeginTx(ctx, nil)
	if err != nil {
		return nil, httpx.Internal("begin tx", err)
	}
	defer tx.Rollback()

	var exists int
	var currentVer int64
	if err := tx.QueryRowContext(ctx, `
		WITH target AS (SELECT version FROM ssls WHERE id = ?)
		SELECT (SELECT COUNT(1) FROM target), COALESCE((SELECT version FROM target LIMIT 1), 0)
	`, id).Scan(&exists, &currentVer); err != nil {
		return nil, httpx.Internal("check ssl version", err)
	}
	if exists == 0 {
		return nil, httpx.NotFound("ssl_not_found", fmt.Sprintf("ssl %q not found", id))
	}
	if expectedVersion != nil && currentVer != *expectedVersion {
		return nil, httpx.PreconditionFailed("version_mismatch",
			fmt.Sprintf("ssl %q version mismatch (expected %d, current %d)", id, *expectedVersion, currentVer))
	}

	row := tx.QueryRowContext(ctx, `
		UPDATE ssls
		SET enabled = ?, version = version + 1, updated_at = ?
		WHERE id = ?
		RETURNING id, name, snis_json, cert_pem, key_pem, mtls_enabled, client_ca_pem,
		          verify_depth, enabled, version, created_at, updated_at
	`, boolToInt(enabled), now, id)
	rec, err := scanRecord(row)
	if err != nil {
		return nil, httpx.Internal("toggle ssl", err)
	}
	if err := tx.Commit(); err != nil {
		return nil, httpx.Internal("commit toggle ssl", err)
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
	var refsJSON string
	if err := tx.QueryRowContext(ctx, `
		WITH target AS (
			SELECT id FROM ssls WHERE id = ?
		),
		refs AS (
			SELECT id FROM listeners WHERE default_ssl_id = ?
			ORDER BY id ASC
		)
		SELECT (SELECT COUNT(1) FROM target),
		       COALESCE((SELECT json_group_array(id) FROM refs), '[]')
	`, id, id).Scan(&exists, &refsJSON); err != nil {
		return httpx.Internal("check ssl delete guards", err)
	}
	if exists == 0 {
		return httpx.NotFound("ssl_not_found", fmt.Sprintf("ssl %q not found", id))
	}

	var refListeners []string
	if err := json.Unmarshal([]byte(refsJSON), &refListeners); err == nil && len(refListeners) > 0 {
		return httpx.Conflict("ssl_in_use",
			fmt.Sprintf("ssl %q is referenced as default_ssl_id by active listeners", id),
			map[string]any{"listeners": refListeners},
		)
	}

	if _, err := tx.ExecContext(ctx, `DELETE FROM ssls WHERE id = ?`, id); err != nil {
		return httpx.Internal("delete ssl", err)
	}
	if err := tx.Commit(); err != nil {
		return httpx.Internal("commit ssl delete", err)
	}
	return nil
}

type rowScanner interface {
	Scan(dest ...any) error
}

func scanRecord(s rowScanner) (record, error) {
	var rec record
	var mtlsInt, enabledInt int
	err := s.Scan(
		&rec.ID, &rec.Name, &rec.SNIsJSON, &rec.CertPEM, &rec.KeyPEM,
		&mtlsInt, &rec.ClientCAPEM, &rec.VerifyDepth, &enabledInt,
		&rec.Version, &rec.CreatedAt, &rec.UpdatedAt,
	)
	if err != nil {
		return record{}, err
	}
	rec.MTLSEnabled = mtlsInt == 1
	rec.Enabled = enabledInt == 1
	return rec, nil
}

func toView(rec record) SSL {
	snis := make([]string, 0)
	_ = json.Unmarshal([]byte(rec.SNIsJSON), &snis)
	if snis == nil {
		snis = []string{}
	}
	return SSL{
		ID:            rec.ID,
		Name:          rec.Name,
		SNIs:          snis,
		CertPEM:       rec.CertPEM,
		KeyConfigured: rec.KeyPEM != "",
		MTLSEnabled:   rec.MTLSEnabled,
		ClientCAPEM:   rec.ClientCAPEM,
		VerifyDepth:   rec.VerifyDepth,
		Enabled:       rec.Enabled,
		Version:       rec.Version,
		CreatedAt:     rec.CreatedAt,
		UpdatedAt:     rec.UpdatedAt,
	}
}

func boolToInt(v bool) int {
	if v {
		return 1
	}
	return 0
}

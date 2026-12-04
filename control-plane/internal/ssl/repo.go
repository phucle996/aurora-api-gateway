package ssl

import (
	"context"
	"database/sql"
	"encoding/json"
	"errors"
	"fmt"

	"github.com/phucle996/aurora-api-gateway/control-plane/internal/platform/db"
	"github.com/phucle996/aurora-api-gateway/control-plane/internal/platform/httpx"
)

type Repository struct {
	pools *db.Pools
}

func NewRepository(pools *db.Pools) *Repository {
	return &Repository{pools: pools}
}

func (r *Repository) List(ctx context.Context) ([]SSL, error) {
	rows, err := r.pools.Reader.QueryContext(ctx, `
		WITH ordered AS (
			SELECT id, name, snis_json, cert_pem, key_pem, mtls_enabled, client_ca_pem,
			       verify_depth, enabled, version, created_at, updated_at
			FROM ssls
			ORDER BY id ASC
		)
		SELECT id, name, snis_json, cert_pem, key_pem, mtls_enabled, client_ca_pem,
		       verify_depth, enabled, version, created_at, updated_at
		FROM ordered
	`)
	if err != nil {
		return nil, httpx.Internal("list ssls", err)
	}
	defer rows.Close()

	out := make([]SSL, 0)
	for rows.Next() {
		rec, err := scanRecord(rows)
		if err != nil {
			return nil, httpx.Internal("scan ssl", err)
		}
		out = append(out, toView(rec))
	}
	if err := rows.Err(); err != nil {
		return nil, httpx.Internal("iterate ssls", err)
	}
	return out, nil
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

func (r *Repository) Upsert(ctx context.Context, in validatedInput) (*SSL, bool, error) {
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
	if err := tx.QueryRowContext(ctx, `
		WITH existing AS (SELECT 1 FROM ssls WHERE id = ?)
		SELECT COUNT(1) FROM existing
	`, in.ID).Scan(&exists); err != nil {
		return nil, false, httpx.Internal("check ssl exists", err)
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

func (r *Repository) SetEnabled(ctx context.Context, id string, enabled bool) (*SSL, error) {
	now := db.NowUTC()
	row := r.pools.Writer.QueryRowContext(ctx, `
		UPDATE ssls
		SET enabled = ?, version = version + 1, updated_at = ?
		WHERE id = ?
		RETURNING id, name, snis_json, cert_pem, key_pem, mtls_enabled, client_ca_pem,
		          verify_depth, enabled, version, created_at, updated_at
	`, boolToInt(enabled), now, id)
	rec, err := scanRecord(row)
	if errors.Is(err, sql.ErrNoRows) {
		return nil, httpx.NotFound("ssl_not_found", fmt.Sprintf("ssl %q not found", id))
	}
	if err != nil {
		return nil, httpx.Internal("toggle ssl", err)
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

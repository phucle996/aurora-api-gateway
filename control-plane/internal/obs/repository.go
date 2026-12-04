package obs

import (
	"context"
	"database/sql"
	"encoding/json"
	"errors"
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

func (r *Repository) List(ctx context.Context, signal string) ([]Connection, error) {
	rows, err := r.pools.Reader.QueryContext(ctx, `
		WITH filtered AS (
			SELECT id, name, signal, provider, base_url, auth_type, auth_header, auth_username,
			       auth_secret, extra_headers_json, default_database, insecure_skip_verify,
			       tls_ca_cert_pem, tls_client_cert_pem, tls_client_key_pem, tls_server_name,
			       timeout_ms, is_default, enabled, created_at, updated_at
			FROM obs_connections
			WHERE (? = '' OR signal = ?)
		)
		SELECT id, name, signal, provider, base_url, auth_type, auth_header, auth_username,
		       auth_secret, extra_headers_json, default_database, insecure_skip_verify,
		       tls_ca_cert_pem, tls_client_cert_pem, tls_client_key_pem, tls_server_name,
		       timeout_ms, is_default, enabled, created_at, updated_at
		FROM filtered
		ORDER BY signal ASC, is_default DESC, name ASC`,
		signal, signal,
	)
	if err != nil {
		return nil, httpx.Internal("list obs connections", err)
	}
	defer rows.Close()

	out := make([]Connection, 0, 8)
	for rows.Next() {
		sc, err := scanConnection(rows)
		if err != nil {
			return nil, httpx.Internal("scan obs connection", err)
		}
		out = append(out, sc.Connection)
	}
	if err := rows.Err(); err != nil {
		return nil, httpx.Internal("iterate obs connections", err)
	}
	return out, nil
}

func (r *Repository) GetStored(ctx context.Context, id string) (*storedConnection, error) {
	row := r.pools.Reader.QueryRowContext(ctx, `
		SELECT id, name, signal, provider, base_url, auth_type, auth_header, auth_username,
		       auth_secret, extra_headers_json, default_database, insecure_skip_verify,
		       tls_ca_cert_pem, tls_client_cert_pem, tls_client_key_pem, tls_server_name,
		       timeout_ms, is_default, enabled, created_at, updated_at
		FROM obs_connections
		WHERE id = ?`, id)
	sc, err := scanConnection(row)
	if errors.Is(err, sql.ErrNoRows) {
		return nil, httpx.NotFound("obs_connection_not_found", "observability connection not found")
	}
	if err != nil {
		return nil, httpx.Internal("get obs connection", err)
	}
	return sc, nil
}

func (r *Repository) ResolveForSignal(ctx context.Context, signal, connectionID string) (*storedConnection, error) {
	id := strings.TrimSpace(connectionID)
	row := r.pools.Reader.QueryRowContext(ctx, `
		WITH target AS (
			SELECT id, name, signal, provider, base_url, auth_type, auth_header, auth_username,
			       auth_secret, extra_headers_json, default_database, insecure_skip_verify,
			       tls_ca_cert_pem, tls_client_cert_pem, tls_client_key_pem, tls_server_name,
			       timeout_ms, is_default, enabled, created_at, updated_at
			FROM obs_connections
			WHERE signal = ?
			  AND enabled = 1
			  AND (? = '' OR id = ?)
			ORDER BY is_default DESC, created_at ASC
			LIMIT 1
		)
		SELECT id, name, signal, provider, base_url, auth_type, auth_header, auth_username,
		       auth_secret, extra_headers_json, default_database, insecure_skip_verify,
		       tls_ca_cert_pem, tls_client_cert_pem, tls_client_key_pem, tls_server_name,
		       timeout_ms, is_default, enabled, created_at, updated_at
		FROM target`,
		signal, id, id,
	)
	sc, err := scanConnection(row)
	if errors.Is(err, sql.ErrNoRows) {
		return nil, httpx.NotFound("no_obs_connection", "no enabled "+signal+" datasource configured; add one under Observability -> Connections")
	}
	if err != nil {
		return nil, httpx.Internal("resolve obs connection", err)
	}
	return sc, nil
}

func (r *Repository) Upsert(ctx context.Context, sc storedConnection, createOnly, clearSecret, clearClientKey bool) (*Connection, bool, error) {
	now := db.NowUTC()
	headersJSON, err := json.Marshal(nonNilMap(sc.ExtraHeaders))
	if err != nil {
		return nil, false, httpx.Internal("marshal extra headers", err)
	}

	var created bool
	var out *Connection
	tx, err := r.pools.Writer.BeginTx(ctx, nil)
	if err != nil {
		return nil, false, httpx.Internal("begin obs upsert tx", err)
	}
	defer func() { _ = tx.Rollback() }()

	var existingSecret, existingClientKey, existingCreatedAt string
	err = tx.QueryRowContext(ctx, `SELECT auth_secret, tls_client_key_pem, created_at FROM obs_connections WHERE id = ?`, sc.ID).
		Scan(&existingSecret, &existingClientKey, &existingCreatedAt)
	exists := err == nil
	if err != nil && !errors.Is(err, sql.ErrNoRows) {
		return nil, false, httpx.Internal("lookup obs connection", err)
	}
	if createOnly && exists {
		return nil, false, httpx.Conflict("obs_connection_exists", "observability connection id already exists", nil)
	}

	secretToStore := sc.AuthSecret
	if exists && secretToStore == "" && !clearSecret {
		secretToStore = existingSecret
	}
	clientKeyToStore := sc.TLSClientKeyPEM
	if exists && clientKeyToStore == "" && !clearClientKey {
		clientKeyToStore = existingClientKey
	}
	if sc.TLSClientCertPEM == "" {
		clientKeyToStore = ""
	}
	if sc.TLSClientCertPEM != "" && clientKeyToStore != "" {
		if err := validateClientKeyPair(sc.TLSClientCertPEM, clientKeyToStore); err != nil {
			return nil, false, err
		}
	}

	var existingCount int
	_ = tx.QueryRowContext(ctx, `SELECT COUNT(1) FROM obs_connections WHERE signal = ? AND id != ?`, sc.Signal, sc.ID).Scan(&existingCount)
	isDefault := sc.IsDefault
	if existingCount == 0 && sc.Enabled {
		isDefault = true
	}

	if isDefault {
		if _, err := tx.ExecContext(ctx, `UPDATE obs_connections SET is_default = 0 WHERE signal = ? AND id != ?`, sc.Signal, sc.ID); err != nil {
			return nil, false, httpx.Internal("clear previous default obs connection", err)
		}
	}

	createdAt := existingCreatedAt
	if !exists {
		createdAt = now
		created = true
	}

	_, err = tx.ExecContext(ctx, `
		INSERT INTO obs_connections (
			id, name, signal, provider, base_url, auth_type, auth_header, auth_username,
			auth_secret, extra_headers_json, default_database, insecure_skip_verify,
			tls_ca_cert_pem, tls_client_cert_pem, tls_client_key_pem, tls_server_name,
			timeout_ms, is_default, enabled, created_at, updated_at
		) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
		ON CONFLICT(id) DO UPDATE SET
			name = excluded.name,
			signal = excluded.signal,
			provider = excluded.provider,
			base_url = excluded.base_url,
			auth_type = excluded.auth_type,
			auth_header = excluded.auth_header,
			auth_username = excluded.auth_username,
			auth_secret = excluded.auth_secret,
			extra_headers_json = excluded.extra_headers_json,
			default_database = excluded.default_database,
			insecure_skip_verify = excluded.insecure_skip_verify,
			tls_ca_cert_pem = excluded.tls_ca_cert_pem,
			tls_client_cert_pem = excluded.tls_client_cert_pem,
			tls_client_key_pem = excluded.tls_client_key_pem,
			tls_server_name = excluded.tls_server_name,
			timeout_ms = excluded.timeout_ms,
			is_default = excluded.is_default,
			enabled = excluded.enabled,
			updated_at = excluded.updated_at`,
		sc.ID, sc.Name, sc.Signal, sc.Provider, sc.BaseURL, sc.AuthType, sc.AuthHeader, sc.AuthUsername,
		secretToStore, string(headersJSON), sc.DefaultDatabase, boolToInt(sc.InsecureSkipVerify),
		sc.TLSCACertPEM, sc.TLSClientCertPEM, clientKeyToStore, sc.TLSServerName,
		sc.TimeoutMS, boolToInt(isDefault), boolToInt(sc.Enabled), createdAt, now,
	)
	if err != nil {
		return nil, false, httpx.Internal("save obs connection", err)
	}
	if err := tx.Commit(); err != nil {
		return nil, false, httpx.Internal("commit obs connection", err)
	}

	saved := sc.Connection
	saved.HasSecret = secretToStore != ""
	saved.HasClientKey = clientKeyToStore != ""
	saved.IsDefault = isDefault
	saved.CreatedAt = createdAt
	saved.UpdatedAt = now
	out = &saved
	return out, created, nil
}

func (r *Repository) Delete(ctx context.Context, id string) error {
	tx, err := r.pools.Writer.BeginTx(ctx, nil)
	if err != nil {
		return httpx.Internal("begin obs delete tx", err)
	}
	defer func() { _ = tx.Rollback() }()

	var signal string
	var wasDefault int
	err = tx.QueryRowContext(ctx, `SELECT signal, is_default FROM obs_connections WHERE id = ?`, id).Scan(&signal, &wasDefault)
	if errors.Is(err, sql.ErrNoRows) {
		return httpx.NotFound("obs_connection_not_found", "observability connection not found")
	}
	if err != nil {
		return httpx.Internal("lookup obs connection before delete", err)
	}

	if _, err := tx.ExecContext(ctx, `DELETE FROM obs_connections WHERE id = ?`, id); err != nil {
		return httpx.Internal("delete obs connection", err)
	}

	if wasDefault == 1 {
		_, _ = tx.ExecContext(ctx, `
			UPDATE obs_connections
			SET is_default = 1
			WHERE id = (
				SELECT id FROM obs_connections
				WHERE signal = ? AND enabled = 1
				ORDER BY created_at ASC
				LIMIT 1
			)`, signal)
	}
	if err := tx.Commit(); err != nil {
		return httpx.Internal("commit obs delete", err)
	}
	return nil
}

type scanner interface {
	Scan(dest ...any) error
}

func scanConnection(s scanner) (*storedConnection, error) {
	var sc storedConnection
	var headersJSON string
	var insecure, isDefault, enabled int
	if err := s.Scan(
		&sc.ID, &sc.Name, &sc.Signal, &sc.Provider, &sc.BaseURL,
		&sc.AuthType, &sc.AuthHeader, &sc.AuthUsername, &sc.AuthSecret,
		&headersJSON, &sc.DefaultDatabase, &insecure,
		&sc.TLSCACertPEM, &sc.TLSClientCertPEM, &sc.TLSClientKeyPEM, &sc.TLSServerName,
		&sc.TimeoutMS, &isDefault, &enabled, &sc.CreatedAt, &sc.UpdatedAt,
	); err != nil {
		return nil, err
	}
	sc.HasSecret = sc.AuthSecret != ""
	sc.HasClientKey = sc.TLSClientKeyPEM != ""
	sc.InsecureSkipVerify = insecure == 1
	sc.IsDefault = isDefault == 1
	sc.Enabled = enabled == 1
	if headersJSON != "" && headersJSON != "{}" {
		var hdrs map[string]string
		if err := json.Unmarshal([]byte(headersJSON), &hdrs); err == nil && len(hdrs) > 0 {
			sc.ExtraHeaders = hdrs
		}
	}
	return &sc, nil
}

func boolToInt(b bool) int {
	if b {
		return 1
	}
	return 0
}

func nonNilMap(m map[string]string) map[string]string {
	if m == nil {
		return map[string]string{}
	}
	return m
}

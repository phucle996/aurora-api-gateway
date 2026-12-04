package listener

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

func (r *Repository) List(ctx context.Context, page httpx.PageQuery, protocolFilter string) ([]Listener, int, error) {
	rows, err := r.pools.Reader.QueryContext(ctx, `
		WITH filtered AS (
			SELECT id, name, bind, port, protocol, http1, http2, http3, proxy_protocol,
			       default_ssl_id, forward_target_type, upstream_id, direct_endpoint,
			       acl_json, proxy_timeout, proxy_connect_timeout,
			       enabled, version, created_at, updated_at
			FROM listeners
			WHERE (? = -1 OR enabled = ?)
			  AND (? = '' OR protocol = ?)
		),
		counted AS (
			SELECT COUNT(1) AS total FROM filtered
		)
		SELECT f.id, f.name, f.bind, f.port, f.protocol, f.http1, f.http2, f.http3, f.proxy_protocol,
		       f.default_ssl_id, f.forward_target_type, f.upstream_id, f.direct_endpoint,
		       f.acl_json, f.proxy_timeout, f.proxy_connect_timeout,
		       f.enabled, f.version, f.created_at, f.updated_at, c.total
		FROM filtered f
		CROSS JOIN counted c
		ORDER BY f.port ASC, f.id ASC
		LIMIT ? OFFSET ?
	`, page.EnabledInt, page.EnabledInt, protocolFilter, protocolFilter, page.Limit, page.Offset)
	if err != nil {
		return nil, 0, httpx.Internal("list listeners", err)
	}
	defer rows.Close()

	out := make([]Listener, 0)
	total := 0
	for rows.Next() {
		var rec record
		var h1, h2, h3, pp, en int
		if err := rows.Scan(
			&rec.ID, &rec.Name, &rec.Bind, &rec.Port, &rec.Protocol,
			&h1, &h2, &h3, &pp, &rec.DefaultSSLID, &rec.ForwardTargetType,
			&rec.UpstreamID, &rec.DirectEndpoint, &rec.ACLJSON,
			&rec.ProxyTimeout, &rec.ProxyConnectTimeout,
			&en, &rec.Version, &rec.CreatedAt, &rec.UpdatedAt, &total,
		); err != nil {
			return nil, 0, httpx.Internal("scan listener", err)
		}
		rec.HTTP1 = h1 == 1
		rec.HTTP2 = h2 == 1
		rec.HTTP3 = h3 == 1
		rec.ProxyProtocol = pp == 1
		rec.Enabled = en == 1
		out = append(out, toView(rec))
	}
	if err := rows.Err(); err != nil {
		return nil, 0, httpx.Internal("iterate listeners", err)
	}
	if total == 0 && page.Offset > 0 {
		_ = r.pools.Reader.QueryRowContext(ctx, `SELECT COUNT(1) FROM listeners WHERE (? = -1 OR enabled = ?) AND (? = '' OR protocol = ?)`, page.EnabledInt, page.EnabledInt, protocolFilter, protocolFilter).Scan(&total)
	}
	return out, total, nil
}

func (r *Repository) GetByID(ctx context.Context, id string) (*Listener, error) {
	row := r.pools.Reader.QueryRowContext(ctx, `
		WITH target AS (
			SELECT id, name, bind, port, protocol, http1, http2, http3, proxy_protocol,
			       default_ssl_id, forward_target_type, upstream_id, direct_endpoint,
			       acl_json, proxy_timeout, proxy_connect_timeout,
			       enabled, version, created_at, updated_at
			FROM listeners
			WHERE id = ?
		)
		SELECT id, name, bind, port, protocol, http1, http2, http3, proxy_protocol,
		       default_ssl_id, forward_target_type, upstream_id, direct_endpoint,
		       acl_json, proxy_timeout, proxy_connect_timeout,
		       enabled, version, created_at, updated_at
		FROM target
	`, id)
	rec, err := scanRecord(row)
	if errors.Is(err, sql.ErrNoRows) {
		return nil, httpx.NotFound("listener_not_found", fmt.Sprintf("listener %q not found", id))
	}
	if err != nil {
		return nil, httpx.Internal("get listener", err)
	}
	v := toView(rec)
	return &v, nil
}

func (r *Repository) Create(ctx context.Context, in validatedInput) (*Listener, error) {
	return r.write(ctx, in, false)
}

func (r *Repository) Upsert(ctx context.Context, in validatedInput, expectedVersion *int64) (*Listener, bool, error) {
	tx, err := r.pools.Writer.BeginTx(ctx, nil)
	if err != nil {
		return nil, false, httpx.Internal("begin tx", err)
	}
	defer tx.Rollback()

	exists, err := checkWriteGuards(ctx, tx, in, true, expectedVersion)
	if err != nil {
		return nil, false, err
	}

	rec, err := execUpsert(ctx, tx, in)
	if err != nil {
		return nil, false, err
	}
	if err := tx.Commit(); err != nil {
		return nil, false, httpx.Internal("commit listener upsert", err)
	}
	v := toView(rec)
	return &v, !exists, nil
}

func (r *Repository) write(ctx context.Context, in validatedInput, allowUpdate bool) (*Listener, error) {
	tx, err := r.pools.Writer.BeginTx(ctx, nil)
	if err != nil {
		return nil, httpx.Internal("begin tx", err)
	}
	defer tx.Rollback()

	if _, err := checkWriteGuards(ctx, tx, in, allowUpdate, nil); err != nil {
		return nil, err
	}

	rec, err := execUpsert(ctx, tx, in)
	if err != nil {
		return nil, err
	}
	if err := tx.Commit(); err != nil {
		return nil, httpx.Internal("commit listener create", err)
	}
	v := toView(rec)
	return &v, nil
}

func checkWriteGuards(ctx context.Context, tx *sql.Tx, in validatedInput, allowUpdate bool, expectedVersion *int64) (bool, error) {
	wantsTCP := boolToInt(in.Protocol == "http" || in.Protocol == "tcp" || (in.Protocol == "https" && (in.HTTP1 || in.HTTP2)))
	wantsUDP := boolToInt(in.Protocol == "udp" || (in.Protocol == "https" && in.HTTP3))

	var exists int
	var currentVer int64
	var sslOK, upstreamOK int
	var conflictsJSON string
	err := tx.QueryRowContext(ctx, `
		WITH existing AS (
			SELECT version FROM listeners WHERE id = ?
		),
		ssl_check AS (
			SELECT CASE WHEN ? = '' THEN 1 ELSE (SELECT COUNT(1) FROM ssls WHERE id = ?) END AS ok
		),
		upstream_check AS (
			SELECT CASE WHEN ? = '' THEN 1 ELSE (SELECT COUNT(1) FROM upstreams WHERE id = ?) END AS ok
		),
		port_conflicts AS (
			SELECT id
			FROM listeners
			WHERE id <> ?
			  AND bind = ?
			  AND port = ?
			  AND (
				(? = 1 AND protocol IN ('http', 'https', 'tcp'))
				OR
				(? = 1 AND (protocol = 'udp' OR (protocol = 'https' AND http3 = 1)))
			  )
			ORDER BY id ASC
		)
		SELECT (SELECT COUNT(1) FROM existing),
		       COALESCE((SELECT version FROM existing LIMIT 1), 0),
		       (SELECT ok FROM ssl_check),
		       (SELECT ok FROM upstream_check),
		       COALESCE((SELECT json_group_array(id) FROM port_conflicts), '[]')
	`, in.ID, in.DefaultSSLID, in.DefaultSSLID, in.UpstreamID, in.UpstreamID,
		in.ID, in.Bind, in.Port, wantsTCP, wantsUDP).Scan(&exists, &currentVer, &sslOK, &upstreamOK, &conflictsJSON)
	if err != nil {
		return false, httpx.Internal("check listener write guards", err)
	}

	if !allowUpdate && exists > 0 {
		return true, httpx.Conflict("listener_exists", fmt.Sprintf("listener %q already exists", in.ID), nil)
	}
	if expectedVersion != nil && (exists == 0 || currentVer != *expectedVersion) {
		return exists > 0, httpx.PreconditionFailed("version_mismatch",
			fmt.Sprintf("listener %q version mismatch (expected %d, current %d)", in.ID, *expectedVersion, currentVer))
	}
	if sslOK == 0 {
		return exists > 0, httpx.Validation("unknown_default_ssl", fmt.Sprintf("default_ssl_id %q does not exist", in.DefaultSSLID))
	}
	if upstreamOK == 0 {
		return exists > 0, httpx.Validation("unknown_upstream", fmt.Sprintf("upstream_id %q does not exist", in.UpstreamID))
	}

	var conflicts []string
	_ = json.Unmarshal([]byte(conflictsJSON), &conflicts)
	if len(conflicts) > 0 {
		return exists > 0, httpx.Conflict("port_conflict",
			fmt.Sprintf("bind %s:%d (%s) conflicts with existing listener(s)", in.Bind, in.Port, in.Protocol),
			map[string]any{"listeners": conflicts},
		)
	}
	return exists > 0, nil
}

func ApplyTx(ctx context.Context, tx *sql.Tx, req UpsertRequest) error {
	in, err := validateUpsert(strings.TrimSpace(req.ID), req)
	if err != nil {
		return err
	}
	_, err = execUpsert(ctx, tx, in)
	return err
}

func execUpsert(ctx context.Context, tx *sql.Tx, in validatedInput) (record, error) {
	aclBytes, err := json.Marshal(in.ACL)
	if err != nil {
		return record{}, httpx.Internal("marshal acl", err)
	}
	now := db.NowUTC()
	row := tx.QueryRowContext(ctx, `
		INSERT INTO listeners (
			id, name, bind, port, protocol, http1, http2, http3, proxy_protocol,
			default_ssl_id, forward_target_type, upstream_id, direct_endpoint,
			acl_json, proxy_timeout, proxy_connect_timeout,
			enabled, version, created_at, updated_at
		) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, 1, ?, ?)
		ON CONFLICT(id) DO UPDATE SET
			name                  = excluded.name,
			bind                  = excluded.bind,
			port                  = excluded.port,
			protocol              = excluded.protocol,
			http1                 = excluded.http1,
			http2                 = excluded.http2,
			http3                 = excluded.http3,
			proxy_protocol        = excluded.proxy_protocol,
			default_ssl_id        = excluded.default_ssl_id,
			forward_target_type   = excluded.forward_target_type,
			upstream_id           = excluded.upstream_id,
			direct_endpoint       = excluded.direct_endpoint,
			acl_json              = excluded.acl_json,
			proxy_timeout         = excluded.proxy_timeout,
			proxy_connect_timeout = excluded.proxy_connect_timeout,
			enabled               = excluded.enabled,
			version               = listeners.version + 1,
			updated_at            = excluded.updated_at
		RETURNING id, name, bind, port, protocol, http1, http2, http3, proxy_protocol,
		          default_ssl_id, forward_target_type, upstream_id, direct_endpoint,
		          acl_json, proxy_timeout, proxy_connect_timeout,
		          enabled, version, created_at, updated_at
	`, in.ID, in.Name, in.Bind, in.Port, in.Protocol,
		boolToInt(in.HTTP1), boolToInt(in.HTTP2), boolToInt(in.HTTP3), boolToInt(in.ProxyProtocol),
		in.DefaultSSLID, in.ForwardTargetType, in.UpstreamID, in.DirectEndpoint,
		string(aclBytes), in.ProxyTimeout, in.ProxyConnectTimeout,
		boolToInt(in.Enabled), now, now)

	rec, err := scanRecord(row)
	if err != nil {
		return record{}, httpx.Internal("upsert listener", err)
	}
	return rec, nil
}

func (r *Repository) SetEnabled(ctx context.Context, id string, enabled bool, expectedVersion *int64) (*Listener, error) {
	now := db.NowUTC()
	tx, err := r.pools.Writer.BeginTx(ctx, nil)
	if err != nil {
		return nil, httpx.Internal("begin tx", err)
	}
	defer tx.Rollback()

	var exists int
	var currentVer int64
	if err := tx.QueryRowContext(ctx, `
		WITH target AS (SELECT version FROM listeners WHERE id = ?)
		SELECT (SELECT COUNT(1) FROM target), COALESCE((SELECT version FROM target LIMIT 1), 0)
	`, id).Scan(&exists, &currentVer); err != nil {
		return nil, httpx.Internal("check listener version", err)
	}
	if exists == 0 {
		return nil, httpx.NotFound("listener_not_found", fmt.Sprintf("listener %q not found", id))
	}
	if expectedVersion != nil && currentVer != *expectedVersion {
		return nil, httpx.PreconditionFailed("version_mismatch",
			fmt.Sprintf("listener %q version mismatch (expected %d, current %d)", id, *expectedVersion, currentVer))
	}

	row := tx.QueryRowContext(ctx, `
		UPDATE listeners
		SET enabled = ?, version = version + 1, updated_at = ?
		WHERE id = ?
		RETURNING id, name, bind, port, protocol, http1, http2, http3, proxy_protocol,
		          default_ssl_id, forward_target_type, upstream_id, direct_endpoint,
		          acl_json, proxy_timeout, proxy_connect_timeout,
		          enabled, version, created_at, updated_at
	`, boolToInt(enabled), now, id)
	rec, err := scanRecord(row)
	if err != nil {
		return nil, httpx.Internal("toggle listener", err)
	}
	if err := tx.Commit(); err != nil {
		return nil, httpx.Internal("commit toggle listener", err)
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
	var routeRefsJSON string
	if err := tx.QueryRowContext(ctx, `
		WITH target AS (
			SELECT id FROM listeners WHERE id = ?
		),
		route_refs AS (
			SELECT DISTINCT r.id
			FROM routes r
			WHERE EXISTS (
				SELECT 1 FROM json_each(r.listener_ids_json) j
				WHERE j.value = ?
			)
			ORDER BY r.id ASC
		)
		SELECT (SELECT COUNT(1) FROM target),
		       COALESCE((SELECT json_group_array(id) FROM route_refs), '[]')
	`, id, id).Scan(&exists, &routeRefsJSON); err != nil {
		return httpx.Internal("check listener delete guards", err)
	}
	if exists == 0 {
		return httpx.NotFound("listener_not_found", fmt.Sprintf("listener %q not found", id))
	}

	var routeRefs []string
	_ = json.Unmarshal([]byte(routeRefsJSON), &routeRefs)
	if len(routeRefs) > 0 {
		return httpx.Conflict("listener_in_use",
			fmt.Sprintf("listener %q is still referenced by routes", id),
			map[string]any{"routes": routeRefs},
		)
	}

	if _, err := tx.ExecContext(ctx, `DELETE FROM listeners WHERE id = ?`, id); err != nil {
		return httpx.Internal("delete listener", err)
	}
	if err := tx.Commit(); err != nil {
		return httpx.Internal("commit listener delete", err)
	}
	return nil
}

type rowScanner interface {
	Scan(dest ...any) error
}

func scanRecord(s rowScanner) (record, error) {
	var rec record
	var h1, h2, h3, pp, en int
	err := s.Scan(
		&rec.ID, &rec.Name, &rec.Bind, &rec.Port, &rec.Protocol,
		&h1, &h2, &h3, &pp, &rec.DefaultSSLID, &rec.ForwardTargetType,
		&rec.UpstreamID, &rec.DirectEndpoint, &rec.ACLJSON,
		&rec.ProxyTimeout, &rec.ProxyConnectTimeout,
		&en, &rec.Version, &rec.CreatedAt, &rec.UpdatedAt,
	)
	if err != nil {
		return record{}, err
	}
	rec.HTTP1 = h1 == 1
	rec.HTTP2 = h2 == 1
	rec.HTTP3 = h3 == 1
	rec.ProxyProtocol = pp == 1
	rec.Enabled = en == 1
	return rec, nil
}

func toView(rec record) Listener {
	var acl []ACLRule
	if rec.ACLJSON != "" && rec.ACLJSON != "[]" {
		_ = json.Unmarshal([]byte(rec.ACLJSON), &acl)
	}
	return Listener{
		ID:                  rec.ID,
		Name:                rec.Name,
		Bind:                rec.Bind,
		Port:                rec.Port,
		Protocol:            rec.Protocol,
		HTTP1:               rec.HTTP1,
		HTTP2:               rec.HTTP2,
		HTTP3:               rec.HTTP3,
		ProxyProtocol:       rec.ProxyProtocol,
		DefaultSSLID:        rec.DefaultSSLID,
		ForwardTargetType:   rec.ForwardTargetType,
		UpstreamID:          rec.UpstreamID,
		DirectEndpoint:      rec.DirectEndpoint,
		ACL:                 acl,
		ProxyTimeout:        rec.ProxyTimeout,
		ProxyConnectTimeout: rec.ProxyConnectTimeout,
		Enabled:             rec.Enabled,
		Version:             rec.Version,
		CreatedAt:           rec.CreatedAt,
		UpdatedAt:           rec.UpdatedAt,
	}
}

func boolToInt(v bool) int {
	if v {
		return 1
	}
	return 0
}

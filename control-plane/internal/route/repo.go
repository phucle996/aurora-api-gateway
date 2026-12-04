package route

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

func (r *Repository) List(ctx context.Context, page httpx.PageQuery, hostFilter string) ([]Route, int, error) {
	rows, err := r.pools.Reader.QueryContext(ctx, `
		WITH filtered AS (
			SELECT id, name, host, path, priority, strip_path, websocket,
			       max_compress_body_bytes, listener_ids_json, upstream_id,
			       extra_upstreams_json, ingress_ids_json, egress_ids_json,
			       enabled, version, created_at, updated_at
			FROM routes
			WHERE (? = -1 OR enabled = ?)
			  AND (? = '' OR host = ?)
		),
		counted AS (
			SELECT COUNT(1) AS total FROM filtered
		)
		SELECT f.id, f.name, f.host, f.path, f.priority, f.strip_path, f.websocket,
		       f.max_compress_body_bytes, f.listener_ids_json, f.upstream_id,
		       f.extra_upstreams_json, f.ingress_ids_json, f.egress_ids_json,
		       f.enabled, f.version, f.created_at, f.updated_at, c.total
		FROM filtered f
		CROSS JOIN counted c
		ORDER BY f.host ASC, f.priority DESC, f.id ASC
		LIMIT ? OFFSET ?
	`, page.EnabledInt, page.EnabledInt, hostFilter, hostFilter, page.Limit, page.Offset)
	if err != nil {
		return nil, 0, httpx.Internal("list routes", err)
	}
	defer rows.Close()

	out := make([]Route, 0)
	total := 0
	for rows.Next() {
		var rec record
		var stripInt, wsInt, enInt int
		if err := rows.Scan(
			&rec.ID, &rec.Name, &rec.Host, &rec.Path, &rec.Priority,
			&stripInt, &wsInt, &rec.MaxCompressBodyBytes,
			&rec.ListenerIDsJSON, &rec.UpstreamID, &rec.ExtraUpstreamsJSON,
			&rec.IngressIDsJSON, &rec.EgressIDsJSON,
			&enInt, &rec.Version, &rec.CreatedAt, &rec.UpdatedAt, &total,
		); err != nil {
			return nil, 0, httpx.Internal("scan route", err)
		}
		rec.StripPath = stripInt == 1
		rec.WebSocket = wsInt == 1
		rec.Enabled = enInt == 1
		out = append(out, toView(rec))
	}
	if err := rows.Err(); err != nil {
		return nil, 0, httpx.Internal("iterate routes", err)
	}
	if total == 0 && page.Offset > 0 {
		_ = r.pools.Reader.QueryRowContext(ctx, `SELECT COUNT(1) FROM routes WHERE (? = -1 OR enabled = ?) AND (? = '' OR host = ?)`,
			page.EnabledInt, page.EnabledInt, hostFilter, hostFilter).Scan(&total)
	}
	return out, total, nil
}

func (r *Repository) GetByID(ctx context.Context, id string) (*Route, error) {
	row := r.pools.Reader.QueryRowContext(ctx, `
		WITH target AS (
			SELECT id, name, host, path, priority, strip_path, websocket,
			       max_compress_body_bytes, listener_ids_json, upstream_id,
			       extra_upstreams_json, ingress_ids_json, egress_ids_json,
			       enabled, version, created_at, updated_at
			FROM routes
			WHERE id = ?
		)
		SELECT id, name, host, path, priority, strip_path, websocket,
		       max_compress_body_bytes, listener_ids_json, upstream_id,
		       extra_upstreams_json, ingress_ids_json, egress_ids_json,
		       enabled, version, created_at, updated_at
		FROM target
	`, id)
	rec, err := scanRecord(row)
	if errors.Is(err, sql.ErrNoRows) {
		return nil, httpx.NotFound("route_not_found", fmt.Sprintf("route %q not found", id))
	}
	if err != nil {
		return nil, httpx.Internal("get route", err)
	}
	v := toView(rec)
	return &v, nil
}

func (r *Repository) Create(ctx context.Context, in validatedInput) (*Route, error) {
	tx, err := r.pools.Writer.BeginTx(ctx, nil)
	if err != nil {
		return nil, httpx.Internal("begin tx", err)
	}
	defer tx.Rollback()

	if _, err := checkWriteGuards(ctx, tx, in, false, nil); err != nil {
		return nil, err
	}
	rec, err := execUpsert(ctx, tx, in)
	if err != nil {
		return nil, err
	}
	if err := tx.Commit(); err != nil {
		return nil, httpx.Internal("commit route create", err)
	}
	v := toView(rec)
	return &v, nil
}

func (r *Repository) Upsert(ctx context.Context, in validatedInput, expectedVersion *int64) (*Route, bool, error) {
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
		return nil, false, httpx.Internal("commit route upsert", err)
	}
	v := toView(rec)
	return &v, !exists, nil
}

func checkWriteGuards(ctx context.Context, tx *sql.Tx, in validatedInput, allowUpdate bool, expectedVersion *int64) (bool, error) {
	allUpstreams := make([]string, 0, 1+len(in.ExtraUpstreams))
	if in.UpstreamID != "" {
		allUpstreams = append(allUpstreams, in.UpstreamID)
	}
	allUpstreams = append(allUpstreams, in.ExtraUpstreams...)

	upstreamsJSON, _ := json.Marshal(allUpstreams)
	listenersJSON, _ := json.Marshal(in.ListenerIDs)
	ingressJSON, _ := json.Marshal(in.Ingress)
	egressJSON, _ := json.Marshal(in.Egress)

	var exists int
	var currentVer int64
	var missingUpstreams, badListeners, badIngress, badEgress string
	err := tx.QueryRowContext(ctx, `
		WITH existing AS (
			SELECT version FROM routes WHERE id = ?
		),
		req_upstreams AS (
			SELECT DISTINCT value AS id FROM json_each(?)
		),
		missing_upstreams AS (
			SELECT r.id
			FROM req_upstreams r
			LEFT JOIN upstreams u ON u.id = r.id
			WHERE u.id IS NULL
			ORDER BY r.id ASC
		),
		req_listeners AS (
			SELECT value AS id FROM json_each(?)
		),
		bad_listeners AS (
			SELECT r.id
			FROM req_listeners r
			LEFT JOIN listeners l ON l.id = r.id
			WHERE l.id IS NULL OR l.protocol NOT IN ('http', 'https')
			ORDER BY r.id ASC
		),
		req_ingress AS (
			SELECT value AS id FROM json_each(?)
		),
		bad_ingress AS (
			SELECT r.id
			FROM req_ingress r
			LEFT JOIN plugins p ON p.id = r.id
			WHERE p.id IS NULL OR p.phase <> 'ingress'
			ORDER BY r.id ASC
		),
		req_egress AS (
			SELECT value AS id FROM json_each(?)
		),
		bad_egress AS (
			SELECT r.id
			FROM req_egress r
			LEFT JOIN plugins p ON p.id = r.id
			WHERE p.id IS NULL OR p.phase <> 'egress'
			ORDER BY r.id ASC
		)
		SELECT (SELECT COUNT(1) FROM existing),
		       COALESCE((SELECT version FROM existing LIMIT 1), 0),
		       COALESCE((SELECT json_group_array(id) FROM missing_upstreams), '[]'),
		       COALESCE((SELECT json_group_array(id) FROM bad_listeners), '[]'),
		       COALESCE((SELECT json_group_array(id) FROM bad_ingress), '[]'),
		       COALESCE((SELECT json_group_array(id) FROM bad_egress), '[]')
	`, in.ID, string(upstreamsJSON), string(listenersJSON), string(ingressJSON), string(egressJSON)).Scan(
		&exists, &currentVer, &missingUpstreams, &badListeners, &badIngress, &badEgress,
	)
	if err != nil {
		return false, httpx.Internal("check route write guards", err)
	}

	if !allowUpdate && exists > 0 {
		return true, httpx.Conflict("route_exists", fmt.Sprintf("route %q already exists", in.ID), nil)
	}
	if expectedVersion != nil && (exists == 0 || currentVer != *expectedVersion) {
		return exists > 0, httpx.PreconditionFailed("version_mismatch",
			fmt.Sprintf("route %q version mismatch (expected %d, current %d)", in.ID, *expectedVersion, currentVer))
	}

	var missUp, badLis, badIn, badEg []string
	_ = json.Unmarshal([]byte(missingUpstreams), &missUp)
	_ = json.Unmarshal([]byte(badListeners), &badLis)
	_ = json.Unmarshal([]byte(badIngress), &badIn)
	_ = json.Unmarshal([]byte(badEgress), &badEg)

	if len(missUp) > 0 {
		return exists > 0, httpx.Validation("unknown_upstream", fmt.Sprintf("route references unknown upstream(s): %v", missUp))
	}
	if len(badLis) > 0 {
		return exists > 0, httpx.Validation("invalid_listener", fmt.Sprintf("route references missing or non-L7 listener(s): %v", badLis))
	}
	if len(badIn) > 0 {
		return exists > 0, httpx.Validation("invalid_ingress_plugin", fmt.Sprintf("route references missing or non-ingress plugin(s): %v", badIn))
	}
	if len(badEg) > 0 {
		return exists > 0, httpx.Validation("invalid_egress_plugin", fmt.Sprintf("route references missing or non-egress plugin(s): %v", badEg))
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
	listenersJSON, _ := json.Marshal(in.ListenerIDs)
	extraJSON, _ := json.Marshal(in.ExtraUpstreams)
	ingressJSON, _ := json.Marshal(in.Ingress)
	egressJSON, _ := json.Marshal(in.Egress)
	now := db.NowUTC()

	row := tx.QueryRowContext(ctx, `
		INSERT INTO routes (
			id, name, host, path, priority, strip_path, websocket,
			max_compress_body_bytes, listener_ids_json, upstream_id,
			extra_upstreams_json, ingress_ids_json, egress_ids_json,
			enabled, version, created_at, updated_at
		) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, 1, ?, ?)
		ON CONFLICT(id) DO UPDATE SET
			name                    = excluded.name,
			host                    = excluded.host,
			path                    = excluded.path,
			priority                = excluded.priority,
			strip_path              = excluded.strip_path,
			websocket               = excluded.websocket,
			max_compress_body_bytes = excluded.max_compress_body_bytes,
			listener_ids_json       = excluded.listener_ids_json,
			upstream_id             = excluded.upstream_id,
			extra_upstreams_json    = excluded.extra_upstreams_json,
			ingress_ids_json        = excluded.ingress_ids_json,
			egress_ids_json         = excluded.egress_ids_json,
			enabled                 = excluded.enabled,
			version                 = routes.version + 1,
			updated_at              = excluded.updated_at
		RETURNING id, name, host, path, priority, strip_path, websocket,
		          max_compress_body_bytes, listener_ids_json, upstream_id,
		          extra_upstreams_json, ingress_ids_json, egress_ids_json,
		          enabled, version, created_at, updated_at
	`, in.ID, in.Name, in.Host, in.Path, in.Priority,
		boolToInt(in.StripPath), boolToInt(in.WebSocket), in.MaxCompressBodyBytes,
		string(listenersJSON), in.UpstreamID, string(extraJSON),
		string(ingressJSON), string(egressJSON), boolToInt(in.Enabled), now, now)

	rec, err := scanRecord(row)
	if err != nil {
		return record{}, httpx.Internal("upsert route", err)
	}
	return rec, nil
}

func (r *Repository) SetEnabled(ctx context.Context, id string, enabled bool, expectedVersion *int64) (*Route, error) {
	now := db.NowUTC()
	tx, err := r.pools.Writer.BeginTx(ctx, nil)
	if err != nil {
		return nil, httpx.Internal("begin tx", err)
	}
	defer tx.Rollback()

	var exists int
	var currentVer int64
	if err := tx.QueryRowContext(ctx, `
		WITH target AS (SELECT version FROM routes WHERE id = ?)
		SELECT (SELECT COUNT(1) FROM target), COALESCE((SELECT version FROM target LIMIT 1), 0)
	`, id).Scan(&exists, &currentVer); err != nil {
		return nil, httpx.Internal("check route version", err)
	}
	if exists == 0 {
		return nil, httpx.NotFound("route_not_found", fmt.Sprintf("route %q not found", id))
	}
	if expectedVersion != nil && currentVer != *expectedVersion {
		return nil, httpx.PreconditionFailed("version_mismatch",
			fmt.Sprintf("route %q version mismatch (expected %d, current %d)", id, *expectedVersion, currentVer))
	}

	row := tx.QueryRowContext(ctx, `
		UPDATE routes
		SET enabled = ?, version = version + 1, updated_at = ?
		WHERE id = ?
		RETURNING id, name, host, path, priority, strip_path, websocket,
		          max_compress_body_bytes, listener_ids_json, upstream_id,
		          extra_upstreams_json, ingress_ids_json, egress_ids_json,
		          enabled, version, created_at, updated_at
	`, boolToInt(enabled), now, id)
	rec, err := scanRecord(row)
	if err != nil {
		return nil, httpx.Internal("toggle route", err)
	}
	if err := tx.Commit(); err != nil {
		return nil, httpx.Internal("commit toggle route", err)
	}
	v := toView(rec)
	return &v, nil
}

func (r *Repository) Delete(ctx context.Context, id string) error {
	res, err := r.pools.Writer.ExecContext(ctx, `DELETE FROM routes WHERE id = ?`, id)
	if err != nil {
		return httpx.Internal("delete route", err)
	}
	n, _ := res.RowsAffected()
	if n == 0 {
		return httpx.NotFound("route_not_found", fmt.Sprintf("route %q not found", id))
	}
	return nil
}

type rowScanner interface {
	Scan(dest ...any) error
}

func scanRecord(s rowScanner) (record, error) {
	var rec record
	var stripInt, wsInt, enInt int
	err := s.Scan(
		&rec.ID, &rec.Name, &rec.Host, &rec.Path, &rec.Priority,
		&stripInt, &wsInt, &rec.MaxCompressBodyBytes,
		&rec.ListenerIDsJSON, &rec.UpstreamID, &rec.ExtraUpstreamsJSON,
		&rec.IngressIDsJSON, &rec.EgressIDsJSON,
		&enInt, &rec.Version, &rec.CreatedAt, &rec.UpdatedAt,
	)
	if err != nil {
		return record{}, err
	}
	rec.StripPath = stripInt == 1
	rec.WebSocket = wsInt == 1
	rec.Enabled = enInt == 1
	return rec, nil
}

func toView(rec record) Route {
	return Route{
		ID:                   rec.ID,
		Name:                 rec.Name,
		Host:                 rec.Host,
		Path:                 rec.Path,
		Priority:             rec.Priority,
		StripPath:            rec.StripPath,
		WebSocket:            rec.WebSocket,
		MaxCompressBodyBytes: rec.MaxCompressBodyBytes,
		ListenerIDs:          unmarshalStringSlice(rec.ListenerIDsJSON),
		UpstreamID:           rec.UpstreamID,
		ExtraUpstreams:       unmarshalStringSlice(rec.ExtraUpstreamsJSON),
		Ingress:              unmarshalStringSlice(rec.IngressIDsJSON),
		Egress:               unmarshalStringSlice(rec.EgressIDsJSON),
		Enabled:              rec.Enabled,
		Version:              rec.Version,
		CreatedAt:            rec.CreatedAt,
		UpdatedAt:            rec.UpdatedAt,
	}
}

func unmarshalStringSlice(raw string) []string {
	out := make([]string, 0)
	if raw != "" {
		_ = json.Unmarshal([]byte(raw), &out)
	}
	if out == nil {
		return []string{}
	}
	return out
}

func boolToInt(v bool) int {
	if v {
		return 1
	}
	return 0
}

package sync

import (
	"context"
	"database/sql"
	"encoding/json"
	"errors"
	"fmt"

	"github.com/phucle996/aurora-api-gateway/control-plane/internal/platform/db"
	"github.com/phucle996/aurora-api-gateway/control-plane/internal/platform/httpx"
)

type sslRow struct {
	ID          string
	Name        string
	SNIsJSON    string
	CertPEM     string
	KeyPEM      string
	MTLSEnabled bool
	ClientCAPEM string
	VerifyDepth uint32
}

type upstreamRow struct {
	ID            string
	Algorithm     string
	Keepalive     uint32
	ServersJSON   string
	OriginTLSJSON string
}

type etpRow struct {
	ID           string
	Kind         string
	Security     string
	PoolJSON     string
	TLSJSON      *string
	SettingsJSON string
}

type listenerRow struct {
	ID                  string
	Name                string
	Bind                string
	Port                uint16
	Protocol            string
	HTTP1               bool
	HTTP2               bool
	HTTP3               bool
	ProxyProtocol       bool
	DefaultSSLID        string
	ForwardTargetType   string
	UpstreamID          string
	DirectEndpoint      string
	ACLJSON             string
	ProxyTimeout        string
	ProxyConnectTimeout string
}

type pluginRow struct {
	ID         string
	Kind       string
	Phase      string
	ConfigJSON string
	ETPIDsJSON string
}

type routeRow struct {
	ID                   string
	Name                 string
	Host                 string
	Path                 string
	Priority             int32
	StripPath            bool
	WebSocket            bool
	MaxCompressBodyBytes uint32
	ListenerIDsJSON      string
	UpstreamID           string
	ExtraUpstreamsJSON   string
	IngressIDsJSON       string
	EgressIDsJSON        string
}

type snapshot struct {
	SSLs      []sslRow
	Upstreams []upstreamRow
	ETPs      []etpRow
	Listeners []listenerRow
	Plugins   []pluginRow
	Routes    []routeRow
	FullState *fullStateSnapshot
}

type Repository struct {
	pools *db.Pools
}

func NewRepository(pools *db.Pools) *Repository {
	return &Repository{pools: pools}
}

func (r *Repository) ReadSnapshot(ctx context.Context) (*snapshot, error) {
	tx, err := r.pools.Reader.BeginTx(ctx, &sql.TxOptions{ReadOnly: true})
	if err != nil {
		return nil, httpx.Internal("begin snapshot read tx", err)
	}
	defer tx.Rollback()

	snap := &snapshot{}

	if err := loadSSLs(ctx, tx, &snap.SSLs); err != nil {
		return nil, err
	}
	if err := loadUpstreams(ctx, tx, &snap.Upstreams); err != nil {
		return nil, err
	}
	if err := loadETPs(ctx, tx, &snap.ETPs); err != nil {
		return nil, err
	}
	if err := loadListeners(ctx, tx, &snap.Listeners); err != nil {
		return nil, err
	}
	if err := loadPlugins(ctx, tx, &snap.Plugins); err != nil {
		return nil, err
	}
	if err := loadRoutes(ctx, tx, &snap.Routes); err != nil {
		return nil, err
	}
	fullState, err := readFullStateTx(ctx, tx)
	if err != nil {
		return nil, httpx.Internal("read full state snapshot", err)
	}
	snap.FullState = fullState

	return snap, nil
}

func loadSSLs(ctx context.Context, tx *sql.Tx, dst *[]sslRow) error {
	rows, err := tx.QueryContext(ctx, `
		WITH active AS (
			SELECT id, name, snis_json, cert_pem, key_pem, mtls_enabled, client_ca_pem, verify_depth
			FROM ssls
			WHERE enabled = 1
			ORDER BY id ASC
		)
		SELECT id, name, snis_json, cert_pem, key_pem, mtls_enabled, client_ca_pem, verify_depth
		FROM active
	`)
	if err != nil {
		return httpx.Internal("snapshot ssls", err)
	}
	defer rows.Close()
	for rows.Next() {
		var item sslRow
		var mtls int
		if err := rows.Scan(&item.ID, &item.Name, &item.SNIsJSON, &item.CertPEM, &item.KeyPEM, &mtls, &item.ClientCAPEM, &item.VerifyDepth); err != nil {
			return httpx.Internal("scan snapshot ssl", err)
		}
		item.MTLSEnabled = mtls == 1
		*dst = append(*dst, item)
	}
	return rows.Err()
}

func loadUpstreams(ctx context.Context, tx *sql.Tx, dst *[]upstreamRow) error {
	rows, err := tx.QueryContext(ctx, `
		WITH active AS (
			SELECT id, algorithm, keepalive, servers_json, origin_tls_json
			FROM upstreams
			WHERE enabled = 1
			ORDER BY id ASC
		)
		SELECT id, algorithm, keepalive, servers_json, origin_tls_json
		FROM active
	`)
	if err != nil {
		return httpx.Internal("snapshot upstreams", err)
	}
	defer rows.Close()
	for rows.Next() {
		var item upstreamRow
		if err := rows.Scan(&item.ID, &item.Algorithm, &item.Keepalive, &item.ServersJSON, &item.OriginTLSJSON); err != nil {
			return httpx.Internal("scan snapshot upstream", err)
		}
		*dst = append(*dst, item)
	}
	return rows.Err()
}

func loadETPs(ctx context.Context, tx *sql.Tx, dst *[]etpRow) error {
	rows, err := tx.QueryContext(ctx, `
		WITH active AS (
			SELECT id, kind, security, pool_json, tls_json, settings_json
			FROM etps
			WHERE enabled = 1
			ORDER BY id ASC
		)
		SELECT id, kind, security, pool_json, tls_json, settings_json
		FROM active
	`)
	if err != nil {
		return httpx.Internal("snapshot etps", err)
	}
	defer rows.Close()
	for rows.Next() {
		var item etpRow
		var tlsNS sql.NullString
		if err := rows.Scan(&item.ID, &item.Kind, &item.Security, &item.PoolJSON, &tlsNS, &item.SettingsJSON); err != nil {
			return httpx.Internal("scan snapshot etp", err)
		}
		if tlsNS.Valid {
			v := tlsNS.String
			item.TLSJSON = &v
		}
		*dst = append(*dst, item)
	}
	return rows.Err()
}

func loadListeners(ctx context.Context, tx *sql.Tx, dst *[]listenerRow) error {
	rows, err := tx.QueryContext(ctx, `
		WITH active AS (
			SELECT id, name, bind, port, protocol, http1, http2, http3, proxy_protocol,
			       default_ssl_id, forward_target_type, upstream_id, direct_endpoint,
			       acl_json, proxy_timeout, proxy_connect_timeout
			FROM listeners
			WHERE enabled = 1
			ORDER BY port ASC, id ASC
		)
		SELECT id, name, bind, port, protocol, http1, http2, http3, proxy_protocol,
		       default_ssl_id, forward_target_type, upstream_id, direct_endpoint,
		       acl_json, proxy_timeout, proxy_connect_timeout
		FROM active
	`)
	if err != nil {
		return httpx.Internal("snapshot listeners", err)
	}
	defer rows.Close()
	for rows.Next() {
		var item listenerRow
		var h1, h2, h3, pp int
		if err := rows.Scan(
			&item.ID, &item.Name, &item.Bind, &item.Port, &item.Protocol,
			&h1, &h2, &h3, &pp, &item.DefaultSSLID, &item.ForwardTargetType,
			&item.UpstreamID, &item.DirectEndpoint, &item.ACLJSON,
			&item.ProxyTimeout, &item.ProxyConnectTimeout,
		); err != nil {
			return httpx.Internal("scan snapshot listener", err)
		}
		item.HTTP1 = h1 == 1
		item.HTTP2 = h2 == 1
		item.HTTP3 = h3 == 1
		item.ProxyProtocol = pp == 1
		*dst = append(*dst, item)
	}
	return rows.Err()
}

func loadPlugins(ctx context.Context, tx *sql.Tx, dst *[]pluginRow) error {
	rows, err := tx.QueryContext(ctx, `
		WITH active AS (
			SELECT id, kind, phase, config_json, etp_ids_json
			FROM plugins
			WHERE enabled = 1
			ORDER BY phase ASC, id ASC
		)
		SELECT id, kind, phase, config_json, etp_ids_json
		FROM active
	`)
	if err != nil {
		return httpx.Internal("snapshot plugins", err)
	}
	defer rows.Close()
	for rows.Next() {
		var item pluginRow
		if err := rows.Scan(&item.ID, &item.Kind, &item.Phase, &item.ConfigJSON, &item.ETPIDsJSON); err != nil {
			return httpx.Internal("scan snapshot plugin", err)
		}
		*dst = append(*dst, item)
	}
	return rows.Err()
}

func loadRoutes(ctx context.Context, tx *sql.Tx, dst *[]routeRow) error {
	rows, err := tx.QueryContext(ctx, `
		WITH active AS (
			SELECT id, name, host, path, priority, strip_path, websocket,
			       max_compress_body_bytes, listener_ids_json, upstream_id,
			       extra_upstreams_json, ingress_ids_json, egress_ids_json
			FROM routes
			WHERE enabled = 1
			ORDER BY host ASC, priority DESC, id ASC
		)
		SELECT id, name, host, path, priority, strip_path, websocket,
		       max_compress_body_bytes, listener_ids_json, upstream_id,
		       extra_upstreams_json, ingress_ids_json, egress_ids_json
		FROM active
	`)
	if err != nil {
		return httpx.Internal("snapshot routes", err)
	}
	defer rows.Close()
	for rows.Next() {
		var item routeRow
		var stripInt, wsInt int
		if err := rows.Scan(
			&item.ID, &item.Name, &item.Host, &item.Path, &item.Priority,
			&stripInt, &wsInt, &item.MaxCompressBodyBytes,
			&item.ListenerIDsJSON, &item.UpstreamID, &item.ExtraUpstreamsJSON,
			&item.IngressIDsJSON, &item.EgressIDsJSON,
		); err != nil {
			return httpx.Internal("scan snapshot route", err)
		}
		item.StripPath = stripInt == 1
		item.WebSocket = wsInt == 1
		*dst = append(*dst, item)
	}
	return rows.Err()
}

func (r *Repository) GetActiveRelease(ctx context.Context) (*Release, error) {
	row := r.pools.Reader.QueryRowContext(ctx, `
		WITH latest AS (
			SELECT id, generation, content_digest, digest, spec_json, summary, created_at
			FROM spec_releases
			ORDER BY generation DESC
			LIMIT 1
		)
		SELECT id, generation, content_digest, digest, spec_json, summary, created_at
		FROM latest
	`)
	var rel Release
	err := row.Scan(&rel.ID, &rel.Generation, &rel.ContentDigest, &rel.Digest, &rel.SpecJSON, &rel.Summary, &rel.CreatedAt)
	if errors.Is(err, sql.ErrNoRows) {
		return nil, nil
	}
	if err != nil {
		return nil, httpx.Internal("get active release", err)
	}
	return &rel, nil
}

func (r *Repository) PublishIfChanged(
	ctx context.Context,
	contentDigest string,
	summary string,
	snapshotJSON string,
	renderFinal func(generation uint64) (specJSON string, wireDigest string, err error),
) (*Release, bool, error) {
	tx, err := r.pools.Writer.BeginTx(ctx, nil)
	if err != nil {
		return nil, false, httpx.Internal("begin publish tx", err)
	}
	defer tx.Rollback()

	var active Release
	err = tx.QueryRowContext(ctx, `
		WITH latest AS (
			SELECT id, generation, content_digest, digest, spec_json, summary, created_at
			FROM spec_releases
			ORDER BY generation DESC
			LIMIT 1
		)
		SELECT id, generation, content_digest, digest, spec_json, summary, created_at
		FROM latest
	`).Scan(&active.ID, &active.Generation, &active.ContentDigest, &active.Digest, &active.SpecJSON, &active.Summary, &active.CreatedAt)
	if err != nil && !errors.Is(err, sql.ErrNoRows) {
		return nil, false, httpx.Internal("query latest release", err)
	}
	if err == nil && active.ContentDigest == contentDigest {
		return &active, false, nil
	}

	nextGen := uint64(1)
	if err == nil {
		nextGen = active.Generation + 1
	}

	specJSON, wireDigest, err := renderFinal(nextGen)
	if err != nil {
		return nil, false, err
	}

	now := db.NowUTC()
	var created Release
	if err := tx.QueryRowContext(ctx, `
		INSERT INTO spec_releases (generation, content_digest, digest, spec_json, summary, created_at, snapshot_json)
		VALUES (?, ?, ?, ?, ?, ?, ?)
		RETURNING id, generation, content_digest, digest, spec_json, summary, created_at
	`, nextGen, contentDigest, wireDigest, specJSON, summary, now, snapshotJSON).Scan(
		&created.ID, &created.Generation, &created.ContentDigest, &created.Digest,
		&created.SpecJSON, &created.Summary, &created.CreatedAt,
	); err != nil {
		return nil, false, httpx.Internal("insert spec release", err)
	}

	if _, err := tx.ExecContext(ctx, `
		WITH keep AS (
			SELECT id FROM spec_releases ORDER BY generation DESC LIMIT 50
		)
		DELETE FROM spec_releases WHERE id NOT IN (SELECT id FROM keep)
	`); err != nil {
		return nil, false, httpx.Internal("prune old spec releases", err)
	}

	if err := tx.Commit(); err != nil {
		return nil, false, httpx.Internal("commit spec release", err)
	}
	return &created, true, nil
}

func (r *Repository) ListReleases(ctx context.Context, limit int) ([]Release, error) {
	if limit <= 0 || limit > 50 {
		limit = 20
	}
	rows, err := r.pools.Reader.QueryContext(ctx, `
		WITH history AS (
			SELECT id, generation, content_digest, digest, summary, created_at
			FROM spec_releases
			ORDER BY generation DESC
			LIMIT ?
		)
		SELECT id, generation, content_digest, digest, summary, created_at
		FROM history
	`, limit)
	if err != nil {
		return nil, httpx.Internal("list spec releases", err)
	}
	defer rows.Close()

	out := make([]Release, 0)
	for rows.Next() {
		var rel Release
		if err := rows.Scan(&rel.ID, &rel.Generation, &rel.ContentDigest, &rel.Digest, &rel.Summary, &rel.CreatedAt); err != nil {
			return nil, httpx.Internal("scan spec release", err)
		}
		out = append(out, rel)
	}
	return out, rows.Err()
}

func (r *Repository) GetReleaseByGeneration(ctx context.Context, gen uint64) (*Release, error) {
	row := r.pools.Reader.QueryRowContext(ctx, `
		WITH target AS (
			SELECT id, generation, content_digest, digest, spec_json, summary, created_at
			FROM spec_releases
			WHERE generation = ?
		)
		SELECT id, generation, content_digest, digest, spec_json, summary, created_at
		FROM target
	`, gen)
	var rel Release
	err := row.Scan(&rel.ID, &rel.Generation, &rel.ContentDigest, &rel.Digest, &rel.SpecJSON, &rel.Summary, &rel.CreatedAt)
	if errors.Is(err, sql.ErrNoRows) {
		return nil, httpx.NotFound("release_not_found", fmt.Sprintf("spec release generation %d not found", gen))
	}
	if err != nil {
		return nil, httpx.Internal("get release by generation", err)
	}
	return &rel, nil
}

func (r *Repository) RestoreGeneration(ctx context.Context, gen uint64) error {
	tx, err := r.pools.Writer.BeginTx(ctx, nil)
	if err != nil {
		return httpx.Internal("begin rollback tx", err)
	}
	defer tx.Rollback()

	var snapJSON string
	err = tx.QueryRowContext(ctx, `
		WITH target AS (
			SELECT snapshot_json FROM spec_releases WHERE generation = ?
		)
		SELECT snapshot_json FROM target
	`, gen).Scan(&snapJSON)
	if errors.Is(err, sql.ErrNoRows) {
		return httpx.NotFound("release_not_found", fmt.Sprintf("spec release generation %d not found", gen))
	}
	if err != nil {
		return httpx.Internal("query release snapshot", err)
	}
	if snapJSON == "" {
		return httpx.Conflict("snapshot_unavailable", fmt.Sprintf("release generation %d has no restorable state snapshot", gen), nil)
	}

	var st fullStateSnapshot
	if err := json.Unmarshal([]byte(snapJSON), &st); err != nil {
		return httpx.Internal("decode release snapshot", err)
	}
	if err := restoreFullStateTx(ctx, tx, &st); err != nil {
		return httpx.Internal("restore database state", err)
	}
	if err := tx.Commit(); err != nil {
		return httpx.Internal("commit rollback", err)
	}
	return nil
}

func (r *Repository) RecordReport(ctx context.Context, req ReportRequest) error {
	now := db.NowUTC()
	tx, err := r.pools.Writer.BeginTx(ctx, nil)
	if err != nil {
		return httpx.Internal("begin report tx", err)
	}
	defer tx.Rollback()

	if _, err := tx.ExecContext(ctx, `
		INSERT INTO spec_reports (release_id, hash, status, message, reported_at)
		VALUES (?, ?, ?, ?, ?)
	`, req.ReleaseID, req.Hash, req.Status, req.Message, now); err != nil {
		return httpx.Internal("insert spec report", err)
	}

	if _, err := tx.ExecContext(ctx, `
		WITH keep AS (
			SELECT id FROM spec_reports ORDER BY id DESC LIMIT 500
		)
		DELETE FROM spec_reports WHERE id NOT IN (SELECT id FROM keep)
	`); err != nil {
		return httpx.Internal("prune spec reports", err)
	}

	if err := tx.Commit(); err != nil {
		return httpx.Internal("commit spec report", err)
	}
	return nil
}

func (r *Repository) ListRecentReports(ctx context.Context, limit int) ([]ReportRecord, error) {
	if limit <= 0 || limit > 100 {
		limit = 20
	}
	rows, err := r.pools.Reader.QueryContext(ctx, `
		WITH recent AS (
			SELECT id, release_id, hash, status, message, reported_at
			FROM spec_reports
			ORDER BY id DESC
			LIMIT ?
		)
		SELECT id, release_id, hash, status, message, reported_at
		FROM recent
	`, limit)
	if err != nil {
		return nil, httpx.Internal("list spec reports", err)
	}
	defer rows.Close()

	out := make([]ReportRecord, 0)
	for rows.Next() {
		var rec ReportRecord
		if err := rows.Scan(&rec.ID, &rec.ReleaseID, &rec.Hash, &rec.Status, &rec.Message, &rec.ReportedAt); err != nil {
			return nil, fmt.Errorf("scan report: %w", err)
		}
		out = append(out, rec)
	}
	return out, rows.Err()
}

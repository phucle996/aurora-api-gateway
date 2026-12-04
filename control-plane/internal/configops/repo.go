package configops

import (
	"context"
	"database/sql"
	"encoding/json"
	"fmt"
	"slices"
	"strings"

	"github.com/phucle996/aurora-api-gateway/control-plane/internal/etp"
	"github.com/phucle996/aurora-api-gateway/control-plane/internal/listener"
	"github.com/phucle996/aurora-api-gateway/control-plane/internal/platform/db"
	"github.com/phucle996/aurora-api-gateway/control-plane/internal/platform/httpx"
	"github.com/phucle996/aurora-api-gateway/control-plane/internal/plugin"
	"github.com/phucle996/aurora-api-gateway/control-plane/internal/route"
	"github.com/phucle996/aurora-api-gateway/control-plane/internal/ssl"
	"github.com/phucle996/aurora-api-gateway/control-plane/internal/upstream"
)

type Repository struct {
	pools *db.Pools
}

func NewRepository(pools *db.Pools) *Repository {
	return &Repository{pools: pools}
}

func (r *Repository) Export(ctx context.Context, includeSecrets bool) (*ExportDocument, error) {
	tx, err := r.pools.Reader.BeginTx(ctx, &sql.TxOptions{ReadOnly: true})
	if err != nil {
		return nil, httpx.Internal("begin export tx", err)
	}
	defer tx.Rollback()

	doc := &ExportDocument{
		FormatVersion: ExportFormatVersion,
		ExportedAt:    db.NowUTC(),
		SSLs:          make([]ssl.UpsertRequest, 0),
		Upstreams:     make([]upstream.UpsertRequest, 0),
		ETPs:          make([]etp.UpsertRequest, 0),
		Listeners:     make([]listener.UpsertRequest, 0),
		Plugins:       make([]plugin.UpsertRequest, 0),
		Routes:        make([]route.UpsertRequest, 0),
	}

	if err := exportSSLs(ctx, tx, includeSecrets, &doc.SSLs); err != nil {
		return nil, err
	}
	if err := exportUpstreams(ctx, tx, includeSecrets, &doc.Upstreams); err != nil {
		return nil, err
	}
	if err := exportETPs(ctx, tx, includeSecrets, &doc.ETPs); err != nil {
		return nil, err
	}
	if err := exportListeners(ctx, tx, &doc.Listeners); err != nil {
		return nil, err
	}
	if err := exportPlugins(ctx, tx, &doc.Plugins); err != nil {
		return nil, err
	}
	if err := exportRoutes(ctx, tx, &doc.Routes); err != nil {
		return nil, err
	}

	return doc, nil
}

func (r *Repository) Apply(ctx context.Context, mode string, req ApplyRequest) (AppliedCounts, error) {
	if err := checkUniqueIDs("ssls", len(req.SSLs), func(i int) string { return req.SSLs[i].ID }); err != nil {
		return AppliedCounts{}, err
	}
	if err := checkUniqueIDs("upstreams", len(req.Upstreams), func(i int) string { return req.Upstreams[i].ID }); err != nil {
		return AppliedCounts{}, err
	}
	if err := checkUniqueIDs("etps", len(req.ETPs), func(i int) string { return req.ETPs[i].ID }); err != nil {
		return AppliedCounts{}, err
	}
	if err := checkUniqueIDs("listeners", len(req.Listeners), func(i int) string { return req.Listeners[i].ID }); err != nil {
		return AppliedCounts{}, err
	}
	if err := checkUniqueIDs("plugins", len(req.Plugins), func(i int) string { return req.Plugins[i].ID }); err != nil {
		return AppliedCounts{}, err
	}
	if err := checkUniqueIDs("routes", len(req.Routes), func(i int) string { return req.Routes[i].ID }); err != nil {
		return AppliedCounts{}, err
	}

	tx, err := r.pools.Writer.BeginTx(ctx, nil)
	if err != nil {
		return AppliedCounts{}, httpx.Internal("begin apply tx", err)
	}
	defer tx.Rollback()

	if mode == "replace" {
		for _, tbl := range []string{"routes", "plugins", "listeners", "etps", "upstreams", "ssls"} {
			if _, err := tx.ExecContext(ctx, "DELETE FROM "+tbl); err != nil {
				return AppliedCounts{}, httpx.Internal("clear table "+tbl, err)
			}
		}
	}

	for _, item := range req.SSLs {
		if err := ssl.ApplyTx(ctx, tx, item); err != nil {
			return AppliedCounts{}, err
		}
	}
	for _, item := range req.Upstreams {
		if err := upstream.ApplyTx(ctx, tx, item); err != nil {
			return AppliedCounts{}, err
		}
	}
	for _, item := range req.ETPs {
		if err := etp.ApplyTx(ctx, tx, item); err != nil {
			return AppliedCounts{}, err
		}
	}
	for _, item := range req.Listeners {
		if err := listener.ApplyTx(ctx, tx, item); err != nil {
			return AppliedCounts{}, err
		}
	}

	type pluginETPCheck struct {
		pluginID     string
		pluginKind   string
		etpIDs       []string
		allowedKinds []string
	}
	pluginChecks := make([]pluginETPCheck, 0, len(req.Plugins))
	for _, item := range req.Plugins {
		etpIDs, allowedKinds, err := plugin.ApplyTx(ctx, tx, item)
		if err != nil {
			return AppliedCounts{}, err
		}
		if len(etpIDs) > 0 && len(allowedKinds) > 0 {
			pluginChecks = append(pluginChecks, pluginETPCheck{
				pluginID:     strings.TrimSpace(item.ID),
				pluginKind:   strings.TrimSpace(item.Kind),
				etpIDs:       etpIDs,
				allowedKinds: allowedKinds,
			})
		}
	}
	for _, item := range req.Routes {
		if err := route.ApplyTx(ctx, tx, item); err != nil {
			return AppliedCounts{}, err
		}
	}

	if err := verifyIntegrityTx(ctx, tx); err != nil {
		return AppliedCounts{}, err
	}

	if len(pluginChecks) > 0 {
		etpKinds, err := readETPKindMapTx(ctx, tx)
		if err != nil {
			return AppliedCounts{}, err
		}
		for _, chk := range pluginChecks {
			for _, eid := range chk.etpIDs {
				kind, ok := etpKinds[eid]
				if !ok {
					return AppliedCounts{}, httpx.Validation("unknown_etp",
						fmt.Sprintf("plugin %q references missing etp %q", chk.pluginID, eid))
				}
				if !slices.Contains(chk.allowedKinds, kind) {
					return AppliedCounts{}, httpx.Validation("incompatible_etp_kind",
						fmt.Sprintf("plugin %q (kind %q) cannot bind ETP %q of kind %q", chk.pluginID, chk.pluginKind, eid, kind))
				}
			}
		}
	}

	if err := tx.Commit(); err != nil {
		return AppliedCounts{}, httpx.Internal("commit config apply", err)
	}

	return AppliedCounts{
		SSLs:      len(req.SSLs),
		Upstreams: len(req.Upstreams),
		ETPs:      len(req.ETPs),
		Listeners: len(req.Listeners),
		Plugins:   len(req.Plugins),
		Routes:    len(req.Routes),
	}, nil
}

func verifyIntegrityTx(ctx context.Context, tx *sql.Tx) error {
	var (
		portConflictsJSON   string
		badLisSSLJSON       string
		badLisUpstreamJSON  string
		badPluginETPJSON    string
		badRouteUpJSON      string
		badRouteLisJSON     string
		badRouteIngressJSON string
		badRouteEgressJSON  string
	)
	err := tx.QueryRowContext(ctx, `
		WITH port_conflicts AS (
			SELECT a.id || '<>' || b.id || ':' || a.port AS detail
			FROM listeners a
			JOIN listeners b ON a.id < b.id AND a.port = b.port
			WHERE a.protocol = b.protocol
			   OR (a.protocol IN ('http', 'https') AND b.protocol = 'tcp')
			   OR (a.protocol = 'tcp' AND b.protocol IN ('http', 'https'))
			ORDER BY detail ASC
		),
		bad_lis_ssl AS (
			SELECT l.id || '->' || l.default_ssl_id AS detail
			FROM listeners l
			LEFT JOIN ssls s ON s.id = l.default_ssl_id
			WHERE l.default_ssl_id <> '' AND s.id IS NULL
			ORDER BY l.id ASC
		),
		bad_lis_upstream AS (
			SELECT l.id || '->' || l.upstream_id AS detail
			FROM listeners l
			LEFT JOIN upstreams u ON u.id = l.upstream_id
			WHERE l.forward_target_type = 'upstream' AND u.id IS NULL
			ORDER BY l.id ASC
		),
		bad_plugin_etp AS (
			SELECT p.id || '->' || j.value AS detail
			FROM plugins p
			JOIN json_each(p.etp_ids_json) j
			LEFT JOIN etps e ON e.id = j.value
			WHERE e.id IS NULL
			ORDER BY p.id ASC, j.value ASC
		),
		route_upstreams AS (
			SELECT id AS route_id, upstream_id AS up_id FROM routes WHERE upstream_id <> ''
			UNION
			SELECT r.id AS route_id, j.value AS up_id
			FROM routes r
			JOIN json_each(r.extra_upstreams_json) j
		),
		bad_route_up AS (
			SELECT ru.route_id || '->' || ru.up_id AS detail
			FROM route_upstreams ru
			LEFT JOIN upstreams u ON u.id = ru.up_id
			WHERE u.id IS NULL
			ORDER BY ru.route_id ASC, ru.up_id ASC
		),
		bad_route_lis AS (
			SELECT r.id || '->' || j.value AS detail
			FROM routes r
			JOIN json_each(r.listener_ids_json) j
			LEFT JOIN listeners l ON l.id = j.value
			WHERE l.id IS NULL OR l.protocol NOT IN ('http', 'https')
			ORDER BY r.id ASC, j.value ASC
		),
		bad_route_ingress AS (
			SELECT r.id || '->' || j.value AS detail
			FROM routes r
			JOIN json_each(r.ingress_ids_json) j
			LEFT JOIN plugins p ON p.id = j.value
			WHERE p.id IS NULL OR p.phase <> 'ingress'
			ORDER BY r.id ASC, j.value ASC
		),
		bad_route_egress AS (
			SELECT r.id || '->' || j.value AS detail
			FROM routes r
			JOIN json_each(r.egress_ids_json) j
			LEFT JOIN plugins p ON p.id = j.value
			WHERE p.id IS NULL OR p.phase <> 'egress'
			ORDER BY r.id ASC, j.value ASC
		)
		SELECT COALESCE((SELECT json_group_array(detail) FROM port_conflicts), '[]'),
		       COALESCE((SELECT json_group_array(detail) FROM bad_lis_ssl), '[]'),
		       COALESCE((SELECT json_group_array(detail) FROM bad_lis_upstream), '[]'),
		       COALESCE((SELECT json_group_array(detail) FROM bad_plugin_etp), '[]'),
		       COALESCE((SELECT json_group_array(detail) FROM bad_route_up), '[]'),
		       COALESCE((SELECT json_group_array(detail) FROM bad_route_lis), '[]'),
		       COALESCE((SELECT json_group_array(detail) FROM bad_route_ingress), '[]'),
		       COALESCE((SELECT json_group_array(detail) FROM bad_route_egress), '[]')
	`).Scan(
		&portConflictsJSON, &badLisSSLJSON, &badLisUpstreamJSON, &badPluginETPJSON,
		&badRouteUpJSON, &badRouteLisJSON, &badRouteIngressJSON, &badRouteEgressJSON,
	)
	if err != nil {
		return httpx.Internal("verify config integrity", err)
	}

	checks := []struct {
		raw  string
		code string
		msg  string
		kind string
	}{
		{portConflictsJSON, "listener_port_conflict", "listener port/protocol conflict(s)", "conflict"},
		{badLisSSLJSON, "unknown_default_ssl", "listener references missing default_ssl_id", "validation"},
		{badLisUpstreamJSON, "unknown_upstream", "L4 listener references missing upstream_id", "validation"},
		{badPluginETPJSON, "unknown_etp", "plugin references missing etp", "validation"},
		{badRouteUpJSON, "unknown_upstream", "route references missing upstream", "validation"},
		{badRouteLisJSON, "invalid_listener", "route references missing or non-L7 listener", "validation"},
		{badRouteIngressJSON, "invalid_ingress_plugin", "route references missing or non-ingress plugin", "validation"},
		{badRouteEgressJSON, "invalid_egress_plugin", "route references missing or non-egress plugin", "validation"},
	}

	for _, c := range checks {
		var items []string
		_ = json.Unmarshal([]byte(c.raw), &items)
		if len(items) == 0 {
			continue
		}
		if c.kind == "conflict" {
			return httpx.Conflict(c.code, fmt.Sprintf("%s: %v", c.msg, items), map[string]any{"conflicts": items})
		}
		return httpx.Validation(c.code, fmt.Sprintf("%s: %v", c.msg, items))
	}
	return nil
}

func readETPKindMapTx(ctx context.Context, tx *sql.Tx) (map[string]string, error) {
	rows, err := tx.QueryContext(ctx, `SELECT id, kind FROM etps`)
	if err != nil {
		return nil, httpx.Internal("read etp kinds", err)
	}
	defer rows.Close()

	out := make(map[string]string)
	for rows.Next() {
		var id, kind string
		if err := rows.Scan(&id, &kind); err != nil {
			return nil, httpx.Internal("scan etp kind", err)
		}
		out[id] = kind
	}
	return out, rows.Err()
}

func checkUniqueIDs(section string, n int, getID func(int) string) error {
	seen := make(map[string]struct{}, n)
	for i := 0; i < n; i++ {
		id := strings.TrimSpace(getID(i))
		if id == "" {
			return httpx.Validation("missing_id", fmt.Sprintf("%s[%d].id is required in declarative apply", section, i))
		}
		if _, dup := seen[id]; dup {
			return httpx.Validation("duplicate_id", fmt.Sprintf("%s contains duplicate id %q", section, id))
		}
		seen[id] = struct{}{}
	}
	return nil
}

func exportSSLs(ctx context.Context, tx *sql.Tx, includeSecrets bool, dst *[]ssl.UpsertRequest) error {
	rows, err := tx.QueryContext(ctx, `
		SELECT id, name, snis_json, cert_pem, key_pem, mtls_enabled, client_ca_pem, verify_depth, enabled
		FROM ssls ORDER BY id ASC
	`)
	if err != nil {
		return httpx.Internal("export ssls", err)
	}
	defer rows.Close()

	for rows.Next() {
		var item ssl.UpsertRequest
		var snisJSON string
		var mtlsInt, enInt int
		if err := rows.Scan(&item.ID, &item.Name, &snisJSON, &item.CertPEM, &item.KeyPEM,
			&mtlsInt, &item.ClientCAPEM, &item.VerifyDepth, &enInt); err != nil {
			return httpx.Internal("scan export ssl", err)
		}
		_ = json.Unmarshal([]byte(snisJSON), &item.SNIs)
		item.MTLSEnabled = mtlsInt == 1
		if !includeSecrets {
			item.KeyPEM = ""
		}
		en := enInt == 1
		item.Enabled = &en
		*dst = append(*dst, item)
	}
	return rows.Err()
}

func exportUpstreams(ctx context.Context, tx *sql.Tx, includeSecrets bool, dst *[]upstream.UpsertRequest) error {
	rows, err := tx.QueryContext(ctx, `
		SELECT id, name, algorithm, keepalive, servers_json, origin_tls_json, enabled
		FROM upstreams ORDER BY id ASC
	`)
	if err != nil {
		return httpx.Internal("export upstreams", err)
	}
	defer rows.Close()

	for rows.Next() {
		var item upstream.UpsertRequest
		var keepalive, enInt int
		var serversJSON, otlsJSON string
		if err := rows.Scan(&item.ID, &item.Name, &item.Algorithm, &keepalive,
			&serversJSON, &otlsJSON, &enInt); err != nil {
			return httpx.Internal("scan export upstream", err)
		}
		k := keepalive
		item.Keepalive = &k
		_ = json.Unmarshal([]byte(serversJSON), &item.Servers)
		if otlsJSON != "" && otlsJSON != "{}" {
			var otls upstream.OriginTLS
			if err := json.Unmarshal([]byte(otlsJSON), &otls); err == nil && otls.Enabled {
				if !includeSecrets {
					otls.ClientKey = ""
				}
				item.OriginTLS = &otls
			}
		}
		en := enInt == 1
		item.Enabled = &en
		*dst = append(*dst, item)
	}
	return rows.Err()
}

func exportETPs(ctx context.Context, tx *sql.Tx, includeSecrets bool, dst *[]etp.UpsertRequest) error {
	rows, err := tx.QueryContext(ctx, `
		SELECT id, kind, security, pool_json, tls_json, settings_json, enabled
		FROM etps ORDER BY id ASC
	`)
	if err != nil {
		return httpx.Internal("export etps", err)
	}
	defer rows.Close()

	for rows.Next() {
		var item etp.UpsertRequest
		var poolJSON, settingsJSON string
		var tlsNS sql.NullString
		var enInt int
		if err := rows.Scan(&item.ID, &item.Kind, &item.Security, &poolJSON, &tlsNS, &settingsJSON, &enInt); err != nil {
			return httpx.Internal("scan export etp", err)
		}
		var pool etp.PoolSettings
		_ = json.Unmarshal([]byte(poolJSON), &pool)
		item.Pool = &pool
		if tlsNS.Valid && tlsNS.String != "" {
			var t etp.TLSConfig
			if err := json.Unmarshal([]byte(tlsNS.String), &t); err == nil {
				if !includeSecrets {
					t.ClientKeyPEM = nil
				}
				item.TLS = &t
			}
		}
		item.Settings = map[string]any{}
		_ = json.Unmarshal([]byte(settingsJSON), &item.Settings)
		en := enInt == 1
		item.Enabled = &en
		*dst = append(*dst, item)
	}
	return rows.Err()
}

func exportListeners(ctx context.Context, tx *sql.Tx, dst *[]listener.UpsertRequest) error {
	rows, err := tx.QueryContext(ctx, `
		SELECT id, name, bind, port, protocol, http1, http2, http3, proxy_protocol,
		       default_ssl_id, forward_target_type, upstream_id, direct_endpoint,
		       acl_json, proxy_timeout, proxy_connect_timeout, enabled
		FROM listeners ORDER BY id ASC
	`)
	if err != nil {
		return httpx.Internal("export listeners", err)
	}
	defer rows.Close()

	for rows.Next() {
		var item listener.UpsertRequest
		var h1Int, h2Int, h3Int, ppInt, enInt int
		var aclJSON string
		if err := rows.Scan(&item.ID, &item.Name, &item.Bind, &item.Port, &item.Protocol,
			&h1Int, &h2Int, &h3Int, &ppInt, &item.DefaultSSLID, &item.ForwardTargetType,
			&item.UpstreamID, &item.DirectEndpoint, &aclJSON,
			&item.ProxyTimeout, &item.ProxyConnectTimeout, &enInt); err != nil {
			return httpx.Internal("scan export listener", err)
		}
		if item.Protocol == "http" || item.Protocol == "https" {
			h1 := h1Int == 1
			h2 := h2Int == 1
			h3 := h3Int == 1
			item.HTTP1 = &h1
			item.HTTP2 = &h2
			item.HTTP3 = &h3
		}
		item.ProxyProtocol = ppInt == 1
		if aclJSON != "" && aclJSON != "[]" {
			_ = json.Unmarshal([]byte(aclJSON), &item.ACL)
		}
		en := enInt == 1
		item.Enabled = &en
		*dst = append(*dst, item)
	}
	return rows.Err()
}

func exportPlugins(ctx context.Context, tx *sql.Tx, dst *[]plugin.UpsertRequest) error {
	rows, err := tx.QueryContext(ctx, `
		SELECT id, kind, config_json, enabled
		FROM plugins ORDER BY phase ASC, id ASC
	`)
	if err != nil {
		return httpx.Internal("export plugins", err)
	}
	defer rows.Close()

	for rows.Next() {
		var item plugin.UpsertRequest
		var cfgJSON string
		var enInt int
		if err := rows.Scan(&item.ID, &item.Kind, &cfgJSON, &enInt); err != nil {
			return httpx.Internal("scan export plugin", err)
		}
		item.Config = map[string]any{}
		_ = json.Unmarshal([]byte(cfgJSON), &item.Config)
		en := enInt == 1
		item.Enabled = &en
		*dst = append(*dst, item)
	}
	return rows.Err()
}

func exportRoutes(ctx context.Context, tx *sql.Tx, dst *[]route.UpsertRequest) error {
	rows, err := tx.QueryContext(ctx, `
		SELECT id, name, host, path, priority, strip_path, websocket,
		       max_compress_body_bytes, listener_ids_json, upstream_id,
		       extra_upstreams_json, ingress_ids_json, egress_ids_json, enabled
		FROM routes ORDER BY host ASC, priority DESC, id ASC
	`)
	if err != nil {
		return httpx.Internal("export routes", err)
	}
	defer rows.Close()

	for rows.Next() {
		var item route.UpsertRequest
		var stripInt, wsInt, enInt int
		var lisJSON, extraJSON, inJSON, egJSON string
		if err := rows.Scan(&item.ID, &item.Name, &item.Host, &item.Path, &item.Priority,
			&stripInt, &wsInt, &item.MaxCompressBodyBytes, &lisJSON, &item.UpstreamID,
			&extraJSON, &inJSON, &egJSON, &enInt); err != nil {
			return httpx.Internal("scan export route", err)
		}
		item.StripPath = stripInt == 1
		item.WebSocket = wsInt == 1
		_ = json.Unmarshal([]byte(lisJSON), &item.ListenerIDs)
		_ = json.Unmarshal([]byte(extraJSON), &item.ExtraUpstreams)
		_ = json.Unmarshal([]byte(inJSON), &item.Ingress)
		_ = json.Unmarshal([]byte(egJSON), &item.Egress)
		en := enInt == 1
		item.Enabled = &en
		*dst = append(*dst, item)
	}
	return rows.Err()
}

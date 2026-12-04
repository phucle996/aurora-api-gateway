package sync

import (
	"context"
	"database/sql"
	"fmt"
)

type fullSSLRow struct {
	ID          string `json:"id"`
	Name        string `json:"name"`
	SNIsJSON    string `json:"snis_json"`
	CertPEM     string `json:"cert_pem"`
	KeyPEM      string `json:"key_pem"`
	MTLSEnabled int    `json:"mtls_enabled"`
	ClientCAPEM string `json:"client_ca_pem"`
	VerifyDepth int    `json:"verify_depth"`
	Enabled     int    `json:"enabled"`
	Version     int64  `json:"version"`
	CreatedAt   string `json:"created_at"`
	UpdatedAt   string `json:"updated_at"`
}

type fullUpstreamRow struct {
	ID            string `json:"id"`
	Name          string `json:"name"`
	Algorithm     string `json:"algorithm"`
	Keepalive     int    `json:"keepalive"`
	ServersJSON   string `json:"servers_json"`
	OriginTLSJSON string `json:"origin_tls_json"`
	Enabled       int    `json:"enabled"`
	Version       int64  `json:"version"`
	CreatedAt     string `json:"created_at"`
	UpdatedAt     string `json:"updated_at"`
}

type fullETPRow struct {
	ID           string  `json:"id"`
	Kind         string  `json:"kind"`
	Security     string  `json:"security"`
	PoolJSON     string  `json:"pool_json"`
	TLSJSON      *string `json:"tls_json,omitempty"`
	SettingsJSON string  `json:"settings_json"`
	Enabled      int     `json:"enabled"`
	Version      int64   `json:"version"`
	CreatedAt    string  `json:"created_at"`
	UpdatedAt    string  `json:"updated_at"`
}

type fullListenerRow struct {
	ID                  string `json:"id"`
	Name                string `json:"name"`
	Bind                string `json:"bind"`
	Port                int    `json:"port"`
	Protocol            string `json:"protocol"`
	HTTP1               int    `json:"http1"`
	HTTP2               int    `json:"http2"`
	HTTP3               int    `json:"http3"`
	ProxyProtocol       int    `json:"proxy_protocol"`
	DefaultSSLID        string `json:"default_ssl_id"`
	ForwardTargetType   string `json:"forward_target_type"`
	UpstreamID          string `json:"upstream_id"`
	DirectEndpoint      string `json:"direct_endpoint"`
	ACLJSON             string `json:"acl_json"`
	ProxyTimeout        string `json:"proxy_timeout"`
	ProxyConnectTimeout string `json:"proxy_connect_timeout"`
	Enabled             int    `json:"enabled"`
	Version             int64  `json:"version"`
	CreatedAt           string `json:"created_at"`
	UpdatedAt           string `json:"updated_at"`
}

type fullPluginRow struct {
	ID         string `json:"id"`
	Kind       string `json:"kind"`
	Phase      string `json:"phase"`
	ConfigJSON string `json:"config_json"`
	ETPIDsJSON string `json:"etp_ids_json"`
	Enabled    int    `json:"enabled"`
	Version    int64  `json:"version"`
	CreatedAt  string `json:"created_at"`
	UpdatedAt  string `json:"updated_at"`
}

type fullRouteRow struct {
	ID                   string `json:"id"`
	Name                 string `json:"name"`
	Host                 string `json:"host"`
	Path                 string `json:"path"`
	Priority             int    `json:"priority"`
	StripPath            int    `json:"strip_path"`
	WebSocket            int    `json:"websocket"`
	MaxCompressBodyBytes int    `json:"max_compress_body_bytes"`
	ListenerIDsJSON      string `json:"listener_ids_json"`
	UpstreamID           string `json:"upstream_id"`
	ExtraUpstreamsJSON   string `json:"extra_upstreams_json"`
	IngressIDsJSON       string `json:"ingress_ids_json"`
	EgressIDsJSON        string `json:"egress_ids_json"`
	Enabled              int    `json:"enabled"`
	Version              int64  `json:"version"`
	CreatedAt            string `json:"created_at"`
	UpdatedAt            string `json:"updated_at"`
}

type fullStateSnapshot struct {
	SSLs      []fullSSLRow      `json:"ssls"`
	Upstreams []fullUpstreamRow `json:"upstreams"`
	ETPs      []fullETPRow      `json:"etps"`
	Listeners []fullListenerRow `json:"listeners"`
	Plugins   []fullPluginRow   `json:"plugins"`
	Routes    []fullRouteRow    `json:"routes"`
}

func readFullStateTx(ctx context.Context, tx *sql.Tx) (*fullStateSnapshot, error) {
	st := &fullStateSnapshot{}

	if rows, err := tx.QueryContext(ctx, `
		SELECT id, name, snis_json, cert_pem, key_pem, mtls_enabled, client_ca_pem,
		       verify_depth, enabled, version, created_at, updated_at
		FROM ssls ORDER BY id ASC`); err != nil {
		return nil, fmt.Errorf("read full ssls: %w", err)
	} else {
		defer rows.Close()
		for rows.Next() {
			var r fullSSLRow
			if err := rows.Scan(&r.ID, &r.Name, &r.SNIsJSON, &r.CertPEM, &r.KeyPEM, &r.MTLSEnabled,
				&r.ClientCAPEM, &r.VerifyDepth, &r.Enabled, &r.Version, &r.CreatedAt, &r.UpdatedAt); err != nil {
				return nil, err
			}
			st.SSLs = append(st.SSLs, r)
		}
		if err := rows.Err(); err != nil {
			return nil, err
		}
	}

	if rows, err := tx.QueryContext(ctx, `
		SELECT id, name, algorithm, keepalive, servers_json, origin_tls_json,
		       enabled, version, created_at, updated_at
		FROM upstreams ORDER BY id ASC`); err != nil {
		return nil, fmt.Errorf("read full upstreams: %w", err)
	} else {
		defer rows.Close()
		for rows.Next() {
			var r fullUpstreamRow
			if err := rows.Scan(&r.ID, &r.Name, &r.Algorithm, &r.Keepalive, &r.ServersJSON,
				&r.OriginTLSJSON, &r.Enabled, &r.Version, &r.CreatedAt, &r.UpdatedAt); err != nil {
				return nil, err
			}
			st.Upstreams = append(st.Upstreams, r)
		}
		if err := rows.Err(); err != nil {
			return nil, err
		}
	}

	if rows, err := tx.QueryContext(ctx, `
		SELECT id, kind, security, pool_json, tls_json, settings_json,
		       enabled, version, created_at, updated_at
		FROM etps ORDER BY id ASC`); err != nil {
		return nil, fmt.Errorf("read full etps: %w", err)
	} else {
		defer rows.Close()
		for rows.Next() {
			var r fullETPRow
			var tlsNS sql.NullString
			if err := rows.Scan(&r.ID, &r.Kind, &r.Security, &r.PoolJSON, &tlsNS,
				&r.SettingsJSON, &r.Enabled, &r.Version, &r.CreatedAt, &r.UpdatedAt); err != nil {
				return nil, err
			}
			if tlsNS.Valid {
				v := tlsNS.String
				r.TLSJSON = &v
			}
			st.ETPs = append(st.ETPs, r)
		}
		if err := rows.Err(); err != nil {
			return nil, err
		}
	}

	if rows, err := tx.QueryContext(ctx, `
		SELECT id, name, bind, port, protocol, http1, http2, http3, proxy_protocol,
		       default_ssl_id, forward_target_type, upstream_id, direct_endpoint,
		       acl_json, proxy_timeout, proxy_connect_timeout,
		       enabled, version, created_at, updated_at
		FROM listeners ORDER BY id ASC`); err != nil {
		return nil, fmt.Errorf("read full listeners: %w", err)
	} else {
		defer rows.Close()
		for rows.Next() {
			var r fullListenerRow
			if err := rows.Scan(&r.ID, &r.Name, &r.Bind, &r.Port, &r.Protocol, &r.HTTP1, &r.HTTP2, &r.HTTP3,
				&r.ProxyProtocol, &r.DefaultSSLID, &r.ForwardTargetType, &r.UpstreamID,
				&r.DirectEndpoint, &r.ACLJSON, &r.ProxyTimeout, &r.ProxyConnectTimeout,
				&r.Enabled, &r.Version, &r.CreatedAt, &r.UpdatedAt); err != nil {
				return nil, err
			}
			st.Listeners = append(st.Listeners, r)
		}
		if err := rows.Err(); err != nil {
			return nil, err
		}
	}

	if rows, err := tx.QueryContext(ctx, `
		SELECT id, kind, phase, config_json, etp_ids_json,
		       enabled, version, created_at, updated_at
		FROM plugins ORDER BY id ASC`); err != nil {
		return nil, fmt.Errorf("read full plugins: %w", err)
	} else {
		defer rows.Close()
		for rows.Next() {
			var r fullPluginRow
			if err := rows.Scan(&r.ID, &r.Kind, &r.Phase, &r.ConfigJSON, &r.ETPIDsJSON,
				&r.Enabled, &r.Version, &r.CreatedAt, &r.UpdatedAt); err != nil {
				return nil, err
			}
			st.Plugins = append(st.Plugins, r)
		}
		if err := rows.Err(); err != nil {
			return nil, err
		}
	}

	if rows, err := tx.QueryContext(ctx, `
		SELECT id, name, host, path, priority, strip_path, websocket,
		       max_compress_body_bytes, listener_ids_json, upstream_id,
		       extra_upstreams_json, ingress_ids_json, egress_ids_json,
		       enabled, version, created_at, updated_at
		FROM routes ORDER BY id ASC`); err != nil {
		return nil, fmt.Errorf("read full routes: %w", err)
	} else {
		defer rows.Close()
		for rows.Next() {
			var r fullRouteRow
			if err := rows.Scan(&r.ID, &r.Name, &r.Host, &r.Path, &r.Priority, &r.StripPath,
				&r.WebSocket, &r.MaxCompressBodyBytes, &r.ListenerIDsJSON, &r.UpstreamID,
				&r.ExtraUpstreamsJSON, &r.IngressIDsJSON, &r.EgressIDsJSON,
				&r.Enabled, &r.Version, &r.CreatedAt, &r.UpdatedAt); err != nil {
				return nil, err
			}
			st.Routes = append(st.Routes, r)
		}
		if err := rows.Err(); err != nil {
			return nil, err
		}
	}

	return st, nil
}

func restoreFullStateTx(ctx context.Context, tx *sql.Tx, st *fullStateSnapshot) error {
	for _, tbl := range []string{"routes", "plugins", "listeners", "etps", "upstreams", "ssls"} {
		if _, err := tx.ExecContext(ctx, "DELETE FROM "+tbl); err != nil {
			return fmt.Errorf("clear table %s: %w", tbl, err)
		}
	}

	for _, r := range st.SSLs {
		if _, err := tx.ExecContext(ctx, `
			INSERT INTO ssls (id, name, snis_json, cert_pem, key_pem, mtls_enabled, client_ca_pem,
			                  verify_depth, enabled, version, created_at, updated_at)
			VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)`,
			r.ID, r.Name, r.SNIsJSON, r.CertPEM, r.KeyPEM, r.MTLSEnabled, r.ClientCAPEM,
			r.VerifyDepth, r.Enabled, r.Version, r.CreatedAt, r.UpdatedAt); err != nil {
			return fmt.Errorf("restore ssl %q: %w", r.ID, err)
		}
	}

	for _, r := range st.Upstreams {
		if _, err := tx.ExecContext(ctx, `
			INSERT INTO upstreams (id, name, algorithm, keepalive, servers_json, origin_tls_json,
			                       enabled, version, created_at, updated_at)
			VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)`,
			r.ID, r.Name, r.Algorithm, r.Keepalive, r.ServersJSON, r.OriginTLSJSON,
			r.Enabled, r.Version, r.CreatedAt, r.UpdatedAt); err != nil {
			return fmt.Errorf("restore upstream %q: %w", r.ID, err)
		}
	}

	for _, r := range st.ETPs {
		var tlsNS sql.NullString
		if r.TLSJSON != nil {
			tlsNS = sql.NullString{String: *r.TLSJSON, Valid: true}
		}
		if _, err := tx.ExecContext(ctx, `
			INSERT INTO etps (id, kind, security, pool_json, tls_json, settings_json,
			                  enabled, version, created_at, updated_at)
			VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)`,
			r.ID, r.Kind, r.Security, r.PoolJSON, tlsNS, r.SettingsJSON,
			r.Enabled, r.Version, r.CreatedAt, r.UpdatedAt); err != nil {
			return fmt.Errorf("restore etp %q: %w", r.ID, err)
		}
	}

	for _, r := range st.Listeners {
		if _, err := tx.ExecContext(ctx, `
			INSERT INTO listeners (id, name, bind, port, protocol, http1, http2, http3, proxy_protocol,
			                       default_ssl_id, forward_target_type, upstream_id, direct_endpoint,
			                       acl_json, proxy_timeout, proxy_connect_timeout,
			                       enabled, version, created_at, updated_at)
			VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)`,
			r.ID, r.Name, r.Bind, r.Port, r.Protocol, r.HTTP1, r.HTTP2, r.HTTP3, r.ProxyProtocol,
			r.DefaultSSLID, r.ForwardTargetType, r.UpstreamID, r.DirectEndpoint,
			r.ACLJSON, r.ProxyTimeout, r.ProxyConnectTimeout,
			r.Enabled, r.Version, r.CreatedAt, r.UpdatedAt); err != nil {
			return fmt.Errorf("restore listener %q: %w", r.ID, err)
		}
	}

	for _, r := range st.Plugins {
		if _, err := tx.ExecContext(ctx, `
			INSERT INTO plugins (id, kind, phase, config_json, etp_ids_json,
			                     enabled, version, created_at, updated_at)
			VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)`,
			r.ID, r.Kind, r.Phase, r.ConfigJSON, r.ETPIDsJSON,
			r.Enabled, r.Version, r.CreatedAt, r.UpdatedAt); err != nil {
			return fmt.Errorf("restore plugin %q: %w", r.ID, err)
		}
	}

	for _, r := range st.Routes {
		if _, err := tx.ExecContext(ctx, `
			INSERT INTO routes (id, name, host, path, priority, strip_path, websocket,
			                    max_compress_body_bytes, listener_ids_json, upstream_id,
			                    extra_upstreams_json, ingress_ids_json, egress_ids_json,
			                    enabled, version, created_at, updated_at)
			VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)`,
			r.ID, r.Name, r.Host, r.Path, r.Priority, r.StripPath, r.WebSocket,
			r.MaxCompressBodyBytes, r.ListenerIDsJSON, r.UpstreamID,
			r.ExtraUpstreamsJSON, r.IngressIDsJSON, r.EgressIDsJSON,
			r.Enabled, r.Version, r.CreatedAt, r.UpdatedAt); err != nil {
			return fmt.Errorf("restore route %q: %w", r.ID, err)
		}
	}

	return nil
}

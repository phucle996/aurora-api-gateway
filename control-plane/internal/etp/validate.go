package etp

import (
	"fmt"
	"net"
	"slices"
	"strings"

	"github.com/phucle996/aurora-api-gateway/control-plane/internal/platform/httpx"
)

const (
	defaultPoolSize         = 4
	maxPoolSize             = 127
	defaultConnectTimeoutMs = 3000
	defaultIdleTimeoutMs    = 60000
)

var forbiddenURLSettingKeys = []string{
	"endpoint", "url", "addr", "address", "endpoints",
	"directory_url", "jwks_uri", "introspection_url",
}

type validatedInput struct {
	ID       string
	Kind     string
	Security string
	Pool     PoolSettings
	TLS      *TLSConfig
	Settings map[string]any
	Enabled  bool
}

func validateUpsert(id string, req UpsertRequest) (validatedInput, error) {
	if err := httpx.ValidateSlugID(id); err != nil {
		return validatedInput{}, err
	}

	kind := strings.TrimSpace(req.Kind)
	spec, ok := LookupKind(kind)
	if !ok {
		return validatedInput{}, httpx.Validation("unknown_etp_kind", fmt.Sprintf("unknown ETP kind %q", kind))
	}

	security := strings.TrimSpace(req.Security)
	if security == "starttls" {
		security = "start_tls"
	}
	if !slices.Contains(spec.AllowedSecurities, security) {
		return validatedInput{}, httpx.Validation("invalid_etp_security",
			fmt.Sprintf("ETP kind %q does not support security %q (allowed: %s)", kind, security, strings.Join(spec.AllowedSecurities, ", ")))
	}

	pool := PoolSettings{
		PoolSize:         defaultPoolSize,
		ConnectTimeoutMs: defaultConnectTimeoutMs,
		IdleTimeoutMs:    defaultIdleTimeoutMs,
	}
	if req.Pool != nil {
		if req.Pool.PoolSize != 0 {
			pool.PoolSize = req.Pool.PoolSize
		}
		if req.Pool.ConnectTimeoutMs != 0 {
			pool.ConnectTimeoutMs = req.Pool.ConnectTimeoutMs
		}
		if req.Pool.IdleTimeoutMs != 0 {
			pool.IdleTimeoutMs = req.Pool.IdleTimeoutMs
		}
	}
	if pool.PoolSize < 1 || pool.PoolSize > maxPoolSize {
		return validatedInput{}, httpx.Validation("invalid_pool_size", fmt.Sprintf("pool.pool_size must be in 1..=%d", maxPoolSize))
	}
	if pool.ConnectTimeoutMs == 0 {
		return validatedInput{}, httpx.Validation("invalid_connect_timeout", "pool.connect_timeout_ms must be > 0")
	}

	tlsCfg, err := validateSecurityTLS(security, req.TLS)
	if err != nil {
		return validatedInput{}, err
	}

	settings := req.Settings
	if settings == nil {
		settings = map[string]any{}
	}
	if err := validateSettings(settings); err != nil {
		return validatedInput{}, err
	}

	enabled := true
	if req.Enabled != nil {
		enabled = *req.Enabled
	}

	return validatedInput{
		ID:       id,
		Kind:     kind,
		Security: security,
		Pool:     pool,
		TLS:      tlsCfg,
		Settings: settings,
		Enabled:  enabled,
	}, nil
}

func validateSecurityTLS(security string, in *TLSConfig) (*TLSConfig, error) {
	switch security {
	case "plain":
		if in != nil {
			return nil, httpx.Validation("invalid_tls", "security='plain' forbids tls config")
		}
		return nil, nil
	case "tls":
		if in == nil {
			return nil, nil
		}
		cleaned, err := validateTLSFields(*in)
		if err != nil {
			return nil, err
		}
		if cleaned.ClientCertPEM != nil || cleaned.ClientKeyPEM != nil {
			return nil, httpx.Validation("invalid_tls", "security='tls' forbids client_cert_pem/client_key_pem (use security='mtls')")
		}
		return &cleaned, nil
	case "mtls":
		if in == nil {
			return nil, httpx.Validation("missing_tls", "security='mtls' requires tls with client_cert_pem and client_key_pem")
		}
		cleaned, err := validateTLSFields(*in)
		if err != nil {
			return nil, err
		}
		if cleaned.ClientCertPEM == nil || cleaned.ClientKeyPEM == nil {
			return nil, httpx.Validation("missing_mtls_credentials", "security='mtls' requires both client_cert_pem and client_key_pem")
		}
		return &cleaned, nil
	case "start_tls":
		if in == nil {
			return nil, nil
		}
		cleaned, err := validateTLSFields(*in)
		if err != nil {
			return nil, err
		}
		return &cleaned, nil
	default:
		return nil, httpx.Validation("invalid_etp_security", fmt.Sprintf("unsupported security %q", security))
	}
}

func validateTLSFields(in TLSConfig) (TLSConfig, error) {
	out := in
	if out.CACertPEM != nil {
		v := strings.TrimSpace(*out.CACertPEM)
		if v == "" || !strings.Contains(v, "-----BEGIN CERTIFICATE-----") {
			return TLSConfig{}, httpx.Validation("invalid_ca_cert_pem", "tls.ca_cert_pem must contain a PEM certificate block")
		}
		out.CACertPEM = &v
	}

	hasCert := out.ClientCertPEM != nil
	hasKey := out.ClientKeyPEM != nil
	if hasCert != hasKey {
		return TLSConfig{}, httpx.Validation("incomplete_client_cert", "tls.client_cert_pem and tls.client_key_pem must both be provided")
	}
	if hasCert {
		cert := strings.TrimSpace(*out.ClientCertPEM)
		key := strings.TrimSpace(*out.ClientKeyPEM)
		if !strings.Contains(cert, "-----BEGIN CERTIFICATE-----") {
			return TLSConfig{}, httpx.Validation("invalid_client_cert_pem", "tls.client_cert_pem must contain a PEM certificate block")
		}
		if !strings.Contains(key, "-----BEGIN ") {
			return TLSConfig{}, httpx.Validation("invalid_client_key_pem", "tls.client_key_pem must contain a PEM private key block")
		}
		out.ClientCertPEM = &cert
		out.ClientKeyPEM = &key
	}

	if out.ServerName != nil {
		sni := strings.TrimSpace(*out.ServerName)
		if sni == "" || strings.Contains(sni, "://") || strings.ContainsAny(sni, "/ \t\r\n") {
			return TLSConfig{}, httpx.Validation("invalid_server_name", fmt.Sprintf("invalid tls.server_name %q", sni))
		}
		out.ServerName = &sni
	}

	switch strings.ToLower(strings.TrimSpace(out.TLSVersion)) {
	case "", "auto", "all":
		out.TLSVersion = "auto"
	case "1.2", "tls1.2", "tls12":
		out.TLSVersion = "1.2"
	case "1.3", "tls1.3", "tls13":
		out.TLSVersion = "1.3"
	default:
		return TLSConfig{}, httpx.Validation("invalid_tls_version", "tls.tls_version must be auto, 1.2, or 1.3")
	}

	if out.PinnedCertSHA256 != nil {
		pin := strings.TrimSpace(*out.PinnedCertSHA256)
		if err := validatePinnedSHA256(pin); err != nil {
			return TLSConfig{}, err
		}
		out.PinnedCertSHA256 = &pin
	}

	return out, nil
}

func validatePinnedSHA256(raw string) error {
	if raw == "" {
		return httpx.Validation("invalid_pinned_sha256", "tls.pinned_cert_sha256 cannot be empty")
	}
	body := raw
	if len(body) >= 7 && strings.EqualFold(body[:7], "sha256:") {
		body = strings.TrimSpace(body[7:])
	}
	hexCount := 0
	for i := 0; i < len(body); i++ {
		b := body[i]
		if b == ':' || b == '-' {
			continue
		}
		if !((b >= '0' && b <= '9') || (b >= 'a' && b <= 'f') || (b >= 'A' && b <= 'F')) {
			return httpx.Validation("invalid_pinned_sha256", fmt.Sprintf("tls.pinned_cert_sha256 contains non-hex char %q", b))
		}
		hexCount++
	}
	if hexCount != 64 {
		return httpx.Validation("invalid_pinned_sha256", fmt.Sprintf("tls.pinned_cert_sha256 must have 64 hex chars, got %d", hexCount))
	}
	return nil
}

func validateSettings(settings map[string]any) error {
	for _, forbidden := range forbiddenURLSettingKeys {
		if val, exists := settings[forbidden]; exists && val != nil {
			return httpx.Validation("forbidden_setting_key",
				fmt.Sprintf("settings.%s is forbidden; configure explicit host + port (+ base_path for HTTP) and security instead of URLs", forbidden))
		}
	}

	if hostVal, exists := settings["host"]; exists && hostVal != nil {
		rawHost, ok := hostVal.(string)
		if !ok || strings.TrimSpace(rawHost) == "" {
			return httpx.Validation("invalid_host", "settings.host must be a non-empty string")
		}
		h := strings.TrimSpace(rawHost)
		if strings.Contains(h, "://") || strings.ContainsAny(h, "/?#@ \t\r\n") {
			return httpx.Validation("invalid_host", fmt.Sprintf("settings.host %q must be a bare hostname or IP", h))
		}
		if strings.HasPrefix(h, "[") {
			inner := strings.TrimSuffix(strings.TrimPrefix(h, "["), "]")
			if !strings.HasSuffix(h, "]") || net.ParseIP(inner) == nil {
				return httpx.Validation("invalid_host", fmt.Sprintf("settings.host %q has invalid IPv6 format", h))
			}
		} else if strings.Contains(h, ":") && net.ParseIP(h) == nil {
			return httpx.Validation("invalid_host", fmt.Sprintf("settings.host %q must not embed :port (use settings.port)", h))
		}
	}

	if portVal, exists := settings["port"]; exists && portVal != nil {
		f, ok := portVal.(float64)
		if !ok || f != float64(int(f)) || f < 1 || f > 65535 {
			return httpx.Validation("invalid_port", "settings.port must be an integer in 1..65535")
		}
	}

	if bpVal, exists := settings["base_path"]; exists && bpVal != nil {
		bp, ok := bpVal.(string)
		if !ok {
			return httpx.Validation("invalid_base_path", "settings.base_path must be a string")
		}
		if strings.Contains(bp, "://") || strings.ContainsAny(bp, "?#") {
			return httpx.Validation("invalid_base_path", "settings.base_path must be a path prefix without scheme, query, or fragment")
		}
	}

	if bucketVal, exists := settings["bucket"]; exists && bucketVal != nil {
		if b, ok := bucketVal.(string); ok && strings.TrimSpace(b) == "" {
			return httpx.Validation("invalid_bucket", "settings.bucket cannot be empty")
		}
	}

	return nil
}

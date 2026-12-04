package plugin

import (
	"encoding/json"
	"fmt"
	"math"
	"net/url"
	"regexp"
	"strconv"
	"strings"

	"github.com/phucle996/aurora-api-gateway/control-plane/internal/platform/httpx"
)

var reSQLTable = regexp.MustCompile(`^[A-Za-z_][A-Za-z0-9_]{0,62}(\.[A-Za-z_][A-Za-z0-9_]{0,62})?$`)

func validateIngressKindConfig(kind string, raw []byte, obj map[string]any) error {
	switch kind {
	case "ip_filter":
		return validateIPFilter(raw, obj)
	case "cors_preflight":
		return validateCORSPreflight(raw, obj)
	case "resource_limit":
		return validateResourceLimit(raw)
	case "waf_lite":
		return validateWafLite(raw)
	case "method_filter":
		return validateMethodFilter(raw, obj)
	case "https_redirect":
		return validateHTTPSRedirect(raw)
	case "api_key_auth":
		return validateAPIKeyAuth(raw, obj)
	case "jwt_auth":
		return validateJWTAuth(raw, obj)
	case "rate_limit":
		return validateRateLimit(raw)
	case "header_mutation":
		return validateHeaderMutation(raw)
	case "canary":
		return validateCanary(raw, obj)
	case "request_mirror":
		return validateRequestMirror(raw, obj)
	case "url_rewrite":
		return validateURLRewrite(raw)
	case "http_cache_lookup":
		return validateHTTPCacheLookup(raw, obj)
	case "fault_injection":
		return validateFaultInjection(raw, obj)
	case "request_termination":
		return validateRequestTermination(raw, obj)
	case "csrf":
		return validateCSRF(raw, obj)
	case "hmac_auth":
		return validateHMACAuth(raw, obj)
	case "oauth2_introspection":
		return validateOAuth2Introspection(raw, obj)
	case "api_metering":
		return validateAPIMetering(raw)
	case "ja4_filter":
		return validateJA4Filter(raw)
	case "bot_detection":
		return validateBotDetection(raw, obj)
	default:
		return errUnhandledKind
	}
}

func validateIPFilter(raw []byte, obj map[string]any) error {
	if err := requireKeys("ip_filter", obj, "mode", "allow_cidrs", "deny_cidrs", "client_ip_source"); err != nil {
		return err
	}
	var c struct {
		Mode           string   `json:"mode"`
		AllowCIDRs     []string `json:"allow_cidrs"`
		DenyCIDRs      []string `json:"deny_cidrs"`
		ClientIPSource string   `json:"client_ip_source"`
		TrustedProxies []string `json:"trusted_proxies"`
	}
	if err := decodeStrict("ip_filter", raw, &c); err != nil {
		return err
	}
	mode := strings.ToLower(strings.TrimSpace(c.Mode))
	if mode != "allow" && mode != "deny" {
		return httpx.Validation("invalid_plugin_config", "ip_filter.mode must be allow or deny")
	}
	switch strings.ToLower(strings.TrimSpace(c.ClientIPSource)) {
	case "peer_ip", "peer-ip", "x_forwarded_for", "x-forwarded-for", "x_real_ip", "x-real-ip", "real_ip":
	default:
		return httpx.Validation("invalid_plugin_config", "ip_filter.client_ip_source must be peer_ip, x_forwarded_for, or x_real_ip")
	}
	allowSet := map[string]struct{}{}
	for _, s := range c.AllowCIDRs {
		if !isValidIPOrCIDR(s) {
			return httpx.Validation("invalid_plugin_config", fmt.Sprintf("ip_filter invalid allow_cidrs entry %q", s))
		}
		allowSet[strings.TrimSpace(s)] = struct{}{}
	}
	for _, s := range c.DenyCIDRs {
		if !isValidIPOrCIDR(s) {
			return httpx.Validation("invalid_plugin_config", fmt.Sprintf("ip_filter invalid deny_cidrs entry %q", s))
		}
		if _, dup := allowSet[strings.TrimSpace(s)]; dup {
			return httpx.Validation("invalid_plugin_config", fmt.Sprintf("ip_filter CIDR %q appears in both allow_cidrs and deny_cidrs", s))
		}
	}
	for _, s := range c.TrustedProxies {
		if !isValidIPOrCIDR(s) {
			return httpx.Validation("invalid_plugin_config", fmt.Sprintf("ip_filter invalid trusted_proxies entry %q", s))
		}
	}
	if mode == "allow" && len(c.AllowCIDRs) == 0 {
		return httpx.Validation("invalid_plugin_config", "ip_filter mode='allow' requires non-empty allow_cidrs")
	}
	return nil
}

func validateCORSPreflight(raw []byte, obj map[string]any) error {
	if err := requireKeys("cors_preflight", obj, "allowed_origins", "allowed_methods", "allowed_headers", "allow_credentials", "max_age_secs"); err != nil {
		return err
	}
	var c struct {
		AllowedOrigins   []string `json:"allowed_origins"`
		AllowedMethods   []string `json:"allowed_methods"`
		AllowedHeaders   []string `json:"allowed_headers"`
		AllowCredentials bool     `json:"allow_credentials"`
		MaxAgeSecs       uint64   `json:"max_age_secs"`
	}
	if err := decodeStrict("cors_preflight", raw, &c); err != nil {
		return err
	}
	if len(c.AllowedOrigins) == 0 {
		return httpx.Validation("invalid_plugin_config", "cors_preflight.allowed_origins must be non-empty")
	}
	for _, o := range c.AllowedOrigins {
		if !isValidOrigin(o, !c.AllowCredentials, !c.AllowCredentials) {
			return httpx.Validation("invalid_plugin_config", fmt.Sprintf("cors_preflight invalid origin %q", o))
		}
	}
	if len(c.AllowedMethods) == 0 {
		return httpx.Validation("invalid_plugin_config", "cors_preflight.allowed_methods must be non-empty")
	}
	for _, m := range c.AllowedMethods {
		if !isValidHeaderName(strings.TrimSpace(m)) {
			return httpx.Validation("invalid_plugin_config", fmt.Sprintf("cors_preflight invalid method %q", m))
		}
	}
	for _, h := range c.AllowedHeaders {
		th := strings.TrimSpace(h)
		if th != "*" && !isValidHeaderName(th) {
			return httpx.Validation("invalid_plugin_config", fmt.Sprintf("cors_preflight invalid header %q", h))
		}
	}
	if c.MaxAgeSecs > 86400 {
		return httpx.Validation("invalid_plugin_config", "cors_preflight.max_age_secs must be <= 86400")
	}
	return nil
}

func validateResourceLimit(raw []byte) error {
	var c struct {
		MaxURILength         *uint64 `json:"max_uri_length"`
		MaxQueryParams       *uint64 `json:"max_query_params"`
		MaxHeadersCount      *uint64 `json:"max_headers_count"`
		MaxHeaderBytes       *uint64 `json:"max_header_bytes"`
		MaxSingleHeaderBytes *uint64 `json:"max_single_header_bytes"`
		MaxBodyBytes         *uint64 `json:"max_body_bytes"`
		RequireContentLength bool    `json:"require_content_length"`
	}
	if err := decodeStrict("resource_limit", raw, &c); err != nil {
		return err
	}
	uri := uint64(8192)
	if c.MaxURILength != nil {
		uri = *c.MaxURILength
	}
	qp := uint64(0)
	if c.MaxQueryParams != nil {
		qp = *c.MaxQueryParams
	}
	hc := uint64(64)
	if c.MaxHeadersCount != nil {
		hc = *c.MaxHeadersCount
	}
	hb := uint64(16384)
	if c.MaxHeaderBytes != nil {
		hb = *c.MaxHeaderBytes
	}
	shb := uint64(8192)
	if c.MaxSingleHeaderBytes != nil {
		shb = *c.MaxSingleHeaderBytes
	}
	bb := uint64(0)
	if c.MaxBodyBytes != nil {
		bb = *c.MaxBodyBytes
	}
	if uri > 65536 || qp > 4096 || hc > 1024 || hb > 1048576 || shb > 1048576 || bb > 1073741824 {
		return httpx.Validation("invalid_plugin_config", "resource_limit field exceeds maximum bound")
	}
	if shb > 0 && hb > 0 && shb > hb {
		return httpx.Validation("invalid_plugin_config", "resource_limit max_single_header_bytes cannot exceed max_header_bytes")
	}
	if uri == 0 && qp == 0 && hc == 0 && hb == 0 && shb == 0 && bb == 0 && !c.RequireContentLength {
		return httpx.Validation("invalid_plugin_config", "resource_limit must enable at least one limit or require_content_length")
	}
	return nil
}

func validateWafLite(raw []byte) error {
	var c struct {
		Patterns       []string `json:"patterns"`
		InspectHeaders []string `json:"inspect_headers"`
		MaxBodyBytes   *uint64  `json:"max_body_bytes"`
	}
	if err := decodeStrict("waf_lite", raw, &c); err != nil {
		return err
	}
	if c.MaxBodyBytes != nil && *c.MaxBodyBytes > 32768 {
		return httpx.Validation("invalid_plugin_config", "waf_lite.max_body_bytes must be <= 32768")
	}
	for _, p := range c.Patterns {
		if strings.TrimSpace(p) == "" {
			return httpx.Validation("invalid_plugin_config", "waf_lite.patterns cannot contain empty entries")
		}
	}
	for _, h := range c.InspectHeaders {
		if strings.TrimSpace(h) == "" {
			return httpx.Validation("invalid_plugin_config", "waf_lite.inspect_headers cannot contain empty entries")
		}
	}
	return nil
}

func validateMethodFilter(raw []byte, obj map[string]any) error {
	if err := requireKeys("method_filter", obj, "allowed_methods"); err != nil {
		return err
	}
	var c struct {
		AllowedMethods []string `json:"allowed_methods"`
	}
	if err := decodeStrict("method_filter", raw, &c); err != nil {
		return err
	}
	if len(c.AllowedMethods) == 0 {
		return httpx.Validation("invalid_plugin_config", "method_filter.allowed_methods must be non-empty")
	}
	for _, m := range c.AllowedMethods {
		if !isStandardHTTPMethod(m) {
			return httpx.Validation("invalid_plugin_config", fmt.Sprintf("method_filter unsupported HTTP method %q", m))
		}
	}
	return nil
}

func validateHTTPSRedirect(raw []byte) error {
	var c struct {
		StatusCode           *uint16 `json:"status_code"`
		HTTPSPort            *uint16 `json:"https_port"`
		TrustXForwardedProto bool    `json:"trust_x_forwarded_proto"`
	}
	if err := decodeStrict("https_redirect", raw, &c); err != nil {
		return err
	}
	if c.StatusCode != nil {
		switch *c.StatusCode {
		case 301, 302, 307, 308:
		default:
			return httpx.Validation("invalid_plugin_config", "https_redirect.status_code must be 301, 302, 307, or 308")
		}
	}
	if c.HTTPSPort != nil && *c.HTTPSPort == 0 {
		return httpx.Validation("invalid_plugin_config", "https_redirect.https_port must be 1..65535")
	}
	return nil
}

func validateAPIKeyAuth(raw []byte, obj map[string]any) error {
	if err := requireKeys("api_key_auth", obj, "header_name"); err != nil {
		return err
	}
	var c struct {
		Mode              string  `json:"mode"`
		HeaderName        string  `json:"header_name"`
		StripPrefix       *string `json:"strip_prefix"`
		QueryParam        *string `json:"query_param"`
		HideCredentials   bool    `json:"hide_credentials"`
		CacheTTLSecs      *uint64 `json:"cache_ttl_secs"`
		NegativeTTLSecs   *uint64 `json:"negative_ttl_secs"`
		CacheSlotsPerCore *uint64 `json:"cache_slots_per_core"`
		Keys              []struct {
			Key           string            `json:"key"`
			ExpiresAt     uint64            `json:"expires_at"`
			InjectHeaders map[string]string `json:"inject_headers"`
		} `json:"keys"`
		ETPID            *string `json:"etp_id"`
		KeyPrefix        *string `json:"key_prefix"`
		TableName        *string `json:"table_name"`
		RequestTimeoutMs *uint64 `json:"request_timeout_ms"`
		FallbackBehavior *string `json:"fallback_behavior"`
	}
	if err := decodeStrict("api_key_auth", raw, &c); err != nil {
		return err
	}
	mode := strings.TrimSpace(c.Mode)
	if mode == "" {
		mode = "local"
	}
	if mode != "local" && mode != "external" {
		return httpx.Validation("invalid_plugin_config", "api_key_auth.mode must be local or external")
	}
	if !isValidHeaderName(strings.TrimSpace(c.HeaderName)) {
		return httpx.Validation("invalid_plugin_config", "api_key_auth.header_name must be a valid HTTP header name")
	}
	if c.StripPrefix != nil && (strings.TrimSpace(*c.StripPrefix) == "" || !isValidHeaderValue(*c.StripPrefix)) {
		return httpx.Validation("invalid_plugin_config", "api_key_auth.strip_prefix must be non-empty printable ASCII")
	}
	if c.QueryParam != nil {
		qp := strings.TrimSpace(*c.QueryParam)
		if qp == "" || strings.ContainsAny(qp, " \t\r\n=&#") {
			return httpx.Validation("invalid_plugin_config", "api_key_auth.query_param is invalid")
		}
	}
	if c.CacheTTLSecs != nil && (*c.CacheTTLSecs < 1 || *c.CacheTTLSecs > 86400) {
		return httpx.Validation("invalid_plugin_config", "api_key_auth.cache_ttl_secs must be 1..86400")
	}
	if c.NegativeTTLSecs != nil && *c.NegativeTTLSecs > 3600 {
		return httpx.Validation("invalid_plugin_config", "api_key_auth.negative_ttl_secs must be 0..3600")
	}
	if c.CacheSlotsPerCore != nil && (*c.CacheSlotsPerCore < 256 || *c.CacheSlotsPerCore > 65536) {
		return httpx.Validation("invalid_plugin_config", "api_key_auth.cache_slots_per_core must be 256..65536")
	}
	if mode == "local" {
		if c.ETPID != nil && strings.TrimSpace(*c.ETPID) != "" {
			return httpx.Validation("invalid_plugin_config", "api_key_auth mode='local' forbids etp_id")
		}
		if len(c.Keys) == 0 {
			return httpx.Validation("invalid_plugin_config", "api_key_auth mode='local' requires non-empty keys")
		}
		seen := map[string]struct{}{}
		for _, k := range c.Keys {
			tk := strings.TrimSpace(k.Key)
			if len(tk) == 0 || len(tk) > 4096 {
				return httpx.Validation("invalid_plugin_config", "api_key_auth key length must be 1..4096")
			}
			if _, dup := seen[tk]; dup {
				return httpx.Validation("invalid_plugin_config", "api_key_auth contains duplicate key")
			}
			seen[tk] = struct{}{}
			for hn, hv := range k.InjectHeaders {
				lower := strings.ToLower(strings.TrimSpace(hn))
				if !isValidHeaderName(lower) || isHopByHopHeader(lower) || !isValidHeaderValue(hv) {
					return httpx.Validation("invalid_plugin_config", fmt.Sprintf("api_key_auth invalid inject_header %q", hn))
				}
			}
		}
		return nil
	}
	if c.ETPID == nil || strings.TrimSpace(*c.ETPID) == "" {
		return httpx.Validation("invalid_plugin_config", "api_key_auth mode='external' requires etp_id")
	}
	if len(c.Keys) > 0 {
		return httpx.Validation("invalid_plugin_config", "api_key_auth mode='external' forbids static keys")
	}
	if c.TableName != nil {
		tn := strings.TrimSpace(*c.TableName)
		if len(tn) > 128 || !reSQLTable.MatchString(tn) {
			return httpx.Validation("invalid_plugin_config", "api_key_auth.table_name must be a valid SQL identifier")
		}
	}
	if c.RequestTimeoutMs != nil && (*c.RequestTimeoutMs < 100 || *c.RequestTimeoutMs > 30000) {
		return httpx.Validation("invalid_plugin_config", "api_key_auth.request_timeout_ms must be 100..30000")
	}
	if c.FallbackBehavior != nil {
		fb := strings.ToLower(strings.TrimSpace(*c.FallbackBehavior))
		if fb != "reject" && fb != "allow" {
			return httpx.Validation("invalid_plugin_config", "api_key_auth.fallback_behavior must be reject or allow")
		}
	}
	return nil
}

func validateJWTAuth(raw []byte, obj map[string]any) error {
	if err := requireKeys("jwt_auth", obj, "token_sources", "validate_exp", "clock_skew_secs", "claims_to_headers", "assert_claims", "cache_ttl_secs"); err != nil {
		return err
	}
	var c struct {
		Mode                string            `json:"mode"`
		Algorithm           *string           `json:"algorithm"`
		SecretKey           *string           `json:"secret_key"`
		PublicKeyPEM        *string           `json:"public_key_pem"`
		ETPID               *string           `json:"etp_id"`
		Path                *string           `json:"path"`
		RefreshIntervalSecs *uint64           `json:"refresh_interval_secs"`
		RequestTimeoutSecs  *uint64           `json:"request_timeout_secs"`
		PreserveStaticKey   *bool             `json:"preserve_static_key"`
		TaskWeight          *uint32           `json:"task_weight"`
		TokenSources        []json.RawMessage `json:"token_sources"`
		ValidateExp         bool              `json:"validate_exp"`
		ClockSkewSecs       uint64            `json:"clock_skew_secs"`
		Issuer              *string           `json:"issuer"`
		Audience            *string           `json:"audience"`
		ClaimsToHeaders     map[string]string `json:"claims_to_headers"`
		AssertClaims        map[string]string `json:"assert_claims"`
		CacheTTLSecs        uint64            `json:"cache_ttl_secs"`
		HideCredentials     bool              `json:"hide_credentials"`
	}
	if err := decodeStrict("jwt_auth", raw, &c); err != nil {
		return err
	}
	mode := strings.ToLower(strings.TrimSpace(c.Mode))
	if mode == "" {
		mode = "internal"
	}
	if mode != "internal" && mode != "external" {
		return httpx.Validation("invalid_plugin_config", "jwt_auth.mode must be internal or external")
	}
	for name, ptr := range map[string]*string{
		"algorithm": c.Algorithm, "secret_key": c.SecretKey, "public_key_pem": c.PublicKeyPEM,
		"etp_id": c.ETPID, "path": c.Path, "issuer": c.Issuer, "audience": c.Audience,
	} {
		if ptr != nil && strings.TrimSpace(*ptr) == "" {
			return httpx.Validation("invalid_plugin_config", fmt.Sprintf("jwt_auth.%s cannot be empty whitespace", name))
		}
	}
	if c.SecretKey != nil && c.PublicKeyPEM != nil {
		return httpx.Validation("invalid_plugin_config", "jwt_auth cannot set both secret_key and public_key_pem")
	}
	isSym := false
	if c.Algorithm != nil {
		alg := strings.ToUpper(strings.TrimSpace(*c.Algorithm))
		switch alg {
		case "HS256", "HS384", "HS512":
			isSym = true
		case "RS256", "RS384", "RS512", "ES256", "ES384", "EDDSA":
		default:
			return httpx.Validation("invalid_plugin_config", fmt.Sprintf("jwt_auth unsupported algorithm %q", *c.Algorithm))
		}
		if isSym && c.PublicKeyPEM != nil {
			return httpx.Validation("invalid_plugin_config", "jwt_auth HS* algorithm forbids public_key_pem")
		}
		if !isSym && c.SecretKey != nil {
			return httpx.Validation("invalid_plugin_config", "jwt_auth asymmetric algorithm forbids secret_key")
		}
	} else if c.SecretKey != nil || c.PublicKeyPEM != nil {
		return httpx.Validation("invalid_plugin_config", "jwt_auth static key requires algorithm")
	}
	if mode == "internal" {
		if c.ETPID != nil || c.Path != nil {
			return httpx.Validation("invalid_plugin_config", "jwt_auth mode='internal' forbids etp_id and path")
		}
		if c.Algorithm == nil || (c.SecretKey == nil && c.PublicKeyPEM == nil) {
			return httpx.Validation("invalid_plugin_config", "jwt_auth mode='internal' requires algorithm and secret_key or public_key_pem")
		}
	} else {
		if c.ETPID == nil {
			return httpx.Validation("invalid_plugin_config", "jwt_auth mode='external' requires etp_id")
		}
		if c.Path != nil && (hasControlChar(*c.Path) || strings.ContainsAny(*c.Path, " \t")) {
			return httpx.Validation("invalid_plugin_config", "jwt_auth.path contains invalid whitespace/control chars")
		}
	}
	if len(c.TokenSources) == 0 {
		return httpx.Validation("invalid_plugin_config", "jwt_auth.token_sources must be non-empty")
	}
	for i, srcRaw := range c.TokenSources {
		var tag struct {
			Type string `json:"type"`
		}
		if err := decodeRelaxed("jwt_auth", srcRaw, &tag); err != nil {
			return err
		}
		switch tag.Type {
		case "header":
			var s struct {
				Type   string  `json:"type"`
				Name   string  `json:"name"`
				Prefix *string `json:"prefix"`
			}
			if err := decodeStrict("jwt_auth", srcRaw, &s); err != nil {
				return err
			}
			if !isValidHeaderName(strings.TrimSpace(s.Name)) {
				return httpx.Validation("invalid_plugin_config", fmt.Sprintf("jwt_auth.token_sources[%d] invalid header name", i))
			}
		case "cookie":
			var s struct {
				Type string `json:"type"`
				Name string `json:"name"`
			}
			if err := decodeStrict("jwt_auth", srcRaw, &s); err != nil {
				return err
			}
			if strings.TrimSpace(s.Name) == "" {
				return httpx.Validation("invalid_plugin_config", fmt.Sprintf("jwt_auth.token_sources[%d] cookie name required", i))
			}
		case "query":
			var s struct {
				Type  string `json:"type"`
				Param string `json:"param"`
			}
			if err := decodeStrict("jwt_auth", srcRaw, &s); err != nil {
				return err
			}
			if strings.TrimSpace(s.Param) == "" {
				return httpx.Validation("invalid_plugin_config", fmt.Sprintf("jwt_auth.token_sources[%d] query param required", i))
			}
		default:
			return httpx.Validation("invalid_plugin_config", fmt.Sprintf("jwt_auth.token_sources[%d] invalid type %q", i, tag.Type))
		}
	}
	if len(c.ClaimsToHeaders) > 64 {
		return httpx.Validation("invalid_plugin_config", "jwt_auth.claims_to_headers max 64 entries")
	}
	seenHdr := map[string]struct{}{}
	for claim, hdr := range c.ClaimsToHeaders {
		lower := strings.ToLower(strings.TrimSpace(hdr))
		if !isValidClaimPath(claim) || !isValidHeaderName(lower) {
			return httpx.Validation("invalid_plugin_config", fmt.Sprintf("jwt_auth invalid claims_to_headers %q -> %q", claim, hdr))
		}
		if _, dup := seenHdr[lower]; dup {
			return httpx.Validation("invalid_plugin_config", fmt.Sprintf("jwt_auth duplicate claims_to_headers target %q", lower))
		}
		seenHdr[lower] = struct{}{}
	}
	for claim := range c.AssertClaims {
		if !isValidClaimPath(claim) {
			return httpx.Validation("invalid_plugin_config", fmt.Sprintf("jwt_auth invalid assert_claims path %q", claim))
		}
	}
	if c.ClockSkewSecs > 3600 {
		return httpx.Validation("invalid_plugin_config", "jwt_auth.clock_skew_secs must be <= 3600")
	}
	if c.CacheTTLSecs > 86400 {
		return httpx.Validation("invalid_plugin_config", "jwt_auth.cache_ttl_secs must be <= 86400")
	}
	return nil
}

func validateRateLimit(raw []byte) error {
	var c struct {
		Algorithm        string   `json:"algorithm"`
		ETPID            *string  `json:"etp_id"`
		ETPKind          *string  `json:"etp_kind"`
		RatePerSecond    *uint64  `json:"rate_per_second"`
		BurstCapacity    *uint64  `json:"burst_capacity"`
		OverdraftPercent *uint8   `json:"overdraft_percent"`
		KeyStrategy      string   `json:"key_strategy"`
		KeyHeaders       []string `json:"key_headers"`
		FallbackBehavior string   `json:"fallback_behavior"`
		KeyPrefix        *string  `json:"key_prefix"`
		SyncIntervalMs   *uint64  `json:"sync_interval_ms"`
		MaxEntries       *uint64  `json:"max_entries"`
		TaskWeight       *uint32  `json:"task_weight"`
	}
	if err := decodeStrict("rate_limit", raw, &c); err != nil {
		return err
	}
	if c.Algorithm != "" && c.Algorithm != "token_bucket" && c.Algorithm != "sliding_window" && c.Algorithm != "fixed_window" {
		return httpx.Validation("invalid_plugin_config", "rate_limit.algorithm must be token_bucket, sliding_window, or fixed_window")
	}
	if c.KeyStrategy != "" {
		switch c.KeyStrategy {
		case "client_ip", "header", "route", "priority", "composite", "hierarchical":
		default:
			return httpx.Validation("invalid_plugin_config", "rate_limit.key_strategy invalid")
		}
	}
	if c.FallbackBehavior != "" && c.FallbackBehavior != "memory" && c.FallbackBehavior != "allow" && c.FallbackBehavior != "deny" {
		return httpx.Validation("invalid_plugin_config", "rate_limit.fallback_behavior must be memory, allow, or deny")
	}
	if c.RatePerSecond != nil && *c.RatePerSecond == 0 {
		return httpx.Validation("invalid_plugin_config", "rate_limit.rate_per_second must be >= 1")
	}
	if c.BurstCapacity != nil && *c.BurstCapacity == 0 {
		return httpx.Validation("invalid_plugin_config", "rate_limit.burst_capacity must be >= 1")
	}
	if c.OverdraftPercent != nil && *c.OverdraftPercent > 100 {
		return httpx.Validation("invalid_plugin_config", "rate_limit.overdraft_percent must be <= 100")
	}
	if c.SyncIntervalMs != nil && (*c.SyncIntervalMs < 10 || *c.SyncIntervalMs > 60000) {
		return httpx.Validation("invalid_plugin_config", "rate_limit.sync_interval_ms must be 10..60000")
	}
	if c.MaxEntries != nil && (*c.MaxEntries < 64 || *c.MaxEntries > 4194304) {
		return httpx.Validation("invalid_plugin_config", "rate_limit.max_entries must be 64..4194304")
	}
	if c.ETPID != nil && strings.TrimSpace(*c.ETPID) == "" {
		return httpx.Validation("invalid_plugin_config", "rate_limit.etp_id cannot be blank whitespace")
	}
	if c.ETPID != nil && c.TaskWeight != nil && *c.TaskWeight > 100 {
		return httpx.Validation("invalid_plugin_config", "rate_limit.task_weight must be <= 100")
	}
	if c.KeyStrategy == "header" || c.KeyStrategy == "composite" || c.KeyStrategy == "hierarchical" {
		nonEmpty := 0
		for _, h := range c.KeyHeaders {
			if strings.TrimSpace(h) != "" {
				nonEmpty++
			}
		}
		if nonEmpty == 0 {
			return httpx.Validation("invalid_plugin_config", "rate_limit key_strategy requires non-empty key_headers")
		}
	}
	return nil
}

func validateHeaderMutation(raw []byte) error {
	var c struct {
		RemoveHeaders []string          `json:"remove_headers"`
		SetHeaders    map[string]string `json:"set_headers"`
		AppendHeaders map[string]string `json:"append_headers"`
	}
	if err := decodeStrict("header_mutation", raw, &c); err != nil {
		return err
	}
	if len(c.RemoveHeaders)+len(c.SetHeaders)+len(c.AppendHeaders) > 64 {
		return httpx.Validation("invalid_plugin_config", "header_mutation total rules must be <= 64")
	}
	for _, h := range c.RemoveHeaders {
		if !isValidHeaderName(strings.TrimSpace(h)) {
			return httpx.Validation("invalid_plugin_config", fmt.Sprintf("header_mutation invalid remove_headers %q", h))
		}
	}
	for k, v := range c.SetHeaders {
		if !isValidHeaderName(strings.TrimSpace(k)) || !isValidHeaderValue(v) {
			return httpx.Validation("invalid_plugin_config", fmt.Sprintf("header_mutation invalid set_headers %q", k))
		}
	}
	for k, v := range c.AppendHeaders {
		if !isValidHeaderName(strings.TrimSpace(k)) || !isValidHeaderValue(v) {
			return httpx.Validation("invalid_plugin_config", fmt.Sprintf("header_mutation invalid append_headers %q", k))
		}
	}
	return nil
}

func validateCanary(raw []byte, obj map[string]any) error {
	if err := requireKeys("canary", obj, "canary_upstream", "ratio", "hash_headers"); err != nil {
		return err
	}
	var c struct {
		CanaryUpstream string `json:"canary_upstream"`
		Ratio          uint32 `json:"ratio"`
		Rules          []struct {
			Name  string `json:"name"`
			Value string `json:"value"`
		} `json:"rules"`
		HashHeaders []string `json:"hash_headers"`
	}
	if err := decodeStrict("canary", raw, &c); err != nil {
		return err
	}
	if strings.TrimSpace(c.CanaryUpstream) == "" {
		return httpx.Validation("invalid_plugin_config", "canary.canary_upstream cannot be empty")
	}
	if c.Ratio < 1 || c.Ratio > 999 {
		return httpx.Validation("invalid_plugin_config", "canary.ratio must be 1..999")
	}
	if len(c.Rules) > 64 {
		return httpx.Validation("invalid_plugin_config", "canary.rules max 64 entries")
	}
	for _, r := range c.Rules {
		if !isValidHeaderName(strings.TrimSpace(r.Name)) || strings.TrimSpace(r.Value) == "" || !isValidHeaderValue(r.Value) {
			return httpx.Validation("invalid_plugin_config", "canary.rules contains invalid header rule")
		}
	}
	if len(c.HashHeaders) < 1 || len(c.HashHeaders) > 16 {
		return httpx.Validation("invalid_plugin_config", "canary.hash_headers must have 1..16 entries")
	}
	seen := map[string]struct{}{}
	for _, h := range c.HashHeaders {
		lh := strings.ToLower(strings.TrimSpace(h))
		if !isValidHeaderName(lh) {
			return httpx.Validation("invalid_plugin_config", fmt.Sprintf("canary invalid hash_header %q", h))
		}
		if _, dup := seen[lh]; dup {
			return httpx.Validation("invalid_plugin_config", fmt.Sprintf("canary duplicate hash_header %q", lh))
		}
		seen[lh] = struct{}{}
	}
	return nil
}

func validateRequestMirror(raw []byte, obj map[string]any) error {
	if err := requireKeys("request_mirror", obj, "endpoint"); err != nil {
		return err
	}
	var c struct {
		Endpoint         string            `json:"endpoint"`
		SamplePercent    *float64          `json:"sample_percent"`
		IgnoreMethods    []string          `json:"ignore_methods"`
		MirrorBody       bool              `json:"mirror_body"`
		HostOverride     *string           `json:"host_override"`
		AddHeaders       map[string]string `json:"add_headers"`
		QueueCapacity    *uint64           `json:"queue_capacity"`
		Concurrency      *uint64           `json:"concurrency"`
		ConnectTimeoutMs *uint64           `json:"connect_timeout_ms"`
		RequestTimeoutMs *uint64           `json:"request_timeout_ms"`
		TLS              map[string]any    `json:"tls"`
	}
	if err := decodeStrict("request_mirror", raw, &c); err != nil {
		return err
	}
	ep := strings.TrimSpace(c.Endpoint)
	if (!strings.HasPrefix(ep, "http://") && !strings.HasPrefix(ep, "https://")) || strings.ContainsAny(ep, " \t\r\n?#@") {
		return httpx.Validation("invalid_plugin_config", "request_mirror.endpoint must be a clean http(s):// URL")
	}
	u, err := url.Parse(ep)
	if err != nil || u.Host == "" {
		return httpx.Validation("invalid_plugin_config", "request_mirror.endpoint invalid URL")
	}
	if ps := u.Port(); ps != "" {
		if p, err := strconv.Atoi(ps); err != nil || p < 1 || p > 65535 {
			return httpx.Validation("invalid_plugin_config", "request_mirror.endpoint invalid port")
		}
	}
	if c.SamplePercent != nil && (math.IsNaN(*c.SamplePercent) || math.IsInf(*c.SamplePercent, 0) || *c.SamplePercent <= 0 || *c.SamplePercent > 100) {
		return httpx.Validation("invalid_plugin_config", "request_mirror.sample_percent must be in (0, 100]")
	}
	for _, m := range c.IgnoreMethods {
		if !isStandardHTTPMethod(m) {
			return httpx.Validation("invalid_plugin_config", fmt.Sprintf("request_mirror invalid ignore_method %q", m))
		}
	}
	if c.HostOverride != nil {
		ho := strings.TrimSpace(*c.HostOverride)
		if len(ho) == 0 || len(ho) > 256 || strings.ContainsAny(ho, " \t\r\n") || hasControlChar(ho) {
			return httpx.Validation("invalid_plugin_config", "request_mirror.host_override invalid")
		}
	}
	if len(c.AddHeaders) > 32 {
		return httpx.Validation("invalid_plugin_config", "request_mirror.add_headers max 32 entries")
	}
	for k, v := range c.AddHeaders {
		lk := strings.ToLower(strings.TrimSpace(k))
		if !isValidHeaderName(lk) || isHopByHopHeader(lk) || !isValidHeaderValue(v) {
			return httpx.Validation("invalid_plugin_config", fmt.Sprintf("request_mirror invalid add_header %q", k))
		}
	}
	if c.QueueCapacity != nil && (*c.QueueCapacity < 64 || *c.QueueCapacity > 16384) {
		return httpx.Validation("invalid_plugin_config", "request_mirror.queue_capacity must be 64..16384")
	}
	if c.Concurrency != nil && (*c.Concurrency < 1 || *c.Concurrency > 64) {
		return httpx.Validation("invalid_plugin_config", "request_mirror.concurrency must be 1..64")
	}
	if c.ConnectTimeoutMs != nil && (*c.ConnectTimeoutMs < 50 || *c.ConnectTimeoutMs > 10000) {
		return httpx.Validation("invalid_plugin_config", "request_mirror.connect_timeout_ms must be 50..10000")
	}
	if c.RequestTimeoutMs != nil && (*c.RequestTimeoutMs < 100 || *c.RequestTimeoutMs > 30000) {
		return httpx.Validation("invalid_plugin_config", "request_mirror.request_timeout_ms must be 100..30000")
	}
	return nil
}

func validateURLRewrite(raw []byte) error {
	var c struct {
		PathExact []struct {
			MatchPath string `json:"match_path"`
			Replace   string `json:"replace"`
		} `json:"path_exact"`
		PathPrefix []struct {
			MatchPrefix string `json:"match_prefix"`
			Replace     string `json:"replace"`
		} `json:"path_prefix"`
		PathTemplate []struct {
			MatchTemplate string `json:"match_template"`
			Target        string `json:"target"`
		} `json:"path_template"`
		PathRules []struct {
			Find    string `json:"find"`
			Replace string `json:"replace"`
		} `json:"path_rules"`
		QueryMode    string   `json:"query_mode"`
		QueryReplace *string  `json:"query_replace"`
		RemoveParams []string `json:"remove_params"`
		SetParams    []struct {
			Key   string `json:"key"`
			Value string `json:"value"`
		} `json:"set_params"`
	}
	if err := decodeStrict("url_rewrite", raw, &c); err != nil {
		return err
	}
	qm := c.QueryMode
	if qm == "" {
		qm = "keep"
	}
	if qm != "keep" && qm != "drop" && qm != "replace" {
		return httpx.Validation("invalid_plugin_config", "url_rewrite.query_mode must be keep, drop, or replace")
	}
	if len(c.PathExact) == 0 && len(c.PathPrefix) == 0 && len(c.PathTemplate) == 0 && len(c.PathRules) == 0 &&
		qm == "keep" && len(c.RemoveParams) == 0 && len(c.SetParams) == 0 {
		return httpx.Validation("invalid_plugin_config", "url_rewrite must configure at least one path or query rule")
	}
	for _, r := range c.PathExact {
		if !strings.HasPrefix(r.MatchPath, "/") || !strings.HasPrefix(r.Replace, "/") || strings.ContainsAny(r.Replace, "?#\\%%") {
			return httpx.Validation("invalid_plugin_config", "url_rewrite invalid path_exact rule")
		}
	}
	for _, r := range c.PathPrefix {
		if !strings.HasPrefix(r.MatchPrefix, "/") || (len(r.MatchPrefix) > 1 && strings.HasSuffix(r.MatchPrefix, "/")) {
			return httpx.Validation("invalid_plugin_config", "url_rewrite invalid path_prefix rule")
		}
	}
	for _, r := range c.PathTemplate {
		if !strings.HasPrefix(r.MatchTemplate, "/") || !strings.HasPrefix(r.Target, "/") {
			return httpx.Validation("invalid_plugin_config", "url_rewrite invalid path_template rule")
		}
	}
	for _, r := range c.PathRules {
		if r.Find == "" {
			return httpx.Validation("invalid_plugin_config", "url_rewrite path_rules.find cannot be empty")
		}
	}
	switch qm {
	case "drop":
		if c.QueryReplace != nil || len(c.RemoveParams) > 0 || len(c.SetParams) > 0 {
			return httpx.Validation("invalid_plugin_config", "url_rewrite query_mode='drop' forbids query_replace/remove_params/set_params")
		}
	case "replace":
		if c.QueryReplace == nil || strings.TrimSpace(*c.QueryReplace) == "" || strings.HasPrefix(*c.QueryReplace, "?") || len(c.RemoveParams) > 0 || len(c.SetParams) > 0 {
			return httpx.Validation("invalid_plugin_config", "url_rewrite query_mode='replace' requires query_replace and forbids remove/set params")
		}
	case "keep":
		if c.QueryReplace != nil {
			return httpx.Validation("invalid_plugin_config", "url_rewrite query_mode='keep' forbids query_replace")
		}
	}
	return nil
}

func validateHTTPCacheLookup(raw []byte, obj map[string]any) error {
	if err := requireKeys("http_cache_lookup", obj, "zone", "cacheable_methods", "bypass_authenticated_requests", "key_headers", "preferred_encodings", "max_memory_mb", "default_ttl_secs"); err != nil {
		return err
	}
	var c struct {
		Zone                        string   `json:"zone"`
		CacheableMethods            []string `json:"cacheable_methods"`
		BypassAuthenticatedRequests bool     `json:"bypass_authenticated_requests"`
		KeyHeaders                  []string `json:"key_headers"`
		PreferredEncodings          []string `json:"preferred_encodings"`
		MaxMemoryMB                 uint64   `json:"max_memory_mb"`
		DefaultTTLSecs              uint64   `json:"default_ttl_secs"`
	}
	if err := decodeStrict("http_cache_lookup", raw, &c); err != nil {
		return err
	}
	if !isValidZoneName(strings.TrimSpace(c.Zone)) {
		return httpx.Validation("invalid_plugin_config", "http_cache_lookup.zone must match ^[A-Za-z0-9_-]+$")
	}
	if len(c.CacheableMethods) == 0 {
		return httpx.Validation("invalid_plugin_config", "http_cache_lookup.cacheable_methods must be non-empty")
	}
	for _, m := range c.CacheableMethods {
		um := strings.ToUpper(strings.TrimSpace(m))
		if um != "GET" && um != "HEAD" {
			return httpx.Validation("invalid_plugin_config", "http_cache_lookup.cacheable_methods only supports GET and HEAD")
		}
	}
	for _, h := range c.KeyHeaders {
		if !isValidHeaderName(strings.TrimSpace(h)) {
			return httpx.Validation("invalid_plugin_config", fmt.Sprintf("http_cache_lookup invalid key_header %q", h))
		}
	}
	if len(c.PreferredEncodings) == 0 {
		return httpx.Validation("invalid_plugin_config", "http_cache_lookup.preferred_encodings must be non-empty")
	}
	for _, e := range c.PreferredEncodings {
		switch strings.ToLower(strings.TrimSpace(e)) {
		case "zstd", "br", "brotli", "gzip", "x-gzip":
		default:
			return httpx.Validation("invalid_plugin_config", fmt.Sprintf("http_cache_lookup unsupported encoding %q", e))
		}
	}
	if c.MaxMemoryMB < 1 {
		return httpx.Validation("invalid_plugin_config", "http_cache_lookup.max_memory_mb must be >= 1")
	}
	if c.DefaultTTLSecs < 1 || c.DefaultTTLSecs > 31536000 {
		return httpx.Validation("invalid_plugin_config", "http_cache_lookup.default_ttl_secs must be 1..31536000")
	}
	return nil
}

func validateFaultInjection(raw []byte, obj map[string]any) error {
	if err := requireKeys("fault_injection", obj, "delay", "abort"); err != nil {
		return err
	}
	var c struct {
		Scope *struct {
			ClientIPs   []string `json:"client_ips"`
			HeaderMatch *struct {
				Name       string  `json:"name"`
				ExactMatch *string `json:"exact_match"`
			} `json:"header_match"`
			AllowHeaderOverride bool    `json:"allow_header_override"`
			MaxOverrideDelayMs  *uint64 `json:"max_override_delay_ms"`
		} `json:"scope"`
		Delay struct {
			Enabled      bool   `json:"enabled"`
			FixedDelayMs uint64 `json:"fixed_delay_ms"`
			Percentage   uint32 `json:"percentage"`
		} `json:"delay"`
		Abort struct {
			Enabled    bool   `json:"enabled"`
			HTTPStatus uint16 `json:"http_status"`
			Percentage uint32 `json:"percentage"`
		} `json:"abort"`
	}
	if err := decodeStrict("fault_injection", raw, &c); err != nil {
		return err
	}
	if delayMap, ok := obj["delay"].(map[string]any); ok {
		if err := requireKeys("fault_injection.delay", delayMap, "enabled", "fixed_delay_ms", "percentage"); err != nil {
			return err
		}
	}
	if abortMap, ok := obj["abort"].(map[string]any); ok {
		if err := requireKeys("fault_injection.abort", abortMap, "enabled", "http_status", "percentage"); err != nil {
			return err
		}
	}
	if c.Delay.Percentage > 100 || c.Abort.Percentage > 100 {
		return httpx.Validation("invalid_plugin_config", "fault_injection percentage must be 0..100")
	}
	if c.Delay.Enabled && (c.Delay.FixedDelayMs < 1 || c.Delay.FixedDelayMs > 60000) {
		return httpx.Validation("invalid_plugin_config", "fault_injection.delay.fixed_delay_ms must be 1..60000 when enabled")
	}
	if c.Abort.Enabled && (c.Abort.HTTPStatus < 400 || c.Abort.HTTPStatus > 599) {
		return httpx.Validation("invalid_plugin_config", "fault_injection.abort.http_status must be 400..599 when enabled")
	}
	if c.Scope != nil {
		if c.Scope.MaxOverrideDelayMs != nil && (*c.Scope.MaxOverrideDelayMs < 1 || *c.Scope.MaxOverrideDelayMs > 60000) {
			return httpx.Validation("invalid_plugin_config", "fault_injection.scope.max_override_delay_ms must be 1..60000")
		}
		for _, ip := range c.Scope.ClientIPs {
			if !isValidIPOrCIDR(ip) {
				return httpx.Validation("invalid_plugin_config", fmt.Sprintf("fault_injection invalid client_ip %q", ip))
			}
		}
		if c.Scope.HeaderMatch != nil && !isValidZoneName(strings.TrimSpace(c.Scope.HeaderMatch.Name)) {
			return httpx.Validation("invalid_plugin_config", "fault_injection.scope.header_match.name invalid")
		}
	}
	return nil
}

func validateRequestTermination(raw []byte, obj map[string]any) error {
	if err := requireKeys("request_termination", obj, "status_code"); err != nil {
		return err
	}
	var c struct {
		StatusCode  uint16            `json:"status_code"`
		Body        string            `json:"body"`
		ContentType string            `json:"content_type"`
		Headers     map[string]string `json:"headers"`
	}
	if err := decodeStrict("request_termination", raw, &c); err != nil {
		return err
	}
	if c.StatusCode < 200 || c.StatusCode > 599 {
		return httpx.Validation("invalid_plugin_config", "request_termination.status_code must be 200..599")
	}
	if len(c.Body) > 1048576 {
		return httpx.Validation("invalid_plugin_config", "request_termination.body max 1 MiB")
	}
	if c.StatusCode == 204 || c.StatusCode == 205 || c.StatusCode == 304 {
		if c.Body != "" || strings.TrimSpace(c.ContentType) != "" {
			return httpx.Validation("invalid_plugin_config", "request_termination body/content_type must be empty for 204/205/304")
		}
	} else if c.Body == "" {
		if strings.TrimSpace(c.ContentType) != "" {
			return httpx.Validation("invalid_plugin_config", "request_termination content_type must be empty when body is empty")
		}
	} else if strings.TrimSpace(c.ContentType) == "" || !isValidHeaderValue(c.ContentType) {
		return httpx.Validation("invalid_plugin_config", "request_termination non-empty body requires valid content_type")
	}
	if len(c.Headers) > 48 {
		return httpx.Validation("invalid_plugin_config", "request_termination.headers max 48 entries")
	}
	for k, v := range c.Headers {
		lk := strings.ToLower(strings.TrimSpace(k))
		if !isValidHeaderName(lk) || isHopByHopHeader(lk) || lk == "content-type" || lk == "x-request-id" || !isValidHeaderValue(v) {
			return httpx.Validation("invalid_plugin_config", fmt.Sprintf("request_termination invalid header %q", k))
		}
	}
	return nil
}

func validateCSRF(raw []byte, obj map[string]any) error {
	if err := requireKeys("csrf", obj, "safe_methods", "trusted_origins", "allow_same_site", "enforce_origin"); err != nil {
		return err
	}
	var c struct {
		SafeMethods    []string `json:"safe_methods"`
		TrustedOrigins []string `json:"trusted_origins"`
		AllowSameSite  bool     `json:"allow_same_site"`
		EnforceOrigin  bool     `json:"enforce_origin"`
		DoubleSubmit   *struct {
			CookieName string `json:"cookie_name"`
			HeaderName string `json:"header_name"`
		} `json:"double_submit"`
	}
	if err := decodeStrict("csrf", raw, &c); err != nil {
		return err
	}
	if len(c.SafeMethods) == 0 {
		return httpx.Validation("invalid_plugin_config", "csrf.safe_methods must be non-empty")
	}
	for _, m := range c.SafeMethods {
		switch strings.ToUpper(strings.TrimSpace(m)) {
		case "GET", "HEAD", "OPTIONS", "TRACE":
		default:
			return httpx.Validation("invalid_plugin_config", fmt.Sprintf("csrf unsafe method %q in safe_methods", m))
		}
	}
	for _, o := range c.TrustedOrigins {
		if !isValidOrigin(o, false, false) {
			return httpx.Validation("invalid_plugin_config", fmt.Sprintf("csrf invalid trusted_origin %q", o))
		}
	}
	if c.DoubleSubmit != nil {
		if !isValidHeaderName(strings.TrimSpace(c.DoubleSubmit.CookieName)) || !isValidHeaderName(strings.TrimSpace(c.DoubleSubmit.HeaderName)) {
			return httpx.Validation("invalid_plugin_config", "csrf.double_submit cookie_name and header_name must be valid tokens")
		}
	}
	return nil
}

func validateHMACAuth(raw []byte, obj map[string]any) error {
	if err := requireKeys("hmac_auth", obj,
		"access_key_header", "signature_header", "signature_algorithm", "signature_encoding",
		"timestamp_header", "clock_skew_seconds", "signed_headers", "max_payload_hash",
		"content_sha256_header", "nonce_header", "enforce_nonce", "credentials",
	); err != nil {
		return err
	}
	var c struct {
		AccessKeyHeader     string   `json:"access_key_header"`
		SignatureHeader     string   `json:"signature_header"`
		SignatureAlgorithm  string   `json:"signature_algorithm"`
		SignatureEncoding   string   `json:"signature_encoding"`
		TimestampHeader     string   `json:"timestamp_header"`
		ClockSkewSeconds    uint64   `json:"clock_skew_seconds"`
		SignedHeaders       []string `json:"signed_headers"`
		MaxPayloadHash      uint64   `json:"max_payload_hash"`
		ContentSHA256Header string   `json:"content_sha256_header"`
		NonceHeader         string   `json:"nonce_header"`
		EnforceNonce        bool     `json:"enforce_nonce"`
		HideCredentials     bool     `json:"hide_credentials"`
		Credentials         []struct {
			AccessKeyID string  `json:"access_key_id"`
			SecretKey   string  `json:"secret_key"`
			ConsumerID  *string `json:"consumer_id"`
		} `json:"credentials"`
	}
	if err := decodeStrict("hmac_auth", raw, &c); err != nil {
		return err
	}
	for _, h := range []string{c.AccessKeyHeader, c.SignatureHeader, c.TimestampHeader, c.ContentSHA256Header, c.NonceHeader} {
		if !isValidHeaderName(strings.TrimSpace(h)) {
			return httpx.Validation("invalid_plugin_config", fmt.Sprintf("hmac_auth invalid header name %q", h))
		}
	}
	alg := strings.ToLower(strings.TrimSpace(c.SignatureAlgorithm))
	if alg != "hmac-sha256" && alg != "hmac-sha512" {
		return httpx.Validation("invalid_plugin_config", "hmac_auth.signature_algorithm must be hmac-sha256 or hmac-sha512")
	}
	enc := strings.ToLower(strings.TrimSpace(c.SignatureEncoding))
	if enc != "hex" && enc != "base64" {
		return httpx.Validation("invalid_plugin_config", "hmac_auth.signature_encoding must be hex or base64")
	}
	if c.ClockSkewSeconds < 1 || c.ClockSkewSeconds > 86400 {
		return httpx.Validation("invalid_plugin_config", "hmac_auth.clock_skew_seconds must be 1..86400")
	}
	if c.MaxPayloadHash > 134217728 {
		return httpx.Validation("invalid_plugin_config", "hmac_auth.max_payload_hash must be <= 134217728")
	}
	if len(c.SignedHeaders) == 0 {
		return httpx.Validation("invalid_plugin_config", "hmac_auth.signed_headers must be non-empty")
	}
	sigHdr := strings.ToLower(strings.TrimSpace(c.SignatureHeader))
	tsHdr := strings.ToLower(strings.TrimSpace(c.TimestampHeader))
	nonceHdr := strings.ToLower(strings.TrimSpace(c.NonceHeader))
	seen := map[string]struct{}{}
	hasTS, hasNonce := false, false
	for _, h := range c.SignedHeaders {
		lh := strings.ToLower(strings.TrimSpace(h))
		if !isValidHeaderName(lh) || lh == sigHdr {
			return httpx.Validation("invalid_plugin_config", fmt.Sprintf("hmac_auth invalid signed_header %q", h))
		}
		if _, dup := seen[lh]; dup {
			return httpx.Validation("invalid_plugin_config", fmt.Sprintf("hmac_auth duplicate signed_header %q", lh))
		}
		seen[lh] = struct{}{}
		if lh == tsHdr {
			hasTS = true
		}
		if lh == nonceHdr {
			hasNonce = true
		}
	}
	if !hasTS {
		return httpx.Validation("invalid_plugin_config", "hmac_auth.signed_headers must include timestamp_header")
	}
	if c.EnforceNonce && !hasNonce {
		return httpx.Validation("invalid_plugin_config", "hmac_auth.signed_headers must include nonce_header when enforce_nonce is true")
	}
	if len(c.Credentials) == 0 || len(c.Credentials) > 65535 {
		return httpx.Validation("invalid_plugin_config", "hmac_auth.credentials must have 1..65535 entries")
	}
	seenKey := map[string]struct{}{}
	for _, cred := range c.Credentials {
		id := strings.TrimSpace(cred.AccessKeyID)
		if id == "" || len(strings.TrimSpace(cred.SecretKey)) < 16 {
			return httpx.Validation("invalid_plugin_config", "hmac_auth credential requires non-empty access_key_id and secret_key >= 16 chars")
		}
		if _, dup := seenKey[id]; dup {
			return httpx.Validation("invalid_plugin_config", fmt.Sprintf("hmac_auth duplicate access_key_id %q", id))
		}
		seenKey[id] = struct{}{}
	}
	return nil
}

func validateOAuth2Introspection(raw []byte, obj map[string]any) error {
	if err := requireKeys("oauth2_introspection", obj,
		"etp_id", "token_headers", "token_cookies", "token_query_params",
		"token_type_hint", "cache_ttl_seconds", "negative_cache_ttl_seconds",
		"request_timeout_ms", "required_scopes", "claims_to_headers",
		"hide_credentials", "fallback_behavior",
	); err != nil {
		return err
	}
	var c struct {
		ETPID                   string   `json:"etp_id"`
		Path                    *string  `json:"path"`
		ClientID                *string  `json:"client_id"`
		ClientSecret            *string  `json:"client_secret"`
		AuthMethod              string   `json:"auth_method"`
		TokenHeaders            []string `json:"token_headers"`
		TokenCookies            []string `json:"token_cookies"`
		TokenQueryParams        []string `json:"token_query_params"`
		TokenTypeHint           string   `json:"token_type_hint"`
		CacheTTLSeconds         uint64   `json:"cache_ttl_seconds"`
		NegativeCacheTTLSeconds uint64   `json:"negative_cache_ttl_seconds"`
		RequestTimeoutMs        uint64   `json:"request_timeout_ms"`
		RequiredScopes          []string `json:"required_scopes"`
		ClaimsToHeaders         []struct {
			Claim  string `json:"claim"`
			Header string `json:"header"`
		} `json:"claims_to_headers"`
		HideCredentials  bool   `json:"hide_credentials"`
		FallbackBehavior string `json:"fallback_behavior"`
	}
	if err := decodeStrict("oauth2_introspection", raw, &c); err != nil {
		return err
	}
	if strings.TrimSpace(c.ETPID) == "" {
		return httpx.Validation("invalid_plugin_config", "oauth2_introspection.etp_id required")
	}
	if c.Path != nil {
		p := strings.TrimSpace(*c.Path)
		if p == "" || strings.HasPrefix(p, "http://") || strings.HasPrefix(p, "https://") || hasControlChar(p) || strings.ContainsAny(p, " \t") {
			return httpx.Validation("invalid_plugin_config", "oauth2_introspection.path must be a clean relative path")
		}
	}
	am := strings.TrimSpace(c.AuthMethod)
	if am != "" && am != "client_secret_basic" && am != "client_secret_post" && am != "none" {
		return httpx.Validation("invalid_plugin_config", "oauth2_introspection.auth_method invalid")
	}
	if len(c.TokenHeaders)+len(c.TokenCookies)+len(c.TokenQueryParams) == 0 {
		return httpx.Validation("invalid_plugin_config", "oauth2_introspection requires at least one token source")
	}
	if c.TokenTypeHint != "access_token" && c.TokenTypeHint != "refresh_token" && c.TokenTypeHint != "none" {
		return httpx.Validation("invalid_plugin_config", "oauth2_introspection.token_type_hint must be access_token, refresh_token, or none")
	}
	if c.CacheTTLSeconds > 86400 || c.NegativeCacheTTLSeconds > 86400 {
		return httpx.Validation("invalid_plugin_config", "oauth2_introspection cache TTL must be <= 86400")
	}
	if c.RequestTimeoutMs < 1 || c.RequestTimeoutMs > 60000 {
		return httpx.Validation("invalid_plugin_config", "oauth2_introspection.request_timeout_ms must be 1..60000")
	}
	if len(c.ClaimsToHeaders) > 64 {
		return httpx.Validation("invalid_plugin_config", "oauth2_introspection.claims_to_headers max 64 entries")
	}
	if c.FallbackBehavior != "reject" && c.FallbackBehavior != "allow" {
		return httpx.Validation("invalid_plugin_config", "oauth2_introspection.fallback_behavior must be reject or allow")
	}
	return nil
}

func validateAPIMetering(raw []byte) error {
	var c struct {
		AccountHeaders             *[]string `json:"account_headers"`
		AccountHeader              *string   `json:"account_header"`
		TierHeader                 *string   `json:"tier_header"`
		DefaultTier                *string   `json:"default_tier"`
		InitialBalanceMicroCredits *int64    `json:"initial_balance_micro_credits"`
		Tiers                      map[string]struct {
			Windows []struct {
				Name          *string `json:"name"`
				WindowSeconds *uint64 `json:"window_seconds"`
				Limit         *uint64 `json:"limit"`
				Algorithm     string  `json:"algorithm"`
			} `json:"windows"`
			CostPerReqMicroCredits uint64  `json:"cost_per_req_micro_credits"`
			ExhaustedAction        string  `json:"exhausted_action"`
			GraceEnabled           bool    `json:"grace_enabled"`
			GraceRequests          *uint64 `json:"grace_requests"`
		} `json:"tiers"`
		ETPID          *string `json:"etp_id"`
		SyncIntervalMs *uint64 `json:"sync_interval_ms"`
		KeyPrefix      *string `json:"key_prefix"`
		TaskWeight     *uint32 `json:"task_weight"`
	}
	if err := decodeStrict("api_metering", raw, &c); err != nil {
		return err
	}
	if c.AccountHeaders != nil && c.AccountHeader != nil {
		return httpx.Validation("invalid_plugin_config", "api_metering cannot set both account_headers and account_header")
	}
	if c.AccountHeaders != nil && len(*c.AccountHeaders) == 0 {
		return httpx.Validation("invalid_plugin_config", "api_metering.account_headers cannot be empty")
	}
	if c.SyncIntervalMs != nil && (*c.SyncIntervalMs < 1 || *c.SyncIntervalMs > 60000) {
		return httpx.Validation("invalid_plugin_config", "api_metering.sync_interval_ms must be 1..60000")
	}
	if c.ETPID != nil && c.TaskWeight != nil && *c.TaskWeight > 100 {
		return httpx.Validation("invalid_plugin_config", "api_metering.task_weight must be <= 100")
	}
	for tierName, tier := range c.Tiers {
		if strings.TrimSpace(tierName) == "" || hasControlChar(tierName) {
			return httpx.Validation("invalid_plugin_config", "api_metering invalid tier name")
		}
		if len(tier.Windows) > 4 {
			return httpx.Validation("invalid_plugin_config", fmt.Sprintf("api_metering tier %q max 4 windows", tierName))
		}
		for _, w := range tier.Windows {
			if w.WindowSeconds != nil && *w.WindowSeconds == 0 {
				return httpx.Validation("invalid_plugin_config", "api_metering window_seconds must be >= 1")
			}
		}
	}
	return nil
}

func validateJA4Filter(raw []byte) error {
	var c struct {
		Deny []string `json:"deny"`
	}
	if err := decodeStrict("ja4_filter", raw, &c); err != nil {
		return err
	}
	if len(c.Deny) == 0 {
		return httpx.Validation("invalid_plugin_config", "ja4_filter.deny must be non-empty")
	}
	for _, entry := range c.Deny {
		if !isValidJA4(entry) {
			return httpx.Validation("invalid_plugin_config", fmt.Sprintf("ja4_filter invalid JA4 entry %q", entry))
		}
	}
	return nil
}

var botWhenRequiredKeys = []string{
	"is_tls", "http_version_in", "method_in", "tls_version_in", "tls_alpn_in", "tls_alpn_not",
	"tls_has_sni", "tls_has_grease", "tls_has_cert_compress", "tls_has_alps",
	"tls_cipher_bucket_in", "tls_ext_bucket_in", "wire_pseudo_order_in", "wire_pseudo_order_not_in",
	"wire_odd_settings", "wire_no_rfc7540_priorities", "wire_init_window_in", "wire_conn_window_in",
	"ua_family_in", "ua_family_not_in", "ua_min_major", "ua_max_major",
	"headers_present", "headers_absent", "ja4_in", "ja4_not_in",
}

func validateBotDetection(raw []byte, obj map[string]any) error {
	if err := requireKeys("bot_detection", obj, "mode", "preset", "thresholds", "rules"); err != nil {
		return err
	}
	if thMap, ok := obj["thresholds"].(map[string]any); ok {
		if err := requireKeys("bot_detection.thresholds", thMap, "delay_score", "min_delay_ms", "max_delay_ms", "block_score"); err != nil {
			return err
		}
	}
	if escMap, ok := obj["escalation"].(map[string]any); ok {
		if err := requireKeys("bot_detection.escalation", escMap, "window_secs", "decay_secs", "max_entries", "strike_block_threshold"); err != nil {
			return err
		}
	}
	if rawRules, ok := obj["rules"].([]any); ok {
		for i, r := range rawRules {
			rm, ok := r.(map[string]any)
			if !ok {
				return httpx.Validation("invalid_plugin_config", fmt.Sprintf("bot_detection.rules[%d] must be object", i))
			}
			if wm, ok := rm["when"].(map[string]any); ok {
				if err := requireKeys(fmt.Sprintf("bot_detection.rules[%d].when", i), wm, botWhenRequiredKeys...); err != nil {
					return err
				}
			}
		}
	}
	var c struct {
		Mode       string `json:"mode"`
		Preset     string `json:"preset"`
		Thresholds struct {
			DelayScore *uint8  `json:"delay_score"`
			MinDelayMs *uint64 `json:"min_delay_ms"`
			MaxDelayMs *uint64 `json:"max_delay_ms"`
			BlockScore *uint8  `json:"block_score"`
		} `json:"thresholds"`
		Escalation *struct {
			WindowSecs           uint64 `json:"window_secs"`
			DecaySecs            uint64 `json:"decay_secs"`
			MaxEntries           uint64 `json:"max_entries"`
			StrikeBlockThreshold *uint8 `json:"strike_block_threshold"`
		} `json:"escalation"`
		Rules []struct {
			ID    string `json:"id"`
			Score uint8  `json:"score"`
			When  struct {
				IsTLS                  *bool     `json:"is_tls"`
				HTTPVersionIn          *[]string `json:"http_version_in"`
				MethodIn               *[]string `json:"method_in"`
				TLSVersionIn           *[]string `json:"tls_version_in"`
				TLSAlpnIn              *[]string `json:"tls_alpn_in"`
				TLSAlpnNot             *string   `json:"tls_alpn_not"`
				TLSHasSNI              *bool     `json:"tls_has_sni"`
				TLSHasGrease           *bool     `json:"tls_has_grease"`
				TLSHasCertCompress     *bool     `json:"tls_has_cert_compress"`
				TLSHasALPS             *bool     `json:"tls_has_alps"`
				TLSCipherBucketIn      *[]uint8  `json:"tls_cipher_bucket_in"`
				TLSExtBucketIn         *[]uint8  `json:"tls_ext_bucket_in"`
				WirePseudoOrderIn      *[]string `json:"wire_pseudo_order_in"`
				WirePseudoOrderNotIn   *[]string `json:"wire_pseudo_order_not_in"`
				WireOddSettings        *bool     `json:"wire_odd_settings"`
				WireNoRFC7540Prio      *bool     `json:"wire_no_rfc7540_priorities"`
				WireInitWindowIn       *[]string `json:"wire_init_window_in"`
				WireConnWindowIn       *[]string `json:"wire_conn_window_in"`
				UAFamilyIn             *[]string `json:"ua_family_in"`
				UAFamilyNotIn          *[]string `json:"ua_family_not_in"`
				UAMinMajor             *uint16   `json:"ua_min_major"`
				UAMaxMajor             *uint16   `json:"ua_max_major"`
				HeadersPresent         *[]string `json:"headers_present"`
				HeadersAbsent          *[]string `json:"headers_absent"`
				JA4In                  *[]string `json:"ja4_in"`
				JA4NotIn               *[]string `json:"ja4_not_in"`
			} `json:"when"`
		} `json:"rules"`
	}
	if err := decodeStrict("bot_detection", raw, &c); err != nil {
		return err
	}
	if c.Mode != "enforce" && c.Mode != "monitor" {
		return httpx.Validation("invalid_plugin_config", "bot_detection.mode must be enforce or monitor")
	}
	if c.Preset != "none" && c.Preset != "balanced_browser" && c.Preset != "strict_browser" {
		return httpx.Validation("invalid_plugin_config", "bot_detection.preset must be none, balanced_browser, or strict_browser")
	}
	if c.Preset == "none" && len(c.Rules) == 0 {
		return httpx.Validation("invalid_plugin_config", "bot_detection requires preset != none or non-empty rules")
	}
	th := c.Thresholds
	hasDelay := th.DelayScore != nil || th.MinDelayMs != nil || th.MaxDelayMs != nil
	if hasDelay && (th.DelayScore == nil || th.MinDelayMs == nil || th.MaxDelayMs == nil) {
		return httpx.Validation("invalid_plugin_config", "bot_detection.thresholds delay_score/min_delay_ms/max_delay_ms must be all set or all null")
	}
	if th.DelayScore == nil && th.BlockScore == nil {
		return httpx.Validation("invalid_plugin_config", "bot_detection.thresholds requires delay_score or block_score")
	}
	if th.BlockScore != nil && (*th.BlockScore < 1 || *th.BlockScore > 100) {
		return httpx.Validation("invalid_plugin_config", "bot_detection.thresholds.block_score must be 1..100")
	}
	if th.DelayScore != nil {
		if *th.DelayScore < 1 || *th.DelayScore > 100 {
			return httpx.Validation("invalid_plugin_config", "bot_detection.thresholds.delay_score must be 1..100")
		}
		if th.BlockScore != nil && *th.DelayScore >= *th.BlockScore {
			return httpx.Validation("invalid_plugin_config", "bot_detection.thresholds.delay_score must be < block_score")
		}
		if *th.MinDelayMs < 1 || *th.MinDelayMs > *th.MaxDelayMs || *th.MaxDelayMs > 10000 {
			return httpx.Validation("invalid_plugin_config", "bot_detection delay ms bounds invalid (1 <= min <= max <= 10000)")
		}
	}
	if c.Escalation != nil {
		if th.DelayScore == nil {
			return httpx.Validation("invalid_plugin_config", "bot_detection.escalation requires thresholds.delay_score")
		}
		if c.Escalation.WindowSecs < 1 || c.Escalation.WindowSecs > 3600 || c.Escalation.DecaySecs < 1 || c.Escalation.DecaySecs > c.Escalation.WindowSecs {
			return httpx.Validation("invalid_plugin_config", "bot_detection.escalation window/decay bounds invalid")
		}
		if c.Escalation.MaxEntries < 256 || c.Escalation.MaxEntries > 1048576 {
			return httpx.Validation("invalid_plugin_config", "bot_detection.escalation.max_entries must be 256..1048576")
		}
	}
	seenID := map[string]struct{}{}
	for _, r := range c.Rules {
		if strings.TrimSpace(r.ID) == "" || r.Score < 1 || r.Score > 100 {
			return httpx.Validation("invalid_plugin_config", "bot_detection rule requires non-empty id and score 1..100")
		}
		if _, dup := seenID[r.ID]; dup {
			return httpx.Validation("invalid_plugin_config", fmt.Sprintf("bot_detection duplicate rule id %q", r.ID))
		}
		seenID[r.ID] = struct{}{}
	}
	return nil
}

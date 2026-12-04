package plugin

import "testing"

func TestAll32PluginSchemas(t *testing.T) {
	validCases := map[string]map[string]any{
		"ip_filter": {
			"mode": "allow", "allow_cidrs": []string{"10.0.0.0/8"}, "deny_cidrs": []string{}, "client_ip_source": "peer_ip",
		},
		"cors_preflight": {
			"allowed_origins": []string{"https://app.example.com"}, "allowed_methods": []string{"GET", "POST"},
			"allowed_headers": []string{"authorization"}, "allow_credentials": true, "max_age_secs": 600,
		},
		"resource_limit": {"max_uri_length": 4096, "max_headers_count": 32},
		"waf_lite":       {"patterns": []string{"union select"}, "max_body_bytes": 4096},
		"method_filter":  {"allowed_methods": []string{"GET", "POST"}},
		"https_redirect": {"status_code": 308, "https_port": 443},
		"api_key_auth": {
			"mode": "local", "header_name": "x-api-key",
			"keys": []map[string]any{{"key": "secret-key-123"}},
		},
		"jwt_auth": {
			"mode": "internal", "algorithm": "HS256", "secret_key": "super-secret-signing-key",
			"token_sources": []map[string]any{{"type": "header", "name": "authorization", "prefix": "Bearer "}},
			"validate_exp": true, "clock_skew_secs": 30, "claims_to_headers": map[string]string{"sub": "x-user"},
			"assert_claims": map[string]string{}, "cache_ttl_secs": 300,
		},
		"rate_limit":      {"algorithm": "token_bucket", "rate_per_second": 50, "burst_capacity": 100},
		"header_mutation": {"set_headers": map[string]string{"x-gw": "aurora"}},
		"canary":          {"canary_upstream": "orders_v2", "ratio": 100, "hash_headers": []string{"x-user-id"}},
		"request_mirror":  {"endpoint": "http://10.0.0.50:8080/mirror", "sample_percent": 25.0},
		"url_rewrite":     {"path_prefix": []map[string]any{{"match_prefix": "/v1", "replace": "/v2"}}},
		"http_cache_lookup": {
			"zone": "edge_cache", "cacheable_methods": []string{"GET"}, "bypass_authenticated_requests": true,
			"key_headers": []string{"accept"}, "preferred_encodings": []string{"zstd", "gzip"},
			"max_memory_mb": 64, "default_ttl_secs": 60,
		},
		"fault_injection": {
			"delay": map[string]any{"enabled": true, "fixed_delay_ms": 50, "percentage": 10},
			"abort": map[string]any{"enabled": false, "http_status": 503, "percentage": 0},
		},
		"request_termination": {"status_code": 204},
		"csrf": {
			"safe_methods": []string{"GET", "HEAD"}, "trusted_origins": []string{"https://app.example.com"},
			"allow_same_site": true, "enforce_origin": true,
		},
		"hmac_auth": {
			"access_key_header": "x-key-id", "signature_header": "x-sig", "signature_algorithm": "hmac-sha256",
			"signature_encoding": "hex", "timestamp_header": "x-ts", "clock_skew_seconds": 300,
			"signed_headers": []string{"host", "x-ts"}, "max_payload_hash": 1048576,
			"content_sha256_header": "x-content-sha256", "nonce_header": "x-nonce", "enforce_nonce": false,
			"credentials": []map[string]any{{"access_key_id": "ak1", "secret_key": "0123456789abcdef0123456789abcdef"}},
		},
		"oauth2_introspection": {
			"etp_id": "idp-kc", "token_headers": []string{"authorization"}, "token_cookies": []string{},
			"token_query_params": []string{}, "token_type_hint": "access_token", "cache_ttl_seconds": 60,
			"negative_cache_ttl_seconds": 10, "request_timeout_ms": 2000, "required_scopes": []string{},
			"claims_to_headers": []map[string]any{}, "hide_credentials": true, "fallback_behavior": "reject",
		},
		"api_metering": {"default_tier": "free", "sync_interval_ms": 500},
		"ja4_filter":   {"deny": []string{"t13d1516h2_8daaf6152771_e5627efa2ab1"}},
		"bot_detection": {
			"mode": "enforce", "preset": "balanced_browser",
			"thresholds": map[string]any{"delay_score": 40, "min_delay_ms": 100, "max_delay_ms": 500, "block_score": 80},
			"rules":      []map[string]any{},
		},
		"security_headers": {
			"hsts": map[string]any{"enable": true, "max_age_secs": 31536000, "include_subdomains": true, "preload": false},
			"frame_options": "DENY", "content_type_nosniff": true, "referrer_policy": "strict-origin-when-cross-origin",
			"content_security_policy": nil, "permissions_policy": nil, "cross_origin_opener_policy": nil,
			"cross_origin_embedder_policy": nil, "cross_origin_resource_policy": nil,
			"cross_domain_policies": nil, "xss_protection": nil,
		},
		"cors": {"allow_origins": []string{"https://app.example.com"}, "expose_headers": []string{"x-req-id"}, "allow_credentials": true},
		"http_cache_store": {
			"zone": "edge_cache", "cacheable_status": []int{200}, "max_payload_bytes": 65536, "default_ttl_secs": 60,
			"respect_cache_control": true, "bypass_authenticated_requests": true,
			"key_headers": []string{"accept"}, "async_precompression": true, "max_memory_mb": 64,
		},
		"response_header_mutation": {"set_headers": map[string]string{"x-served-by": "aurora"}},
		"response_compression": {
			"algorithms": []string{"zstd", "gzip"}, "min_length_bytes": 256,
			"gzip_level": 6, "brotli_level": 4, "zstd_level": 3, "content_types": []string{"application/json"},
		},
		"openai_token_quota": {"mode": "local", "consumer_id_headers": []string{"x-tenant-id"}},
		"health_probe": {
			"listen": "0.0.0.0:9091", "liveness_path": "/healthz", "readiness_path": "/readyz",
			"check_interval_ms": 1000, "timeout_ms": 500,
		},
		"log_exporter": {
			"targets": []map[string]any{{"mode": "local", "target": "stdout", "format": "json", "flush_interval_ms": 500, "max_batch_size": 100}},
		},
		"metrics_exporter": {
			"targets": []map[string]any{{"mode": "push", "etp_id": "otlp-1", "etp_kind": "otlp", "interval_secs": 15}},
		},
		"trace_exporter": {
			"targets": []map[string]any{{"etp_id": "otlp-1", "etp_kind": "otlp", "service_name": "aurora"}},
		},
	}

	if len(validCases) != len(Catalog()) {
		t.Fatalf("test cases (%d) must cover every plugin in Catalog (%d)", len(validCases), len(Catalog()))
	}

	for kind, cfg := range validCases {
		if err := validateKindConfig(kind, cfg); err != nil {
			t.Errorf("expected valid config for %q, got error: %v", kind, err)
		}
	}

	// Spot-check strict rejections across phases
	invalidCases := []struct {
		kind string
		cfg  map[string]any
	}{
		{"ip_filter", map[string]any{"mode": "allow", "allow_cidrs": []string{}, "deny_cidrs": []string{}, "client_ip_source": "peer_ip"}},
		{"cors_preflight", map[string]any{"allowed_origins": []string{"*"}, "allowed_methods": []string{"GET"}, "allowed_headers": []string{}, "allow_credentials": true, "max_age_secs": 60}},
		{"https_redirect", map[string]any{"status_code": 200}},
		{"canary", map[string]any{"canary_upstream": "v2", "ratio": 1000, "hash_headers": []string{"x-id"}}},
		{"ja4_filter", map[string]any{"deny": []string{"not-a-ja4"}}},
		{"security_headers", map[string]any{"frame_options": "DENY"}},
		{"response_compression", map[string]any{"algorithms": []string{"gzip"}, "min_length_bytes": 10, "gzip_level": 6, "brotli_level": 4, "zstd_level": 3, "content_types": []string{"text/plain"}}},
		{"openai_token_quota", map[string]any{"mode": "distributed", "consumer_id_headers": []string{"x-id"}}},
		{"health_probe", map[string]any{"listen": "0.0.0.0:9091", "liveness_path": "/same", "readiness_path": "/same", "check_interval_ms": 1000, "timeout_ms": 500}},
		{"trace_exporter", map[string]any{"targets": []map[string]any{{"etp_id": "bad", "etp_kind": "kafka"}}}},
	}
	for _, tc := range invalidCases {
		if err := validateKindConfig(tc.kind, tc.cfg); err == nil {
			t.Errorf("expected rejection for invalid %q config: %+v", tc.kind, tc.cfg)
		}
	}
}

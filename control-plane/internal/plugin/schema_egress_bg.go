package plugin

import (
	"encoding/base64"
	"encoding/json"
	"fmt"
	"net/netip"
	"regexp"
	"strings"

	"github.com/phucle996/aurora-api-gateway/control-plane/internal/platform/httpx"
)

var (
	reLabelKey  = regexp.MustCompile(`^[A-Za-z_][A-Za-z0-9_]*$`)
	reTopicName = regexp.MustCompile(`^[A-Za-z0-9._-]{1,249}$`)
	reDBName    = regexp.MustCompile(`^[A-Za-z0-9_]+$`)
)

func validateEgressBackgroundKindConfig(kind string, raw []byte, obj map[string]any) error {
	switch kind {
	case "security_headers":
		return validateSecurityHeaders(raw, obj)
	case "cors":
		return validateCORS(raw, obj)
	case "http_cache_store":
		return validateHTTPCacheStore(raw, obj)
	case "response_header_mutation":
		return validateResponseHeaderMutation(raw)
	case "response_compression":
		return validateResponseCompression(raw, obj)
	case "openai_token_quota":
		return validateOpenAITokenQuota(raw, obj)
	case "health_probe":
		return validateHealthProbe(raw, obj)
	case "log_exporter":
		return validateLogExporter(raw, obj)
	case "metrics_exporter":
		return validateMetricsExporter(raw, obj)
	case "trace_exporter":
		return validateTraceExporter(raw, obj)
	default:
		return errUnhandledKind
	}
}

func validateSecurityHeaders(raw []byte, obj map[string]any) error {
	if err := requireKeys("security_headers", obj,
		"hsts", "frame_options", "content_type_nosniff", "referrer_policy",
		"content_security_policy", "permissions_policy", "cross_origin_opener_policy",
		"cross_origin_embedder_policy", "cross_origin_resource_policy",
		"cross_domain_policies", "xss_protection",
	); err != nil {
		return err
	}
	if hstsMap, ok := obj["hsts"].(map[string]any); ok {
		if err := requireKeys("security_headers.hsts", hstsMap, "enable", "max_age_secs", "include_subdomains", "preload"); err != nil {
			return err
		}
	}
	var c struct {
		HSTS struct {
			Enable            bool   `json:"enable"`
			MaxAgeSecs        uint64 `json:"max_age_secs"`
			IncludeSubdomains bool   `json:"include_subdomains"`
			Preload           bool   `json:"preload"`
		} `json:"hsts"`
		FrameOptions              string  `json:"frame_options"`
		ContentTypeNosniff        bool    `json:"content_type_nosniff"`
		ReferrerPolicy            string  `json:"referrer_policy"`
		ContentSecurityPolicy     *string `json:"content_security_policy"`
		PermissionsPolicy         *string `json:"permissions_policy"`
		CrossOriginOpenerPolicy   *string `json:"cross_origin_opener_policy"`
		CrossOriginEmbedderPolicy *string `json:"cross_origin_embedder_policy"`
		CrossOriginResourcePolicy *string `json:"cross_origin_resource_policy"`
		CrossDomainPolicies       *string `json:"cross_domain_policies"`
		XSSProtection             *string `json:"xss_protection"`
	}
	if err := decodeStrict("security_headers", raw, &c); err != nil {
		return err
	}
	if c.HSTS.Enable && c.HSTS.MaxAgeSecs == 0 {
		return httpx.Validation("invalid_plugin_config", "security_headers.hsts.max_age_secs must be > 0 when enabled")
	}
	switch strings.ToUpper(strings.TrimSpace(c.FrameOptions)) {
	case "DENY", "SAMEORIGIN", "NONE":
	default:
		return httpx.Validation("invalid_plugin_config", "security_headers.frame_options must be DENY, SAMEORIGIN, or none")
	}
	switch strings.ToLower(strings.TrimSpace(c.ReferrerPolicy)) {
	case "no-referrer", "no-referrer-when-downgrade", "origin", "origin-when-cross-origin",
		"same-origin", "strict-origin", "strict-origin-when-cross-origin", "unsafe-url", "none":
	default:
		return httpx.Validation("invalid_plugin_config", "security_headers.referrer_policy invalid")
	}
	if c.ContentSecurityPolicy != nil && !strings.EqualFold(*c.ContentSecurityPolicy, "none") && (strings.TrimSpace(*c.ContentSecurityPolicy) == "" || !isValidHeaderValue(*c.ContentSecurityPolicy)) {
		return httpx.Validation("invalid_plugin_config", "security_headers.content_security_policy invalid")
	}
	if c.PermissionsPolicy != nil && !strings.EqualFold(*c.PermissionsPolicy, "none") && (strings.TrimSpace(*c.PermissionsPolicy) == "" || !isValidHeaderValue(*c.PermissionsPolicy)) {
		return httpx.Validation("invalid_plugin_config", "security_headers.permissions_policy invalid")
	}
	if c.CrossOriginOpenerPolicy != nil {
		switch strings.ToLower(strings.TrimSpace(*c.CrossOriginOpenerPolicy)) {
		case "same-origin", "same-origin-allow-popups", "unsafe-none", "none":
		default:
			return httpx.Validation("invalid_plugin_config", "security_headers.cross_origin_opener_policy invalid")
		}
	}
	if c.CrossOriginEmbedderPolicy != nil {
		switch strings.ToLower(strings.TrimSpace(*c.CrossOriginEmbedderPolicy)) {
		case "require-corp", "credentialless", "unsafe-none", "none":
		default:
			return httpx.Validation("invalid_plugin_config", "security_headers.cross_origin_embedder_policy invalid")
		}
	}
	if c.CrossOriginResourcePolicy != nil {
		switch strings.ToLower(strings.TrimSpace(*c.CrossOriginResourcePolicy)) {
		case "same-origin", "same-site", "cross-origin", "none":
		default:
			return httpx.Validation("invalid_plugin_config", "security_headers.cross_origin_resource_policy invalid")
		}
	}
	if c.CrossDomainPolicies != nil {
		switch strings.ToLower(strings.TrimSpace(*c.CrossDomainPolicies)) {
		case "none", "master-only", "by-content-type", "by-ftp-filename", "all":
		default:
			return httpx.Validation("invalid_plugin_config", "security_headers.cross_domain_policies invalid")
		}
	}
	if c.XSSProtection != nil {
		v := strings.TrimSpace(*c.XSSProtection)
		if !strings.EqualFold(v, "none") && v != "0" && v != "1" && v != "1; mode=block" {
			return httpx.Validation("invalid_plugin_config", "security_headers.xss_protection must be none, 0, 1, or '1; mode=block'")
		}
	}
	return nil
}

func validateCORS(raw []byte, obj map[string]any) error {
	if err := requireKeys("cors", obj, "allow_origins", "expose_headers", "allow_credentials"); err != nil {
		return err
	}
	var c struct {
		AllowOrigins     []string `json:"allow_origins"`
		ExposeHeaders    []string `json:"expose_headers"`
		AllowCredentials bool     `json:"allow_credentials"`
	}
	if err := decodeStrict("cors", raw, &c); err != nil {
		return err
	}
	if len(c.AllowOrigins) == 0 {
		return httpx.Validation("invalid_plugin_config", "cors.allow_origins must be non-empty")
	}
	for _, o := range c.AllowOrigins {
		if !isValidOrigin(o, !c.AllowCredentials, !c.AllowCredentials) {
			return httpx.Validation("invalid_plugin_config", fmt.Sprintf("cors invalid allow_origin %q", o))
		}
	}
	for _, h := range c.ExposeHeaders {
		th := strings.TrimSpace(h)
		if th == "*" {
			if c.AllowCredentials {
				return httpx.Validation("invalid_plugin_config", "cors expose_headers '*' forbidden when allow_credentials=true")
			}
			continue
		}
		if !isValidHeaderName(th) {
			return httpx.Validation("invalid_plugin_config", fmt.Sprintf("cors invalid expose_header %q", h))
		}
	}
	return nil
}

func validateHTTPCacheStore(raw []byte, obj map[string]any) error {
	if err := requireKeys("http_cache_store", obj,
		"zone", "cacheable_status", "max_payload_bytes", "default_ttl_secs",
		"respect_cache_control", "bypass_authenticated_requests",
		"key_headers", "async_precompression", "max_memory_mb",
	); err != nil {
		return err
	}
	var c struct {
		Zone                        string   `json:"zone"`
		CacheableMethods            []string `json:"cacheable_methods"`
		CacheableStatus             []uint16 `json:"cacheable_status"`
		MaxPayloadBytes             uint64   `json:"max_payload_bytes"`
		DefaultTTLSecs              uint64   `json:"default_ttl_secs"`
		RespectCacheControl         bool     `json:"respect_cache_control"`
		BypassAuthenticatedRequests bool     `json:"bypass_authenticated_requests"`
		KeyHeaders                  []string `json:"key_headers"`
		AsyncPrecompression         bool     `json:"async_precompression"`
		MaxMemoryMB                 uint64   `json:"max_memory_mb"`
	}
	if err := decodeStrict("http_cache_store", raw, &c); err != nil {
		return err
	}
	if !isValidZoneName(strings.TrimSpace(c.Zone)) {
		return httpx.Validation("invalid_plugin_config", "http_cache_store.zone must match ^[A-Za-z0-9_-]+$")
	}
	for _, m := range c.CacheableMethods {
		um := strings.ToUpper(strings.TrimSpace(m))
		if um != "GET" && um != "HEAD" {
			return httpx.Validation("invalid_plugin_config", "http_cache_store.cacheable_methods only supports GET and HEAD")
		}
	}
	if len(c.CacheableStatus) == 0 {
		return httpx.Validation("invalid_plugin_config", "http_cache_store.cacheable_status must be non-empty")
	}
	for _, st := range c.CacheableStatus {
		if st < 200 || st > 599 {
			return httpx.Validation("invalid_plugin_config", "http_cache_store.cacheable_status entries must be 200..599")
		}
	}
	if c.MaxPayloadBytes < 1 || c.MaxPayloadBytes > 2097152 {
		return httpx.Validation("invalid_plugin_config", "http_cache_store.max_payload_bytes must be 1..2097152")
	}
	if c.DefaultTTLSecs < 1 || c.DefaultTTLSecs > 31536000 {
		return httpx.Validation("invalid_plugin_config", "http_cache_store.default_ttl_secs must be 1..31536000")
	}
	if c.MaxMemoryMB < 1 {
		return httpx.Validation("invalid_plugin_config", "http_cache_store.max_memory_mb must be >= 1")
	}
	for _, h := range c.KeyHeaders {
		if !isValidHeaderName(strings.TrimSpace(h)) {
			return httpx.Validation("invalid_plugin_config", fmt.Sprintf("http_cache_store invalid key_header %q", h))
		}
	}
	return nil
}

func validateResponseHeaderMutation(raw []byte) error {
	var c struct {
		RemoveHeaders []string          `json:"remove_headers"`
		SetHeaders    map[string]string `json:"set_headers"`
		AppendHeaders map[string]string `json:"append_headers"`
		SetIfMissing  map[string]string `json:"set_if_missing"`
	}
	if err := decodeStrict("response_header_mutation", raw, &c); err != nil {
		return err
	}
	if len(c.RemoveHeaders)+len(c.SetHeaders)+len(c.AppendHeaders)+len(c.SetIfMissing) == 0 {
		return httpx.Validation("invalid_plugin_config", "response_header_mutation must declare at least one rule")
	}
	checkName := func(h string) error {
		lh := strings.ToLower(strings.TrimSpace(h))
		if !isValidHeaderName(lh) || isHopByHopHeader(lh) {
			return httpx.Validation("invalid_plugin_config", fmt.Sprintf("response_header_mutation invalid/forbidden header %q", h))
		}
		return nil
	}
	for _, h := range c.RemoveHeaders {
		if err := checkName(h); err != nil {
			return err
		}
	}
	for _, m := range []map[string]string{c.SetHeaders, c.AppendHeaders, c.SetIfMissing} {
		for k, v := range m {
			if err := checkName(k); err != nil {
				return err
			}
			if !isValidHeaderValue(v) {
				return httpx.Validation("invalid_plugin_config", fmt.Sprintf("response_header_mutation invalid value for %q", k))
			}
		}
	}
	return nil
}

func validateResponseCompression(raw []byte, obj map[string]any) error {
	if err := requireKeys("response_compression", obj, "algorithms", "min_length_bytes", "gzip_level", "brotli_level", "zstd_level", "content_types"); err != nil {
		return err
	}
	var c struct {
		Algorithms     []string `json:"algorithms"`
		MinLengthBytes uint64   `json:"min_length_bytes"`
		GzipLevel      uint32   `json:"gzip_level"`
		BrotliLevel    uint32   `json:"brotli_level"`
		ZstdLevel      int32    `json:"zstd_level"`
		ZstdDict       *string  `json:"zstd_dict"`
		ContentTypes   []string `json:"content_types"`
	}
	if err := decodeStrict("response_compression", raw, &c); err != nil {
		return err
	}
	if len(c.Algorithms) == 0 {
		return httpx.Validation("invalid_plugin_config", "response_compression.algorithms must be non-empty")
	}
	for _, a := range c.Algorithms {
		switch strings.ToLower(strings.TrimSpace(a)) {
		case "zstd", "br", "brotli", "gzip", "x-gzip", "deflate":
		default:
			return httpx.Validation("invalid_plugin_config", fmt.Sprintf("response_compression unsupported algorithm %q", a))
		}
	}
	if c.MinLengthBytes < 64 || c.MinLengthBytes > 10485760 {
		return httpx.Validation("invalid_plugin_config", "response_compression.min_length_bytes must be 64..10485760")
	}
	if c.GzipLevel < 1 || c.GzipLevel > 9 {
		return httpx.Validation("invalid_plugin_config", "response_compression.gzip_level must be 1..9")
	}
	if c.BrotliLevel > 11 {
		return httpx.Validation("invalid_plugin_config", "response_compression.brotli_level must be 0..11")
	}
	if c.ZstdLevel < 1 || c.ZstdLevel > 22 {
		return httpx.Validation("invalid_plugin_config", "response_compression.zstd_level must be 1..22")
	}
	if c.ZstdDict != nil && strings.TrimSpace(*c.ZstdDict) != "" {
		d := strings.TrimSpace(*c.ZstdDict)
		if d != "common_json_rest" && d != "built-in:common_json_rest" && d != "default" {
			if _, err := base64.StdEncoding.DecodeString(d); err != nil {
				return httpx.Validation("invalid_plugin_config", "response_compression.zstd_dict must be built-in alias or valid base64")
			}
		}
	}
	if len(c.ContentTypes) == 0 {
		return httpx.Validation("invalid_plugin_config", "response_compression.content_types must be non-empty")
	}
	for _, ct := range c.ContentTypes {
		if !strings.Contains(strings.TrimSpace(ct), "/") {
			return httpx.Validation("invalid_plugin_config", fmt.Sprintf("response_compression invalid content_type %q", ct))
		}
	}
	return nil
}

func validateOpenAITokenQuota(raw []byte, obj map[string]any) error {
	if err := requireKeys("openai_token_quota", obj, "consumer_id_headers"); err != nil {
		return err
	}
	var c struct {
		Mode              string   `json:"mode"`
		ConsumerIDHeaders []string `json:"consumer_id_headers"`
		LedgerSlots       *uint64  `json:"ledger_slots"`
		LocalDefaultQuota int64    `json:"local_default_quota"`
		ETPID             *string  `json:"etp_id"`
		MicroQuotaBatch   *uint64  `json:"micro_quota_batch"`
		BatchUsers        *uint64  `json:"batch_users"`
		RefillWatermark   int64    `json:"refill_watermark"`
		SyncIntervalMs    *uint64  `json:"sync_interval_ms"`
		ShadowWeight      *uint32  `json:"shadow_weight"`
	}
	if err := decodeStrict("openai_token_quota", raw, &c); err != nil {
		return err
	}
	mode := c.Mode
	if mode == "" {
		mode = "local"
	}
	if mode != "local" && mode != "distributed" {
		return httpx.Validation("invalid_plugin_config", "openai_token_quota.mode must be local or distributed")
	}
	if len(c.ConsumerIDHeaders) == 0 {
		return httpx.Validation("invalid_plugin_config", "openai_token_quota.consumer_id_headers must be non-empty")
	}
	for _, h := range c.ConsumerIDHeaders {
		if !isValidHeaderName(strings.TrimSpace(h)) {
			return httpx.Validation("invalid_plugin_config", fmt.Sprintf("openai_token_quota invalid header %q", h))
		}
	}
	if c.LedgerSlots != nil && (*c.LedgerSlots < 64 || *c.LedgerSlots > 1048576) {
		return httpx.Validation("invalid_plugin_config", "openai_token_quota.ledger_slots must be 64..1048576")
	}
	if c.ShadowWeight != nil && (*c.ShadowWeight < 1 || *c.ShadowWeight > 100) {
		return httpx.Validation("invalid_plugin_config", "openai_token_quota.shadow_weight must be 1..100")
	}
	if mode == "distributed" {
		if c.ETPID == nil || strings.TrimSpace(*c.ETPID) == "" {
			return httpx.Validation("invalid_plugin_config", "openai_token_quota mode='distributed' requires etp_id")
		}
		if c.MicroQuotaBatch != nil && *c.MicroQuotaBatch == 0 {
			return httpx.Validation("invalid_plugin_config", "openai_token_quota.micro_quota_batch must be > 0")
		}
		if c.BatchUsers != nil && (*c.BatchUsers < 1 || *c.BatchUsers > 512) {
			return httpx.Validation("invalid_plugin_config", "openai_token_quota.batch_users must be 1..512")
		}
		if c.SyncIntervalMs != nil && *c.SyncIntervalMs < 50 {
			return httpx.Validation("invalid_plugin_config", "openai_token_quota.sync_interval_ms must be >= 50")
		}
	}
	return nil
}

func validateHealthProbe(raw []byte, obj map[string]any) error {
	if err := requireKeys("health_probe", obj, "listen", "liveness_path", "readiness_path", "check_interval_ms", "timeout_ms"); err != nil {
		return err
	}
	var c struct {
		Listen          string `json:"listen"`
		LivenessPath    string `json:"liveness_path"`
		ReadinessPath   string `json:"readiness_path"`
		CheckIntervalMs uint64 `json:"check_interval_ms"`
		TimeoutMs       uint64 `json:"timeout_ms"`
	}
	if err := decodeStrict("health_probe", raw, &c); err != nil {
		return err
	}
	if _, err := netip.ParseAddrPort(strings.TrimSpace(c.Listen)); err != nil {
		return httpx.Validation("invalid_plugin_config", fmt.Sprintf("health_probe.listen %q must be valid IP:PORT", c.Listen))
	}
	lp := strings.TrimSpace(c.LivenessPath)
	rp := strings.TrimSpace(c.ReadinessPath)
	if !strings.HasPrefix(lp, "/") || strings.ContainsAny(lp, " \t?") || !strings.HasPrefix(rp, "/") || strings.ContainsAny(rp, " \t?") {
		return httpx.Validation("invalid_plugin_config", "health_probe paths must start with '/' without whitespace or '?'")
	}
	if lp == rp {
		return httpx.Validation("invalid_plugin_config", "health_probe liveness_path and readiness_path must be distinct")
	}
	if c.CheckIntervalMs < 100 || c.CheckIntervalMs > 60000 {
		return httpx.Validation("invalid_plugin_config", "health_probe.check_interval_ms must be 100..60000")
	}
	if c.TimeoutMs < 100 || c.TimeoutMs > 30000 || c.TimeoutMs > c.CheckIntervalMs {
		return httpx.Validation("invalid_plugin_config", "health_probe.timeout_ms must be 100..30000 and <= check_interval_ms")
	}
	return nil
}

func validateLogExporter(raw []byte, obj map[string]any) error {
	if err := requireKeys("log_exporter", obj, "targets"); err != nil {
		return err
	}
	var c struct {
		Targets []json.RawMessage `json:"targets"`
	}
	if err := decodeRelaxed("log_exporter", raw, &c); err != nil {
		return err
	}
	if len(c.Targets) == 0 {
		return httpx.Validation("invalid_plugin_config", "log_exporter.targets must be non-empty")
	}
	for i, tr := range c.Targets {
		var m map[string]any
		if err := decodeRelaxed("log_exporter", tr, &m); err != nil {
			return err
		}
		mode, _ := m["mode"].(string)
		switch mode {
		case "local":
			if err := requireKeys(fmt.Sprintf("log_exporter.targets[%d]", i), m, "target", "format", "flush_interval_ms", "max_batch_size"); err != nil {
				return err
			}
			var t struct {
				Target          string `json:"target"`
				Format          string `json:"format"`
				FlushIntervalMs uint64 `json:"flush_interval_ms"`
				MaxBatchSize    uint64 `json:"max_batch_size"`
			}
			if err := decodeRelaxed("log_exporter", tr, &t); err != nil {
				return err
			}
			tgt := strings.TrimSpace(t.Target)
			if tgt != "stdout" && tgt != "stderr" && !strings.HasPrefix(tgt, "/") {
				return httpx.Validation("invalid_plugin_config", "log_exporter local target must be stdout, stderr, or absolute path")
			}
			if t.Format != "text" && t.Format != "json" && t.Format != "clf" {
				return httpx.Validation("invalid_plugin_config", "log_exporter local format must be text, json, or clf")
			}
			if t.FlushIntervalMs < 50 || t.FlushIntervalMs > 60000 || t.MaxBatchSize < 1 || t.MaxBatchSize > 10000 {
				return httpx.Validation("invalid_plugin_config", "log_exporter local flush/batch bounds invalid")
			}
		case "etp":
			var t struct {
				ETPID             string            `json:"etp_id"`
				FlushIntervalMs   *uint64           `json:"flush_interval_ms"`
				MaxBatchSize      *uint64           `json:"max_batch_size"`
				MaxDrainBatches   *uint64           `json:"max_drain_batches"`
				RequestTimeoutMs  *uint64           `json:"request_timeout_ms"`
				MetadataRefreshMs *uint64           `json:"metadata_refresh_ms"`
				Database          *string           `json:"database"`
				Topic             *string           `json:"topic"`
				Prefix            *string           `json:"prefix"`
				Labels            map[string]string `json:"labels"`
			}
			if err := decodeRelaxed("log_exporter", tr, &t); err != nil {
				return err
			}
			if strings.TrimSpace(t.ETPID) == "" {
				return httpx.Validation("invalid_plugin_config", "log_exporter etp target requires etp_id")
			}
			if t.FlushIntervalMs != nil && (*t.FlushIntervalMs < 10 || *t.FlushIntervalMs > 600000) {
				return httpx.Validation("invalid_plugin_config", "log_exporter.flush_interval_ms must be 10..600000")
			}
			if t.MaxBatchSize != nil && (*t.MaxBatchSize < 1 || *t.MaxBatchSize > 50000) {
				return httpx.Validation("invalid_plugin_config", "log_exporter.max_batch_size must be 1..50000")
			}
			if t.MaxDrainBatches != nil && (*t.MaxDrainBatches < 1 || *t.MaxDrainBatches > 4096) {
				return httpx.Validation("invalid_plugin_config", "log_exporter.max_drain_batches must be 1..4096")
			}
			if t.RequestTimeoutMs != nil && (*t.RequestTimeoutMs < 100 || *t.RequestTimeoutMs > 120000) {
				return httpx.Validation("invalid_plugin_config", "log_exporter.request_timeout_ms must be 100..120000")
			}
			if t.MetadataRefreshMs != nil && (*t.MetadataRefreshMs < 1000 || *t.MetadataRefreshMs > 3600000) {
				return httpx.Validation("invalid_plugin_config", "log_exporter.metadata_refresh_ms must be 1000..3600000")
			}
			if t.Database != nil && *t.Database != "" && !reDBName.MatchString(*t.Database) {
				return httpx.Validation("invalid_plugin_config", "log_exporter.database must match ^[A-Za-z0-9_]+$")
			}
			if t.Topic != nil && (*t.Topic == "." || *t.Topic == ".." || !reTopicName.MatchString(*t.Topic)) {
				return httpx.Validation("invalid_plugin_config", "log_exporter.topic invalid")
			}
			if t.Prefix != nil && strings.Contains(*t.Prefix, "..") {
				return httpx.Validation("invalid_plugin_config", "log_exporter.prefix cannot contain '..'")
			}
			for lk, lv := range t.Labels {
				if !reLabelKey.MatchString(lk) || strings.TrimSpace(lv) == "" {
					return httpx.Validation("invalid_plugin_config", fmt.Sprintf("log_exporter invalid label %q", lk))
				}
			}
		default:
			return httpx.Validation("invalid_plugin_config", fmt.Sprintf("log_exporter.targets[%d].mode must be local or etp", i))
		}
	}
	return nil
}

func validateMetricsExporter(raw []byte, obj map[string]any) error {
	if err := requireKeys("metrics_exporter", obj, "targets"); err != nil {
		return err
	}
	var c struct {
		Targets []json.RawMessage `json:"targets"`
	}
	if err := decodeRelaxed("metrics_exporter", raw, &c); err != nil {
		return err
	}
	if len(c.Targets) == 0 {
		return httpx.Validation("invalid_plugin_config", "metrics_exporter.targets must be non-empty")
	}
	for i, tr := range c.Targets {
		var m map[string]any
		if err := decodeRelaxed("metrics_exporter", tr, &m); err != nil {
			return err
		}
		mode, _ := m["mode"].(string)
		switch mode {
		case "pull":
			if err := requireKeys(fmt.Sprintf("metrics_exporter.targets[%d]", i), m, "listen", "path", "protocol", "scrape", "tls", "cors", "auth"); err != nil {
				return err
			}
			var t struct {
				Listen   string `json:"listen"`
				Path     string `json:"path"`
				Protocol string `json:"protocol"`
				Scrape   struct {
					TimeoutMs       uint64 `json:"timeout_ms"`
					MaxConcurrency  uint64 `json:"max_concurrency"`
					MaxBufferSizeKB uint64 `json:"max_buffer_size_kb"`
				} `json:"scrape"`
				TLS struct {
					Mode         string  `json:"mode"`
					CertFile     *string `json:"cert_file"`
					KeyFile      *string `json:"key_file"`
					ClientCAFile *string `json:"client_ca_file"`
				} `json:"tls"`
				CORS struct {
					Enabled      bool     `json:"enabled"`
					AllowOrigins []string `json:"allow_origins"`
				} `json:"cors"`
				Auth struct {
					Mode     string  `json:"mode"`
					Token    *string `json:"token"`
					Username *string `json:"username"`
					Password *string `json:"password"`
				} `json:"auth"`
			}
			if err := decodeRelaxed("metrics_exporter", tr, &t); err != nil {
				return err
			}
			if _, err := netip.ParseAddrPort(strings.TrimSpace(t.Listen)); err != nil {
				return httpx.Validation("invalid_plugin_config", "metrics_exporter pull.listen must be valid IP:PORT")
			}
			if !strings.HasPrefix(t.Path, "/") {
				return httpx.Validation("invalid_plugin_config", "metrics_exporter pull.path must start with '/'")
			}
			if t.Protocol != "http" && t.Protocol != "https" {
				return httpx.Validation("invalid_plugin_config", "metrics_exporter pull.protocol must be http or https")
			}
			if t.Protocol == "https" && t.TLS.Mode == "none" {
				return httpx.Validation("invalid_plugin_config", "metrics_exporter https requires tls.mode != none")
			}
			if t.Protocol == "http" && t.TLS.Mode != "none" {
				return httpx.Validation("invalid_plugin_config", "metrics_exporter http forbids tls.mode != none")
			}
			if t.Scrape.TimeoutMs < 100 || t.Scrape.TimeoutMs > 120000 || t.Scrape.MaxConcurrency < 1 || t.Scrape.MaxConcurrency > 1024 || t.Scrape.MaxBufferSizeKB < 8 || t.Scrape.MaxBufferSizeKB > 4096 {
				return httpx.Validation("invalid_plugin_config", "metrics_exporter scrape bounds invalid")
			}
			if t.CORS.Enabled && len(t.CORS.AllowOrigins) == 0 {
				return httpx.Validation("invalid_plugin_config", "metrics_exporter cors.enabled requires non-empty allow_origins")
			}
			switch t.Auth.Mode {
			case "none":
			case "bearer":
				if t.Auth.Token == nil || strings.TrimSpace(*t.Auth.Token) == "" {
					return httpx.Validation("invalid_plugin_config", "metrics_exporter auth.mode='bearer' requires token")
				}
			case "basic":
				if t.Auth.Username == nil || t.Auth.Password == nil || strings.TrimSpace(*t.Auth.Username) == "" || *t.Auth.Password == "" {
					return httpx.Validation("invalid_plugin_config", "metrics_exporter auth.mode='basic' requires username and password")
				}
			default:
				return httpx.Validation("invalid_plugin_config", "metrics_exporter auth.mode must be none, bearer, or basic")
			}
		case "push":
			var t struct {
				ETPID            string  `json:"etp_id"`
				ETPKind          *string `json:"etp_kind"`
				IntervalSecs     *uint64 `json:"interval_secs"`
				RequestTimeoutMs *uint64 `json:"request_timeout_ms"`
				Dialect          *string `json:"dialect"`
				MaxPacketSize    *uint64 `json:"max_packet_size"`
			}
			if err := decodeRelaxed("metrics_exporter", tr, &t); err != nil {
				return err
			}
			if strings.TrimSpace(t.ETPID) == "" {
				return httpx.Validation("invalid_plugin_config", "metrics_exporter push target requires etp_id")
			}
			if t.ETPKind != nil && *t.ETPKind != "" && *t.ETPKind != "otlp" && *t.ETPKind != "statsd" {
				return httpx.Validation("invalid_plugin_config", "metrics_exporter push etp_kind must be otlp or statsd")
			}
			if t.IntervalSecs != nil && (*t.IntervalSecs < 1 || *t.IntervalSecs > 3600) {
				return httpx.Validation("invalid_plugin_config", "metrics_exporter.interval_secs must be 1..3600")
			}
			if t.RequestTimeoutMs != nil && (*t.RequestTimeoutMs < 100 || *t.RequestTimeoutMs > 60000) {
				return httpx.Validation("invalid_plugin_config", "metrics_exporter.request_timeout_ms must be 100..60000")
			}
			if t.Dialect != nil && *t.Dialect != "" && *t.Dialect != "dogstatsd" && *t.Dialect != "standard" {
				return httpx.Validation("invalid_plugin_config", "metrics_exporter.dialect must be dogstatsd or standard")
			}
			if t.MaxPacketSize != nil && (*t.MaxPacketSize < 256 || *t.MaxPacketSize > 65507) {
				return httpx.Validation("invalid_plugin_config", "metrics_exporter.max_packet_size must be 256..65507")
			}
		default:
			return httpx.Validation("invalid_plugin_config", fmt.Sprintf("metrics_exporter.targets[%d].mode must be pull or push", i))
		}
	}
	return nil
}

func validateTraceExporter(raw []byte, obj map[string]any) error {
	if err := requireKeys("trace_exporter", obj, "targets"); err != nil {
		return err
	}
	var c struct {
		Targets []struct {
			ETPID            string  `json:"etp_id"`
			ETPKind          *string `json:"etp_kind"`
			ServiceName      *string `json:"service_name"`
			FlushIntervalMs  *uint64 `json:"flush_interval_ms"`
			MaxBatchSize     *uint64 `json:"max_batch_size"`
			RequestTimeoutMs *uint64 `json:"request_timeout_ms"`
		} `json:"targets"`
	}
	if err := decodeStrict("trace_exporter", raw, &c); err != nil {
		return err
	}
	if len(c.Targets) == 0 {
		return httpx.Validation("invalid_plugin_config", "trace_exporter.targets must be non-empty")
	}
	for _, t := range c.Targets {
		if strings.TrimSpace(t.ETPID) == "" {
			return httpx.Validation("invalid_plugin_config", "trace_exporter target requires etp_id")
		}
		if t.ETPKind != nil && !strings.EqualFold(strings.TrimSpace(*t.ETPKind), "otlp") {
			return httpx.Validation("invalid_plugin_config", "trace_exporter target etp_kind must be otlp")
		}
		if t.ServiceName != nil && strings.TrimSpace(*t.ServiceName) == "" {
			return httpx.Validation("invalid_plugin_config", "trace_exporter.service_name cannot be empty")
		}
		if t.FlushIntervalMs != nil && (*t.FlushIntervalMs < 10 || *t.FlushIntervalMs > 60000) {
			return httpx.Validation("invalid_plugin_config", "trace_exporter.flush_interval_ms must be 10..60000")
		}
		if t.MaxBatchSize != nil && (*t.MaxBatchSize < 1 || *t.MaxBatchSize > 10000) {
			return httpx.Validation("invalid_plugin_config", "trace_exporter.max_batch_size must be 1..10000")
		}
		if t.RequestTimeoutMs != nil && (*t.RequestTimeoutMs < 100 || *t.RequestTimeoutMs > 60000) {
			return httpx.Validation("invalid_plugin_config", "trace_exporter.request_timeout_ms must be 100..60000")
		}
	}
	return nil
}

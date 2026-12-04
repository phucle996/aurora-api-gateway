package plugin

const (
	PhaseIngress    = "ingress"
	PhaseEgress     = "egress"
	PhaseBackground = "background"
)

const (
	ETPNone      = "none"
	ETPTopLevel  = "top_level"
	ETPRequired  = "top_level_required"
	ETPTargets   = "targets"
)

type KindSpec struct {
	Kind            string   `json:"kind"`
	Phase           string   `json:"phase"`
	ETPMode         string   `json:"etp_mode"`
	AllowedETPKinds []string `json:"allowed_etp_kinds,omitempty"`
}

var (
	kvETPs = []string{
		"redis", "valkey", "dragonfly", "aws_elasticache", "gcp_memorystore", "upstash",
	}
	kvAndMemcachedETPs = []string{
		"redis", "valkey", "dragonfly", "aws_elasticache", "gcp_memorystore", "upstash", "memcached",
	}
	sotDataETPs = []string{
		"redis", "valkey", "dragonfly", "aws_elasticache", "gcp_memorystore", "upstash",
		"postgres", "mysql", "dynamodb",
	}
	apiKeyETPs = []string{
		"redis", "valkey", "dragonfly", "aws_elasticache", "gcp_memorystore", "upstash",
		"postgres", "mysql", "dynamodb", "vault", "aws_secrets_manager",
	}
	idpETPs = []string{
		"keycloak", "hydra", "authelia", "okta", "auth0", "entra_id", "cognito", "oidc",
	}
	jwtETPs = []string{
		"keycloak", "hydra", "authelia", "okta", "auth0", "entra_id", "cognito", "oidc",
		"vault", "aws_secrets_manager",
	}
	logETPs     = []string{"loki", "elasticsearch", "clickhouse", "s3", "kafka", "otlp", "nats"}
	metricsETPs = []string{"otlp", "statsd", "clickhouse", "kafka"}
	traceETPs   = []string{"otlp", "clickhouse", "elasticsearch", "kafka"}
)

var catalogList = []KindSpec{
	// Phase 1: Ingress (22)
	{Kind: "ip_filter", Phase: PhaseIngress, ETPMode: ETPNone},
	{Kind: "cors_preflight", Phase: PhaseIngress, ETPMode: ETPNone},
	{Kind: "resource_limit", Phase: PhaseIngress, ETPMode: ETPNone},
	{Kind: "waf_lite", Phase: PhaseIngress, ETPMode: ETPNone},
	{Kind: "method_filter", Phase: PhaseIngress, ETPMode: ETPNone},
	{Kind: "https_redirect", Phase: PhaseIngress, ETPMode: ETPNone},
	{Kind: "api_key_auth", Phase: PhaseIngress, ETPMode: ETPTopLevel, AllowedETPKinds: apiKeyETPs},
	{Kind: "jwt_auth", Phase: PhaseIngress, ETPMode: ETPTopLevel, AllowedETPKinds: jwtETPs},
	{Kind: "rate_limit", Phase: PhaseIngress, ETPMode: ETPTopLevel, AllowedETPKinds: kvAndMemcachedETPs},
	{Kind: "header_mutation", Phase: PhaseIngress, ETPMode: ETPNone},
	{Kind: "canary", Phase: PhaseIngress, ETPMode: ETPNone},
	{Kind: "request_mirror", Phase: PhaseIngress, ETPMode: ETPNone},
	{Kind: "url_rewrite", Phase: PhaseIngress, ETPMode: ETPNone},
	{Kind: "http_cache_lookup", Phase: PhaseIngress, ETPMode: ETPTopLevel, AllowedETPKinds: kvETPs},
	{Kind: "fault_injection", Phase: PhaseIngress, ETPMode: ETPNone},
	{Kind: "request_termination", Phase: PhaseIngress, ETPMode: ETPNone},
	{Kind: "csrf", Phase: PhaseIngress, ETPMode: ETPNone},
	{Kind: "hmac_auth", Phase: PhaseIngress, ETPMode: ETPNone},
	{Kind: "oauth2_introspection", Phase: PhaseIngress, ETPMode: ETPRequired, AllowedETPKinds: idpETPs},
	{Kind: "api_metering", Phase: PhaseIngress, ETPMode: ETPTopLevel, AllowedETPKinds: sotDataETPs},
	{Kind: "ja4_filter", Phase: PhaseIngress, ETPMode: ETPNone},
	{Kind: "bot_detection", Phase: PhaseIngress, ETPMode: ETPNone},

	// Phase 2: Egress (6)
	{Kind: "security_headers", Phase: PhaseEgress, ETPMode: ETPNone},
	{Kind: "cors", Phase: PhaseEgress, ETPMode: ETPNone},
	{Kind: "http_cache_store", Phase: PhaseEgress, ETPMode: ETPTopLevel, AllowedETPKinds: kvETPs},
	{Kind: "response_header_mutation", Phase: PhaseEgress, ETPMode: ETPNone},
	{Kind: "response_compression", Phase: PhaseEgress, ETPMode: ETPNone},
	{Kind: "openai_token_quota", Phase: PhaseEgress, ETPMode: ETPTopLevel, AllowedETPKinds: sotDataETPs},

	// Phase 3: Background (4)
	{Kind: "health_probe", Phase: PhaseBackground, ETPMode: ETPNone},
	{Kind: "log_exporter", Phase: PhaseBackground, ETPMode: ETPTargets, AllowedETPKinds: logETPs},
	{Kind: "metrics_exporter", Phase: PhaseBackground, ETPMode: ETPTargets, AllowedETPKinds: metricsETPs},
	{Kind: "trace_exporter", Phase: PhaseBackground, ETPMode: ETPTargets, AllowedETPKinds: traceETPs},
}

var catalogByKind = func() map[string]KindSpec {
	m := make(map[string]KindSpec, len(catalogList))
	for _, spec := range catalogList {
		m[spec.Kind] = spec
	}
	return m
}()

func Catalog() []KindSpec {
	out := make([]KindSpec, len(catalogList))
	copy(out, catalogList)
	return out
}

func LookupKind(kind string) (KindSpec, bool) {
	spec, ok := catalogByKind[kind]
	return spec, ok
}

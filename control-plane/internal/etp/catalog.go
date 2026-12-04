package etp

type KindSpec struct {
	Kind              string   `json:"kind"`
	Category          string   `json:"category"`
	AllowedSecurities []string `json:"allowed_securities"`
}

var catalogList = []KindSpec{
	{Kind: "redis", Category: "kv_cache", AllowedSecurities: []string{"plain", "tls", "mtls"}},
	{Kind: "valkey", Category: "kv_cache", AllowedSecurities: []string{"plain", "tls", "mtls"}},
	{Kind: "dragonfly", Category: "kv_cache", AllowedSecurities: []string{"plain", "tls", "mtls"}},
	{Kind: "aws_elasticache", Category: "kv_cache", AllowedSecurities: []string{"plain", "tls", "mtls"}},
	{Kind: "gcp_memorystore", Category: "kv_cache", AllowedSecurities: []string{"plain", "tls", "mtls"}},
	{Kind: "upstash", Category: "kv_cache", AllowedSecurities: []string{"tls", "mtls"}},
	{Kind: "memcached", Category: "kv_cache", AllowedSecurities: []string{"plain", "tls", "mtls"}},
	{Kind: "postgres", Category: "database", AllowedSecurities: []string{"plain", "tls", "mtls", "start_tls"}},
	{Kind: "mysql", Category: "database", AllowedSecurities: []string{"plain", "tls", "mtls", "start_tls"}},
	{Kind: "dynamodb", Category: "database", AllowedSecurities: []string{"plain", "tls", "mtls"}},
	{Kind: "clickhouse", Category: "observability", AllowedSecurities: []string{"plain", "tls", "mtls"}},
	{Kind: "s3", Category: "storage", AllowedSecurities: []string{"plain", "tls", "mtls"}},
	{Kind: "loki", Category: "observability", AllowedSecurities: []string{"plain", "tls", "mtls"}},
	{Kind: "elasticsearch", Category: "observability", AllowedSecurities: []string{"plain", "tls", "mtls"}},
	{Kind: "otlp", Category: "observability", AllowedSecurities: []string{"plain", "tls", "mtls"}},
	{Kind: "kafka", Category: "streaming", AllowedSecurities: []string{"plain", "tls", "mtls"}},
	{Kind: "nats", Category: "streaming", AllowedSecurities: []string{"plain", "tls", "mtls", "start_tls"}},
	{Kind: "statsd", Category: "observability", AllowedSecurities: []string{"plain"}},
	{Kind: "vault", Category: "secrets", AllowedSecurities: []string{"plain", "tls", "mtls"}},
	{Kind: "aws_secrets_manager", Category: "secrets", AllowedSecurities: []string{"plain", "tls", "mtls"}},
	{Kind: "keycloak", Category: "identity", AllowedSecurities: []string{"plain", "tls", "mtls"}},
	{Kind: "hydra", Category: "identity", AllowedSecurities: []string{"plain", "tls", "mtls"}},
	{Kind: "authelia", Category: "identity", AllowedSecurities: []string{"plain", "tls", "mtls"}},
	{Kind: "okta", Category: "identity", AllowedSecurities: []string{"plain", "tls", "mtls"}},
	{Kind: "auth0", Category: "identity", AllowedSecurities: []string{"plain", "tls", "mtls"}},
	{Kind: "entra_id", Category: "identity", AllowedSecurities: []string{"plain", "tls", "mtls"}},
	{Kind: "cognito", Category: "identity", AllowedSecurities: []string{"plain", "tls", "mtls"}},
	{Kind: "oidc", Category: "identity", AllowedSecurities: []string{"plain", "tls", "mtls"}},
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

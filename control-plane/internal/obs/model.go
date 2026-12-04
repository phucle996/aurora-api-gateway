package obs

const (
	SignalMetrics = "metrics"
	SignalLogs    = "logs"
	SignalTracing = "tracing"
)

const (
	ProviderPrometheus      = "prometheus"
	ProviderVictoriaMetrics = "victoriametrics"
	ProviderLoki            = "loki"
	ProviderClickHouse      = "clickhouse"
	ProviderElasticsearch   = "elasticsearch"
	ProviderTempo           = "tempo"
	ProviderJaeger          = "jaeger"
)

type Connection struct {
	ID                 string            `json:"id"`
	Name               string            `json:"name"`
	Signal             string            `json:"signal"`
	Provider           string            `json:"provider"`
	BaseURL            string            `json:"base_url"`
	AuthType           string            `json:"auth_type"`
	AuthHeader         string            `json:"auth_header,omitempty"`
	AuthUsername       string            `json:"auth_username,omitempty"`
	HasSecret          bool              `json:"has_secret"`
	ExtraHeaders       map[string]string `json:"extra_headers,omitempty"`
	DefaultDatabase    string            `json:"default_database,omitempty"`
	InsecureSkipVerify bool              `json:"insecure_skip_verify"`
	TLSCACertPEM       string            `json:"tls_ca_cert_pem,omitempty"`
	TLSClientCertPEM   string            `json:"tls_client_cert_pem,omitempty"`
	HasClientKey       bool              `json:"has_client_key"`
	TLSServerName      string            `json:"tls_server_name,omitempty"`
	TimeoutMS          int               `json:"timeout_ms"`
	IsDefault          bool              `json:"is_default"`
	Enabled            bool              `json:"enabled"`
	CreatedAt          string            `json:"created_at"`
	UpdatedAt          string            `json:"updated_at"`
}

type storedConnection struct {
	Connection
	AuthSecret      string
	TLSClientKeyPEM string
}

type UpsertConnectionRequest struct {
	ID                 string            `json:"id,omitempty"`
	Name               string            `json:"name"`
	Signal             string            `json:"signal"`
	Provider           string            `json:"provider"`
	BaseURL            string            `json:"base_url"`
	AuthType           string            `json:"auth_type"`
	AuthHeader         string            `json:"auth_header,omitempty"`
	AuthUsername       string            `json:"auth_username,omitempty"`
	AuthSecret         string            `json:"auth_secret,omitempty"`
	ClearSecret        bool              `json:"clear_secret,omitempty"`
	ExtraHeaders       map[string]string `json:"extra_headers,omitempty"`
	DefaultDatabase    string            `json:"default_database,omitempty"`
	InsecureSkipVerify bool              `json:"insecure_skip_verify"`
	TLSCACertPEM       string            `json:"tls_ca_cert_pem,omitempty"`
	TLSClientCertPEM   string            `json:"tls_client_cert_pem,omitempty"`
	TLSClientKeyPEM    string            `json:"tls_client_key_pem,omitempty"`
	ClearClientKey     bool              `json:"clear_client_key,omitempty"`
	TLSServerName      string            `json:"tls_server_name,omitempty"`
	TimeoutMS          int               `json:"timeout_ms"`
	IsDefault          bool              `json:"is_default"`
	Enabled            *bool             `json:"enabled,omitempty"`
}

type TestConnectionResponse struct {
	OK         bool   `json:"ok"`
	StatusCode int    `json:"status_code"`
	LatencyMS  int64  `json:"latency_ms"`
	Message    string `json:"message"`
	Version    string `json:"version,omitempty"`
}

type MetricsQueryRequest struct {
	ConnectionID string `json:"connection_id,omitempty"`
	Query        string `json:"query"`
	Start        int64  `json:"start"`
	End          int64  `json:"end"`
	Step         int64  `json:"step,omitempty"`
	Instant      bool   `json:"instant,omitempty"`
}

type MetricsPoint struct {
	Timestamp int64   `json:"ts"`
	Value     float64 `json:"v"`
}

type MetricsSeries struct {
	Metric map[string]string `json:"metric"`
	Label  string            `json:"label"`
	Values []MetricsPoint    `json:"values"`
	Min    float64           `json:"min"`
	Max    float64           `json:"max"`
	Avg    float64           `json:"avg"`
	Last   float64           `json:"last"`
}

type MetricsQueryResponse struct {
	ConnectionID string          `json:"connection_id"`
	Provider     string          `json:"provider"`
	ResultType   string          `json:"result_type"`
	ElapsedMS    int64           `json:"elapsed_ms"`
	Series       []MetricsSeries `json:"series"`
}

type MetricNamesResponse struct {
	ConnectionID string   `json:"connection_id"`
	Names        []string `json:"names"`
}

type LogsQueryRequest struct {
	ConnectionID string `json:"connection_id,omitempty"`
	Query        string `json:"query,omitempty"`
	Search       string `json:"search,omitempty"`
	Level        string `json:"level,omitempty"`
	Start        int64  `json:"start"`
	End          int64  `json:"end"`
	Limit        int    `json:"limit,omitempty"`
}

type LogEntry struct {
	TimestampMS int64             `json:"timestamp_ms"`
	Level       string            `json:"level"`
	Service     string            `json:"service,omitempty"`
	Message     string            `json:"message"`
	Labels      map[string]string `json:"labels,omitempty"`
	Fields      map[string]any    `json:"fields,omitempty"`
}

type LogHistogramBucket struct {
	TimestampMS int64 `json:"ts"`
	Info        int   `json:"info"`
	Warn        int   `json:"warn"`
	Error       int   `json:"error"`
}

type LogsQueryResponse struct {
	ConnectionID string               `json:"connection_id"`
	Provider     string               `json:"provider"`
	ElapsedMS    int64                `json:"elapsed_ms"`
	Total        int                  `json:"total"`
	Entries      []LogEntry           `json:"entries"`
	Histogram    []LogHistogramBucket `json:"histogram"`
}

type TracesSearchRequest struct {
	ConnectionID string `json:"connection_id,omitempty"`
	Query        string `json:"query,omitempty"`
	Service      string `json:"service,omitempty"`
	Operation    string `json:"operation,omitempty"`
	MinDuration  string `json:"min_duration,omitempty"`
	MaxDuration  string `json:"max_duration,omitempty"`
	ErrorsOnly   bool   `json:"errors_only,omitempty"`
	Start        int64  `json:"start"`
	End          int64  `json:"end"`
	Limit        int    `json:"limit,omitempty"`
}

type TraceSummary struct {
	TraceID       string  `json:"trace_id"`
	RootService   string  `json:"root_service"`
	RootOperation string  `json:"root_operation"`
	StartTimeMS   int64   `json:"start_time_ms"`
	DurationMS    float64 `json:"duration_ms"`
	SpanCount     int     `json:"span_count"`
	ErrorCount    int     `json:"error_count"`
}

type TracesSearchResponse struct {
	ConnectionID string         `json:"connection_id"`
	Provider     string         `json:"provider"`
	ElapsedMS    int64          `json:"elapsed_ms"`
	Traces       []TraceSummary `json:"traces"`
}

type TraceSpan struct {
	SpanID       string            `json:"span_id"`
	ParentSpanID string            `json:"parent_span_id,omitempty"`
	Operation    string            `json:"operation"`
	Service      string            `json:"service"`
	StartTimeMS  float64           `json:"start_time_ms"`
	OffsetMS     float64           `json:"offset_ms"`
	DurationMS   float64           `json:"duration_ms"`
	Status       string            `json:"status"`
	Kind         string            `json:"kind,omitempty"`
	Depth        int               `json:"depth"`
	Tags         map[string]string `json:"tags,omitempty"`
}

type TraceDetailResponse struct {
	ConnectionID string      `json:"connection_id"`
	Provider     string      `json:"provider"`
	TraceID      string      `json:"trace_id"`
	RootService  string      `json:"root_service"`
	DurationMS   float64     `json:"duration_ms"`
	StartTimeMS  int64       `json:"start_time_ms"`
	SpanCount    int         `json:"span_count"`
	ErrorCount   int         `json:"error_count"`
	Services     []string    `json:"services"`
	Spans        []TraceSpan `json:"spans"`
}

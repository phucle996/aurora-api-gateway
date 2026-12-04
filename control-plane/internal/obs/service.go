package obs

import (
	"context"
	"crypto/tls"
	"crypto/x509"
	"net/url"
	"regexp"
	"strings"
	"time"

	"github.com/google/uuid"
	"github.com/phucle996/aurora-api-gateway/control-plane/internal/platform/httpx"
)

var validIDPattern = regexp.MustCompile(`^[a-zA-Z0-9][a-zA-Z0-9._-]{0,63}$`)

var signalProviders = map[string]map[string]struct{}{
	SignalMetrics: {
		ProviderPrometheus:      {},
		ProviderVictoriaMetrics: {},
	},
	SignalLogs: {
		ProviderLoki:          {},
		ProviderClickHouse:    {},
		ProviderElasticsearch: {},
	},
	SignalTracing: {
		ProviderTempo:  {},
		ProviderJaeger: {},
	},
}

type Service struct {
	repo *Repository
}

func NewService(repo *Repository) *Service {
	return &Service{repo: repo}
}

func (s *Service) ListConnections(ctx context.Context, signal string) ([]Connection, error) {
	sig := strings.ToLower(strings.TrimSpace(signal))
	if sig != "" {
		if _, ok := signalProviders[sig]; !ok {
			return nil, httpx.Validation("invalid_signal", "signal must be metrics, logs, or tracing")
		}
	}
	return s.repo.List(ctx, sig)
}

func (s *Service) CreateConnection(ctx context.Context, req UpsertConnectionRequest) (*Connection, error) {
	id := strings.TrimSpace(req.ID)
	if id == "" {
		id = uuid.NewString()
	}
	sc, err := normalizeConnection(id, req, true)
	if err != nil {
		return nil, err
	}
	conn, _, err := s.repo.Upsert(ctx, sc, true, false, false)
	return conn, err
}

func (s *Service) UpsertConnection(ctx context.Context, id string, req UpsertConnectionRequest) (*Connection, bool, error) {
	sc, err := normalizeConnection(strings.TrimSpace(id), req, false)
	if err != nil {
		return nil, false, err
	}
	return s.repo.Upsert(ctx, sc, false, req.ClearSecret, req.ClearClientKey)
}

func (s *Service) DeleteConnection(ctx context.Context, id string) error {
	return s.repo.Delete(ctx, strings.TrimSpace(id))
}

func (s *Service) TestConnection(ctx context.Context, id string) (*TestConnectionResponse, error) {
	sc, err := s.repo.GetStored(ctx, strings.TrimSpace(id))
	if err != nil {
		return nil, err
	}
	return testDatasource(ctx, sc), nil
}

func (s *Service) TestDraftConnection(ctx context.Context, req UpsertConnectionRequest) (*TestConnectionResponse, error) {
	id := strings.TrimSpace(req.ID)
	if id == "" {
		id = "draft"
	}
	sc, err := normalizeConnection(id, req, false)
	if err != nil {
		return nil, err
	}
	if req.ID != "" {
		if existing, err := s.repo.GetStored(ctx, req.ID); err == nil {
			if sc.AuthSecret == "" && !req.ClearSecret {
				sc.AuthSecret = existing.AuthSecret
			}
			if sc.TLSClientCertPEM != "" && sc.TLSClientKeyPEM == "" && !req.ClearClientKey {
				sc.TLSClientKeyPEM = existing.TLSClientKeyPEM
			}
		}
	}
	if sc.TLSClientCertPEM != "" && sc.TLSClientKeyPEM == "" {
		return nil, httpx.Validation("missing_tls_client_key", "tls_client_key_pem is required when tls_client_cert_pem is set")
	}
	if sc.TLSClientCertPEM != "" && sc.TLSClientKeyPEM != "" {
		if err := validateClientKeyPair(sc.TLSClientCertPEM, sc.TLSClientKeyPEM); err != nil {
			return nil, err
		}
	}
	return testDatasource(ctx, &sc), nil
}

func (s *Service) QueryMetrics(ctx context.Context, req MetricsQueryRequest) (*MetricsQueryResponse, error) {
	if strings.TrimSpace(req.Query) == "" {
		return nil, httpx.Validation("empty_query", "PromQL query is required")
	}
	sc, err := s.repo.ResolveForSignal(ctx, SignalMetrics, req.ConnectionID)
	if err != nil {
		return nil, err
	}
	now := time.Now().Unix()
	if req.End <= 0 {
		req.End = now
	}
	if req.Start <= 0 || req.Start >= req.End {
		req.Start = req.End - 3600
	}
	if req.Step <= 0 {
		span := req.End - req.Start
		req.Step = maxInt64(5, span/240)
	}
	return queryMetricsDatasource(ctx, sc, req)
}

func (s *Service) ListMetricNames(ctx context.Context, connectionID string) (*MetricNamesResponse, error) {
	sc, err := s.repo.ResolveForSignal(ctx, SignalMetrics, connectionID)
	if err != nil {
		return nil, err
	}
	return listMetricsNamesDatasource(ctx, sc)
}

func (s *Service) QueryLogs(ctx context.Context, req LogsQueryRequest) (*LogsQueryResponse, error) {
	sc, err := s.repo.ResolveForSignal(ctx, SignalLogs, req.ConnectionID)
	if err != nil {
		return nil, err
	}
	now := time.Now().Unix()
	if req.End <= 0 {
		req.End = now
	}
	if req.Start <= 0 || req.Start >= req.End {
		req.Start = req.End - 3600
	}
	if req.Limit <= 0 {
		req.Limit = 200
	}
	if req.Limit > 1000 {
		req.Limit = 1000
	}
	return queryLogsDatasource(ctx, sc, req)
}

func (s *Service) SearchTraces(ctx context.Context, req TracesSearchRequest) (*TracesSearchResponse, error) {
	sc, err := s.repo.ResolveForSignal(ctx, SignalTracing, req.ConnectionID)
	if err != nil {
		return nil, err
	}
	now := time.Now().Unix()
	if req.End <= 0 {
		req.End = now
	}
	if req.Start <= 0 || req.Start >= req.End {
		req.Start = req.End - 3600
	}
	if req.Limit <= 0 {
		req.Limit = 50
	}
	if req.Limit > 200 {
		req.Limit = 200
	}
	return searchTracesDatasource(ctx, sc, req)
}

func (s *Service) GetTrace(ctx context.Context, traceID, connectionID string) (*TraceDetailResponse, error) {
	tid := strings.TrimSpace(traceID)
	if tid == "" || len(tid) > 64 {
		return nil, httpx.Validation("invalid_trace_id", "trace_id must be 1..64 characters")
	}
	sc, err := s.repo.ResolveForSignal(ctx, SignalTracing, connectionID)
	if err != nil {
		return nil, err
	}
	return getTraceDatasource(ctx, sc, tid)
}

func normalizeConnection(id string, req UpsertConnectionRequest, requireKeyOnCert bool) (storedConnection, error) {
	if !validIDPattern.MatchString(id) {
		return storedConnection{}, httpx.Validation("invalid_id", "connection id must match ^[a-zA-Z0-9][a-zA-Z0-9._-]{0,63}$")
	}
	name := strings.TrimSpace(req.Name)
	if name == "" || len(name) > 120 {
		return storedConnection{}, httpx.Validation("invalid_name", "connection name must be 1..120 characters")
	}

	signal := strings.ToLower(strings.TrimSpace(req.Signal))
	allowedProviders, ok := signalProviders[signal]
	if !ok {
		return storedConnection{}, httpx.Validation("invalid_signal", "signal must be metrics, logs, or tracing")
	}

	provider := strings.ToLower(strings.TrimSpace(req.Provider))
	if _, ok := allowedProviders[provider]; !ok {
		return storedConnection{}, httpx.Validation("invalid_provider", "provider "+provider+" is not valid for signal "+signal)
	}

	rawURL := strings.TrimRight(strings.TrimSpace(req.BaseURL), "/")
	parsed, err := url.Parse(rawURL)
	if err != nil || (parsed.Scheme != "http" && parsed.Scheme != "https") || parsed.Host == "" {
		return storedConnection{}, httpx.Validation("invalid_base_url", "base_url must be a valid http:// or https:// URL")
	}

	authType := strings.ToLower(strings.TrimSpace(req.AuthType))
	if authType == "" {
		authType = "none"
	}
	switch authType {
	case "none", "bearer", "basic", "header":
	default:
		return storedConnection{}, httpx.Validation("invalid_auth_type", "auth_type must be none, bearer, basic, or header")
	}

	authHeader := strings.TrimSpace(req.AuthHeader)
	if authType == "header" && authHeader == "" {
		return storedConnection{}, httpx.Validation("missing_auth_header", "auth_header is required when auth_type is header")
	}
	authUsername := strings.TrimSpace(req.AuthUsername)
	if authType == "basic" && authUsername == "" {
		return storedConnection{}, httpx.Validation("missing_auth_username", "auth_username is required when auth_type is basic")
	}

	extraHeaders := make(map[string]string, len(req.ExtraHeaders))
	for k, v := range req.ExtraHeaders {
		key := strings.TrimSpace(k)
		if key == "" {
			continue
		}
		if strings.ContainsAny(key, "\r\n:") || strings.ContainsAny(v, "\r\n") {
			return storedConnection{}, httpx.Validation("invalid_extra_header", "extra header contains invalid characters")
		}
		extraHeaders[key] = strings.TrimSpace(v)
	}

	timeoutMS := req.TimeoutMS
	if timeoutMS == 0 {
		timeoutMS = 10000
	}
	if timeoutMS < 500 || timeoutMS > 60000 {
		return storedConnection{}, httpx.Validation("invalid_timeout_ms", "timeout_ms must be 500..60000")
	}

	caCert := strings.TrimSpace(req.TLSCACertPEM)
	if caCert != "" {
		pool := x509.NewCertPool()
		if !pool.AppendCertsFromPEM([]byte(caCert)) {
			return storedConnection{}, httpx.Validation("invalid_tls_ca_cert", "tls_ca_cert_pem is not valid PEM certificate data")
		}
	}
	clientCert := strings.TrimSpace(req.TLSClientCertPEM)
	clientKey := strings.TrimSpace(req.TLSClientKeyPEM)
	if clientKey != "" && clientCert == "" {
		return storedConnection{}, httpx.Validation("missing_tls_client_cert", "tls_client_cert_pem is required when tls_client_key_pem is provided")
	}
	if requireKeyOnCert && clientCert != "" && clientKey == "" {
		return storedConnection{}, httpx.Validation("missing_tls_client_key", "tls_client_key_pem is required when tls_client_cert_pem is provided")
	}
	if clientCert != "" && clientKey != "" {
		if err := validateClientKeyPair(clientCert, clientKey); err != nil {
			return storedConnection{}, err
		}
	}

	enabled := true
	if req.Enabled != nil {
		enabled = *req.Enabled
	}

	return storedConnection{
		Connection: Connection{
			ID:                 id,
			Name:               name,
			Signal:             signal,
			Provider:           provider,
			BaseURL:            rawURL,
			AuthType:           authType,
			AuthHeader:         authHeader,
			AuthUsername:       authUsername,
			ExtraHeaders:       extraHeaders,
			DefaultDatabase:    strings.TrimSpace(req.DefaultDatabase),
			InsecureSkipVerify: req.InsecureSkipVerify,
			TLSCACertPEM:       caCert,
			TLSClientCertPEM:   clientCert,
			TLSServerName:      strings.TrimSpace(req.TLSServerName),
			TimeoutMS:          timeoutMS,
			IsDefault:          req.IsDefault,
			Enabled:            enabled,
		},
		AuthSecret:      req.AuthSecret,
		TLSClientKeyPEM: clientKey,
	}, nil
}

func validateClientKeyPair(certPEM, keyPEM string) error {
	if _, err := tls.X509KeyPair([]byte(certPEM), []byte(keyPEM)); err != nil {
		return httpx.Validation("invalid_tls_client_keypair", "invalid mTLS client certificate/key pair: "+err.Error())
	}
	return nil
}

func maxInt64(a, b int64) int64 {
	if a > b {
		return a
	}
	return b
}

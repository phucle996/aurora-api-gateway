package obs

import (
	"bytes"
	"context"
	"crypto/tls"
	"crypto/x509"
	"encoding/base64"
	"encoding/hex"
	"encoding/json"
	"fmt"
	"io"
	"math"
	"net/http"
	"net/url"
	"regexp"
	"sort"
	"strconv"
	"strings"
	"time"

	"github.com/phucle996/aurora-api-gateway/control-plane/internal/platform/httpx"
)

const maxUpstreamBodyBytes = 8 << 20

var safeSQLIdent = regexp.MustCompile(`^[a-zA-Z0-9_]+$`)

func newHTTPClient(sc *storedConnection) (*http.Client, error) {
	timeout := time.Duration(sc.TimeoutMS) * time.Millisecond
	if timeout <= 0 {
		timeout = 10 * time.Second
	}
	tlsCfg := &tls.Config{
		MinVersion:         tls.VersionTLS12,
		InsecureSkipVerify: sc.InsecureSkipVerify,
		ServerName:         sc.TLSServerName,
	}
	if sc.TLSCACertPEM != "" {
		pool := x509.NewCertPool()
		if !pool.AppendCertsFromPEM([]byte(sc.TLSCACertPEM)) {
			return nil, fmt.Errorf("invalid tls_ca_cert_pem")
		}
		tlsCfg.RootCAs = pool
	}
	if sc.TLSClientCertPEM != "" && sc.TLSClientKeyPEM != "" {
		cert, err := tls.X509KeyPair([]byte(sc.TLSClientCertPEM), []byte(sc.TLSClientKeyPEM))
		if err != nil {
			return nil, fmt.Errorf("invalid mTLS client keypair: %w", err)
		}
		tlsCfg.Certificates = []tls.Certificate{cert}
	}
	tr := &http.Transport{
		TLSClientConfig: tlsCfg,
	}
	return &http.Client{
		Timeout:   timeout,
		Transport: tr,
	}, nil
}

func doUpstream(ctx context.Context, sc *storedConnection, method, rawURL string, body []byte, contentType string) (int, []byte, error) {
	var bodyReader io.Reader
	if len(body) > 0 {
		bodyReader = bytes.NewReader(body)
	}
	req, err := http.NewRequestWithContext(ctx, method, rawURL, bodyReader)
	if err != nil {
		return 0, nil, err
	}
	if contentType != "" {
		req.Header.Set("Content-Type", contentType)
	}
	req.Header.Set("Accept", "application/json, text/plain;q=0.8")
	for k, v := range sc.ExtraHeaders {
		req.Header.Set(k, v)
	}
	switch sc.AuthType {
	case "bearer":
		if sc.AuthSecret != "" {
			req.Header.Set("Authorization", "Bearer "+sc.AuthSecret)
		}
	case "basic":
		req.SetBasicAuth(sc.AuthUsername, sc.AuthSecret)
	case "header":
		if sc.AuthHeader != "" && sc.AuthSecret != "" {
			req.Header.Set(sc.AuthHeader, sc.AuthSecret)
		}
	}

	client, err := newHTTPClient(sc)
	if err != nil {
		return 0, nil, err
	}
	resp, err := client.Do(req)
	if err != nil {
		return 0, nil, err
	}
	defer resp.Body.Close()

	data, err := io.ReadAll(io.LimitReader(resp.Body, maxUpstreamBodyBytes))
	if err != nil {
		return resp.StatusCode, nil, err
	}
	return resp.StatusCode, data, nil
}

func testDatasource(ctx context.Context, sc *storedConnection) *TestConnectionResponse {
	start := time.Now()
	var probes []string
	switch sc.Provider {
	case ProviderPrometheus, ProviderVictoriaMetrics:
		probes = []string{
			sc.BaseURL + "/api/v1/status/buildinfo",
			sc.BaseURL + "/api/v1/query?query=1",
		}
	case ProviderLoki:
		probes = []string{
			sc.BaseURL + "/ready",
			sc.BaseURL + "/loki/api/v1/labels",
		}
	case ProviderClickHouse:
		probes = []string{
			sc.BaseURL + "/?query=SELECT+version()",
		}
	case ProviderElasticsearch:
		probes = []string{
			sc.BaseURL + "/",
		}
	case ProviderTempo:
		probes = []string{
			sc.BaseURL + "/ready",
			sc.BaseURL + "/api/search/tags",
		}
	case ProviderJaeger:
		probes = []string{
			sc.BaseURL + "/api/services",
		}
	}

	var lastStatus int
	var lastErr string
	for _, probeURL := range probes {
		status, body, err := doUpstream(ctx, sc, http.MethodGet, probeURL, nil, "")
		elapsed := time.Since(start).Milliseconds()
		if err != nil {
			lastErr = err.Error()
			continue
		}
		lastStatus = status
		if status >= 200 && status < 300 {
			ver := extractVersionHint(sc.Provider, body)
			msg := fmt.Sprintf("Connected to %s (%d OK)", sc.Provider, status)
			if ver != "" {
				msg = fmt.Sprintf("Connected to %s v%s", sc.Provider, ver)
			}
			return &TestConnectionResponse{
				OK:         true,
				StatusCode: status,
				LatencyMS:  elapsed,
				Message:    msg,
				Version:    ver,
			}
		}
		lastErr = fmt.Sprintf("HTTP %d: %s", status, truncateStr(strings.TrimSpace(string(body)), 180))
	}

	return &TestConnectionResponse{
		OK:         false,
		StatusCode: lastStatus,
		LatencyMS:  time.Since(start).Milliseconds(),
		Message:    lastErr,
	}
}

func extractVersionHint(provider string, body []byte) string {
	switch provider {
	case ProviderPrometheus, ProviderVictoriaMetrics:
		var env struct {
			Data struct {
				Version string `json:"version"`
			} `json:"data"`
		}
		if json.Unmarshal(body, &env) == nil && env.Data.Version != "" {
			return env.Data.Version
		}
	case ProviderElasticsearch:
		var env struct {
			Version struct {
				Number string `json:"number"`
			} `json:"version"`
		}
		if json.Unmarshal(body, &env) == nil && env.Version.Number != "" {
			return env.Version.Number
		}
	case ProviderClickHouse:
		s := strings.TrimSpace(string(body))
		if len(s) > 0 && len(s) < 64 && !strings.Contains(s, "\n") {
			return s
		}
	}
	return ""
}

// -----------------------------------------------------------------------------
// Metrics (Prometheus / VictoriaMetrics)
// -----------------------------------------------------------------------------

func queryMetricsDatasource(ctx context.Context, sc *storedConnection, req MetricsQueryRequest) (*MetricsQueryResponse, error) {
	started := time.Now()
	q := url.Values{}
	q.Set("query", req.Query)

	endpoint := sc.BaseURL + "/api/v1/query_range"
	if req.Instant {
		endpoint = sc.BaseURL + "/api/v1/query"
		q.Set("time", strconv.FormatInt(req.End, 10))
	} else {
		q.Set("start", strconv.FormatInt(req.Start, 10))
		q.Set("end", strconv.FormatInt(req.End, 10))
		q.Set("step", strconv.FormatInt(req.Step, 10))
	}

	status, body, err := doUpstream(ctx, sc, http.MethodGet, endpoint+"?"+q.Encode(), nil, "")
	if err != nil {
		return nil, httpx.BadGateway("metrics_upstream_unreachable", "failed to reach metrics datasource: "+err.Error())
	}

	var env struct {
		Status string `json:"status"`
		Error  string `json:"error"`
		Data   struct {
			ResultType string `json:"resultType"`
			Result     []struct {
				Metric map[string]string `json:"metric"`
				Values [][]any           `json:"values"`
				Value  []any             `json:"value"`
			} `json:"result"`
		} `json:"data"`
	}
	if err := json.Unmarshal(body, &env); err != nil {
		if status >= 400 {
			return nil, httpx.BadGateway("metrics_upstream_error", fmt.Sprintf("HTTP %d: %s", status, truncateStr(string(body), 240)))
		}
		return nil, httpx.BadGateway("metrics_invalid_json", "invalid JSON from metrics datasource")
	}
	if status >= 400 || env.Status == "error" {
		msg := env.Error
		if msg == "" {
			msg = fmt.Sprintf("HTTP %d", status)
		}
		return nil, httpx.Validation("promql_error", msg)
	}

	series := make([]MetricsSeries, 0, len(env.Data.Result))
	for _, r := range env.Data.Result {
		pts := make([]MetricsPoint, 0, len(r.Values)+1)
		if len(r.Values) > 0 {
			for _, pair := range r.Values {
				if pt, ok := parsePromPair(pair); ok {
					pts = append(pts, pt)
				}
			}
		} else if len(r.Value) == 2 {
			if pt, ok := parsePromPair(r.Value); ok {
				pts = append(pts, pt)
			}
		}

		s := MetricsSeries{
			Metric: r.Metric,
			Label:  formatMetricLabel(r.Metric),
			Values: pts,
		}
		if len(pts) > 0 {
			minV, maxV, sum := pts[0].Value, pts[0].Value, 0.0
			for _, p := range pts {
				if p.Value < minV {
					minV = p.Value
				}
				if p.Value > maxV {
					maxV = p.Value
				}
				sum += p.Value
			}
			s.Min = minV
			s.Max = maxV
			s.Avg = sum / float64(len(pts))
			s.Last = pts[len(pts)-1].Value
		}
		series = append(series, s)
	}

	return &MetricsQueryResponse{
		ConnectionID: sc.ID,
		Provider:     sc.Provider,
		ResultType:   env.Data.ResultType,
		ElapsedMS:    time.Since(started).Milliseconds(),
		Series:       series,
	}, nil
}

func listMetricsNamesDatasource(ctx context.Context, sc *storedConnection) (*MetricNamesResponse, error) {
	status, body, err := doUpstream(ctx, sc, http.MethodGet, sc.BaseURL+"/api/v1/label/__name__/values", nil, "")
	if err != nil {
		return nil, httpx.BadGateway("metrics_upstream_unreachable", err.Error())
	}
	if status >= 400 {
		return nil, httpx.BadGateway("metrics_upstream_error", fmt.Sprintf("HTTP %d", status))
	}
	var env struct {
		Status string   `json:"status"`
		Data   []string `json:"data"`
	}
	if err := json.Unmarshal(body, &env); err != nil {
		return nil, httpx.BadGateway("metrics_invalid_json", "invalid metric names response")
	}
	sort.Strings(env.Data)
	return &MetricNamesResponse{
		ConnectionID: sc.ID,
		Names:        env.Data,
	}, nil
}

func parsePromPair(pair []any) (MetricsPoint, bool) {
	if len(pair) != 2 {
		return MetricsPoint{}, false
	}
	tsFloat, ok := pair[0].(float64)
	if !ok {
		return MetricsPoint{}, false
	}
	var val float64
	switch v := pair[1].(type) {
	case string:
		f, err := strconv.ParseFloat(v, 64)
		if err != nil || math.IsNaN(f) || math.IsInf(f, 0) {
			return MetricsPoint{}, false
		}
		val = f
	case float64:
		if math.IsNaN(v) || math.IsInf(v, 0) {
			return MetricsPoint{}, false
		}
		val = v
	default:
		return MetricsPoint{}, false
	}
	return MetricsPoint{
		Timestamp: int64(tsFloat * 1000),
		Value:     val,
	}, true
}

func formatMetricLabel(metric map[string]string) string {
	if len(metric) == 0 {
		return "value"
	}
	name := metric["__name__"]
	keys := make([]string, 0, len(metric))
	for k := range metric {
		if k == "__name__" {
			continue
		}
		keys = append(keys, k)
	}
	sort.Strings(keys)
	if len(keys) == 0 {
		return name
	}
	parts := make([]string, 0, len(keys))
	for _, k := range keys {
		parts = append(parts, fmt.Sprintf(`%s=%q`, k, metric[k]))
	}
	if name != "" {
		return fmt.Sprintf("%s{%s}", name, strings.Join(parts, ", "))
	}
	return "{" + strings.Join(parts, ", ") + "}"
}

// -----------------------------------------------------------------------------
// Logs (Loki / ClickHouse / Elasticsearch)
// -----------------------------------------------------------------------------

func queryLogsDatasource(ctx context.Context, sc *storedConnection, req LogsQueryRequest) (*LogsQueryResponse, error) {
	started := time.Now()
	var entries []LogEntry
	var err error
	switch sc.Provider {
	case ProviderLoki:
		entries, err = queryLoki(ctx, sc, req)
	case ProviderClickHouse:
		entries, err = queryClickHouseLogs(ctx, sc, req)
	case ProviderElasticsearch:
		entries, err = queryElasticsearchLogs(ctx, sc, req)
	default:
		return nil, httpx.Validation("unsupported_logs_provider", "unsupported logs provider: "+sc.Provider)
	}
	if err != nil {
		return nil, err
	}

	sort.Slice(entries, func(i, j int) bool {
		return entries[i].TimestampMS > entries[j].TimestampMS
	})
	if len(entries) > req.Limit {
		entries = entries[:req.Limit]
	}

	return &LogsQueryResponse{
		ConnectionID: sc.ID,
		Provider:     sc.Provider,
		ElapsedMS:    time.Since(started).Milliseconds(),
		Total:        len(entries),
		Entries:      entries,
		Histogram:    buildLogHistogram(entries, req.Start*1000, req.End*1000, 30),
	}, nil
}

func queryLoki(ctx context.Context, sc *storedConnection, req LogsQueryRequest) ([]LogEntry, error) {
	logQL := strings.TrimSpace(req.Query)
	if logQL == "" {
		logQL = `{service_name="aurora-edge"}`
	}
	if s := strings.TrimSpace(req.Search); s != "" && !strings.Contains(logQL, "|=") {
		logQL = fmt.Sprintf(`%s |= %q`, logQL, s)
	}

	q := url.Values{}
	q.Set("query", logQL)
	q.Set("start", strconv.FormatInt(req.Start*1_000_000_000, 10))
	q.Set("end", strconv.FormatInt(req.End*1_000_000_000, 10))
	q.Set("limit", strconv.Itoa(req.Limit))
	q.Set("direction", "backward")

	status, body, err := doUpstream(ctx, sc, http.MethodGet, sc.BaseURL+"/loki/api/v1/query_range?"+q.Encode(), nil, "")
	if err != nil {
		return nil, httpx.BadGateway("loki_unreachable", "failed to reach Loki: "+err.Error())
	}
	if status >= 400 {
		return nil, httpx.Validation("loki_query_error", fmt.Sprintf("Loki HTTP %d: %s", status, truncateStr(strings.TrimSpace(string(body)), 240)))
	}

	var env struct {
		Data struct {
			Result []struct {
				Stream map[string]string `json:"stream"`
				Values [][]string        `json:"values"`
			} `json:"result"`
		} `json:"data"`
	}
	if err := json.Unmarshal(body, &env); err != nil {
		return nil, httpx.BadGateway("loki_invalid_json", "invalid JSON from Loki")
	}

	levelFilter := strings.ToLower(strings.TrimSpace(req.Level))
	entries := make([]LogEntry, 0, req.Limit)
	for _, st := range env.Data.Result {
		svc := st.Stream["service_name"]
		if svc == "" {
			svc = st.Stream["app"]
		}
		if svc == "" {
			svc = st.Stream["job"]
		}
		for _, pair := range st.Values {
			if len(pair) < 2 {
				continue
			}
			ns, _ := strconv.ParseInt(pair[0], 10, 64)
			msg := pair[1]
			var fields map[string]any
			if strings.HasPrefix(strings.TrimSpace(msg), "{") {
				_ = json.Unmarshal([]byte(msg), &fields)
			}
			lvl := inferLogLevel(st.Stream, fields, msg)
			if levelFilter != "" && levelFilter != "all" && lvl != levelFilter {
				continue
			}
			entries = append(entries, LogEntry{
				TimestampMS: ns / 1_000_000,
				Level:       lvl,
				Service:     svc,
				Message:     msg,
				Labels:      st.Stream,
				Fields:      fields,
			})
		}
	}
	return entries, nil
}

func queryClickHouseLogs(ctx context.Context, sc *storedConnection, req LogsQueryRequest) ([]LogEntry, error) {
	dbName := strings.TrimSpace(sc.DefaultDatabase)
	if dbName == "" {
		dbName = "default"
	}
	if !safeSQLIdent.MatchString(dbName) {
		return nil, httpx.Validation("invalid_clickhouse_db", "default_database must be alphanumeric/underscore")
	}
	table := dbName + ".aurora_access_logs"

	where := []string{
		fmt.Sprintf("timestamp >= toDateTime(%d) AND timestamp <= toDateTime(%d)", req.Start, req.End),
	}
	if s := strings.TrimSpace(req.Search); s != "" {
		esc := strings.ReplaceAll(strings.ReplaceAll(s, `\`, `\\`), `'`, `\'`)
		where = append(where, fmt.Sprintf("(positionCaseInsensitive(path, '%s') > 0 OR positionCaseInsensitive(route_id, '%s') > 0 OR positionCaseInsensitive(peer_ip, '%s') > 0)", esc, esc, esc))
	}
	switch strings.ToLower(strings.TrimSpace(req.Level)) {
	case "error":
		where = append(where, "status >= 500")
	case "warn":
		where = append(where, "status >= 400 AND status < 500")
	case "info":
		where = append(where, "status < 400")
	}

	sqlQuery := fmt.Sprintf("SELECT * FROM %s WHERE %s ORDER BY timestamp DESC LIMIT %d FORMAT JSON",
		table, strings.Join(where, " AND "), req.Limit)

	status, body, err := doUpstream(ctx, sc, http.MethodPost, sc.BaseURL+"/", []byte(sqlQuery), "text/plain")
	if err != nil {
		return nil, httpx.BadGateway("clickhouse_unreachable", "failed to reach ClickHouse: "+err.Error())
	}
	if status >= 400 {
		return nil, httpx.Validation("clickhouse_query_error", fmt.Sprintf("ClickHouse HTTP %d: %s", status, truncateStr(strings.TrimSpace(string(body)), 240)))
	}

	var env struct {
		Data []map[string]any `json:"data"`
	}
	if err := json.Unmarshal(body, &env); err != nil {
		return nil, httpx.BadGateway("clickhouse_invalid_json", "invalid JSON from ClickHouse")
	}

	entries := make([]LogEntry, 0, len(env.Data))
	for _, row := range env.Data {
		tsMS := extractTimestampMS(row["timestamp"])
		lvl := inferLogLevel(nil, row, "")
		msg := formatAccessLogSummary(row)
		entries = append(entries, LogEntry{
			TimestampMS: tsMS,
			Level:       lvl,
			Service:     stringFromAny(row["route_id"]),
			Message:     msg,
			Fields:      row,
		})
	}
	return entries, nil
}

func queryElasticsearchLogs(ctx context.Context, sc *storedConnection, req LogsQueryRequest) ([]LogEntry, error) {
	index := strings.TrimSpace(sc.DefaultDatabase)
	if index == "" {
		index = "aurora-access-logs*"
	}
	must := []any{
		map[string]any{
			"range": map[string]any{
				"@timestamp": map[string]any{
					"gte": req.Start * 1000,
					"lte": req.End * 1000,
				},
			},
		},
	}
	qStr := strings.TrimSpace(req.Query)
	if qStr == "" {
		qStr = strings.TrimSpace(req.Search)
	}
	if qStr != "" {
		must = append(must, map[string]any{
			"query_string": map[string]any{"query": qStr},
		})
	}
	payload, _ := json.Marshal(map[string]any{
		"size":  req.Limit,
		"sort":  []any{map[string]any{"@timestamp": map[string]any{"order": "desc"}}},
		"query": map[string]any{"bool": map[string]any{"must": must}},
	})

	searchURL := sc.BaseURL + "/" + url.PathEscape(index) + "/_search"
	status, body, err := doUpstream(ctx, sc, http.MethodPost, searchURL, payload, "application/json")
	if err != nil {
		return nil, httpx.BadGateway("elasticsearch_unreachable", "failed to reach Elasticsearch: "+err.Error())
	}
	if status >= 400 {
		return nil, httpx.Validation("elasticsearch_query_error", fmt.Sprintf("Elasticsearch HTTP %d: %s", status, truncateStr(strings.TrimSpace(string(body)), 240)))
	}

	var env struct {
		Hits struct {
			Hits []struct {
				Source map[string]any `json:"_source"`
			} `json:"hits"`
		} `json:"hits"`
	}
	if err := json.Unmarshal(body, &env); err != nil {
		return nil, httpx.BadGateway("elasticsearch_invalid_json", "invalid JSON from Elasticsearch")
	}

	levelFilter := strings.ToLower(strings.TrimSpace(req.Level))
	entries := make([]LogEntry, 0, len(env.Hits.Hits))
	for _, h := range env.Hits.Hits {
		src := h.Source
		tsMS := extractTimestampMS(src["@timestamp"])
		if tsMS == 0 {
			tsMS = extractTimestampMS(src["timestamp"])
		}
		msg := stringFromAny(src["message"])
		if msg == "" {
			msg = formatAccessLogSummary(src)
		}
		lvl := inferLogLevel(nil, src, msg)
		if levelFilter != "" && levelFilter != "all" && lvl != levelFilter {
			continue
		}
		entries = append(entries, LogEntry{
			TimestampMS: tsMS,
			Level:       lvl,
			Service:     stringFromAny(src["service_name"]),
			Message:     msg,
			Fields:      src,
		})
	}
	return entries, nil
}

func inferLogLevel(labels map[string]string, fields map[string]any, msg string) string {
	for _, k := range []string{"level", "severity", "log_level"} {
		if v := strings.ToLower(labels[k]); v != "" {
			return normalizeLevel(v)
		}
		if fields != nil {
			if v := strings.ToLower(stringFromAny(fields[k])); v != "" {
				return normalizeLevel(v)
			}
		}
	}
	if fields != nil {
		for _, k := range []string{"status", "http_status", "status_code"} {
			if code := intFromAny(fields[k]); code >= 100 {
				if code >= 500 {
					return "error"
				}
				if code >= 400 {
					return "warn"
				}
				return "info"
			}
		}
	}
	lower := strings.ToLower(msg)
	switch {
	case strings.Contains(lower, "error") || strings.Contains(lower, "fatal") || strings.Contains(lower, " 50"):
		return "error"
	case strings.Contains(lower, "warn") || strings.Contains(lower, " 40") || strings.Contains(lower, " 429"):
		return "warn"
	default:
		return "info"
	}
}

func normalizeLevel(raw string) string {
	switch {
	case strings.Contains(raw, "err") || strings.Contains(raw, "fatal") || strings.Contains(raw, "crit"):
		return "error"
	case strings.Contains(raw, "warn"):
		return "warn"
	default:
		return "info"
	}
}

func buildLogHistogram(entries []LogEntry, startMS, endMS int64, buckets int) []LogHistogramBucket {
	if buckets <= 0 {
		buckets = 30
	}
	if endMS <= startMS {
		endMS = startMS + 60_000
	}
	step := (endMS - startMS) / int64(buckets)
	if step <= 0 {
		step = 1000
	}
	out := make([]LogHistogramBucket, buckets)
	for i := 0; i < buckets; i++ {
		out[i].TimestampMS = startMS + int64(i)*step
	}
	for _, e := range entries {
		idx := int((e.TimestampMS - startMS) / step)
		if idx < 0 {
			idx = 0
		}
		if idx >= buckets {
			idx = buckets - 1
		}
		switch e.Level {
		case "error":
			out[idx].Error++
		case "warn":
			out[idx].Warn++
		default:
			out[idx].Info++
		}
	}
	return out
}

func formatAccessLogSummary(row map[string]any) string {
	method := stringFromAny(row["method"])
	path := stringFromAny(row["path"])
	status := intFromAny(row["status"])
	if status == 0 {
		status = intFromAny(row["http_status"])
	}
	if method != "" || path != "" {
		return fmt.Sprintf("%s %s -> %d", method, path, status)
	}
	b, _ := json.Marshal(row)
	return string(b)
}

// -----------------------------------------------------------------------------
// Tracing (Tempo / Jaeger)
// -----------------------------------------------------------------------------

func searchTracesDatasource(ctx context.Context, sc *storedConnection, req TracesSearchRequest) (*TracesSearchResponse, error) {
	started := time.Now()
	var traces []TraceSummary
	var err error
	switch sc.Provider {
	case ProviderTempo:
		traces, err = searchTempo(ctx, sc, req)
	case ProviderJaeger:
		traces, err = searchJaeger(ctx, sc, req)
	default:
		return nil, httpx.Validation("unsupported_tracing_provider", "unsupported tracing provider: "+sc.Provider)
	}
	if err != nil {
		return nil, err
	}
	return &TracesSearchResponse{
		ConnectionID: sc.ID,
		Provider:     sc.Provider,
		ElapsedMS:    time.Since(started).Milliseconds(),
		Traces:       traces,
	}, nil
}

func getTraceDatasource(ctx context.Context, sc *storedConnection, traceID string) (*TraceDetailResponse, error) {
	switch sc.Provider {
	case ProviderTempo:
		return getTempoTrace(ctx, sc, traceID)
	case ProviderJaeger:
		return getJaegerTrace(ctx, sc, traceID)
	default:
		return nil, httpx.Validation("unsupported_tracing_provider", "unsupported tracing provider: "+sc.Provider)
	}
}

func searchTempo(ctx context.Context, sc *storedConnection, req TracesSearchRequest) ([]TraceSummary, error) {
	q := url.Values{}
	q.Set("start", strconv.FormatInt(req.Start, 10))
	q.Set("end", strconv.FormatInt(req.End, 10))
	q.Set("limit", strconv.Itoa(req.Limit))
	if req.MinDuration != "" {
		q.Set("minDuration", req.MinDuration)
	}
	if req.MaxDuration != "" {
		q.Set("maxDuration", req.MaxDuration)
	}
	if strings.TrimSpace(req.Query) != "" {
		q.Set("q", strings.TrimSpace(req.Query))
	} else {
		var parts []string
		if s := strings.TrimSpace(req.Service); s != "" {
			parts = append(parts, fmt.Sprintf(`resource.service.name=%q`, s))
		}
		if op := strings.TrimSpace(req.Operation); op != "" {
			parts = append(parts, fmt.Sprintf(`name=~".*%s.*"`, op))
		}
		if req.ErrorsOnly {
			parts = append(parts, `status=error`)
		}
		if len(parts) > 0 {
			q.Set("q", "{ "+strings.Join(parts, " && ")+" }")
		}
	}

	status, body, err := doUpstream(ctx, sc, http.MethodGet, sc.BaseURL+"/api/search?"+q.Encode(), nil, "")
	if err != nil {
		return nil, httpx.BadGateway("tempo_unreachable", "failed to reach Tempo: "+err.Error())
	}
	if status >= 400 {
		return nil, httpx.Validation("tempo_search_error", fmt.Sprintf("Tempo HTTP %d: %s", status, truncateStr(strings.TrimSpace(string(body)), 240)))
	}

	var env struct {
		Traces []struct {
			TraceID           string  `json:"traceID"`
			RootServiceName   string  `json:"rootServiceName"`
			RootTraceName     string  `json:"rootTraceName"`
			StartTimeUnixNano string  `json:"startTimeUnixNano"`
			DurationMs        float64 `json:"durationMs"`
			SpanSet           struct {
				Matched int `json:"matched"`
			} `json:"spanSet"`
			SpanSets []struct {
				Matched int `json:"matched"`
			} `json:"spanSets"`
		} `json:"traces"`
	}
	if err := json.Unmarshal(body, &env); err != nil {
		return nil, httpx.BadGateway("tempo_invalid_json", "invalid JSON from Tempo")
	}

	out := make([]TraceSummary, 0, len(env.Traces))
	for _, t := range env.Traces {
		ns, _ := strconv.ParseInt(t.StartTimeUnixNano, 10, 64)
		spans := t.SpanSet.Matched
		if spans == 0 && len(t.SpanSets) > 0 {
			spans = t.SpanSets[0].Matched
		}
		out = append(out, TraceSummary{
			TraceID:       t.TraceID,
			RootService:   t.RootServiceName,
			RootOperation: t.RootTraceName,
			StartTimeMS:   ns / 1_000_000,
			DurationMS:    t.DurationMs,
			SpanCount:     spans,
		})
	}
	return out, nil
}

func getTempoTrace(ctx context.Context, sc *storedConnection, traceID string) (*TraceDetailResponse, error) {
	status, body, err := doUpstream(ctx, sc, http.MethodGet, sc.BaseURL+"/api/traces/"+url.PathEscape(traceID), nil, "")
	if err != nil {
		return nil, httpx.BadGateway("tempo_unreachable", "failed to reach Tempo: "+err.Error())
	}
	if status == http.StatusNotFound {
		return nil, httpx.NotFound("trace_not_found", "trace not found in Tempo")
	}
	if status >= 400 {
		return nil, httpx.BadGateway("tempo_error", fmt.Sprintf("Tempo HTTP %d: %s", status, truncateStr(strings.TrimSpace(string(body)), 240)))
	}

	var otlp struct {
		Batches []struct {
			Resource struct {
				Attributes []otlpAttr `json:"attributes"`
			} `json:"resource"`
			ScopeSpans []struct {
				Spans []struct {
					TraceID           string     `json:"traceId"`
					SpanID            string     `json:"spanId"`
					ParentSpanID      string     `json:"parentSpanId"`
					Name              string     `json:"name"`
					Kind              any        `json:"kind"`
					StartTimeUnixNano string     `json:"startTimeUnixNano"`
					EndTimeUnixNano   string     `json:"endTimeUnixNano"`
					Attributes        []otlpAttr `json:"attributes"`
					Status            struct {
						Code any `json:"code"`
					} `json:"status"`
				} `json:"spans"`
			} `json:"scopeSpans"`
		} `json:"batches"`
	}
	if err := json.Unmarshal(body, &otlp); err != nil {
		return nil, httpx.BadGateway("tempo_invalid_json", "invalid OTLP trace JSON from Tempo")
	}

	rawSpans := make([]TraceSpan, 0, 32)
	for _, b := range otlp.Batches {
		svc := "unknown"
		resTags := map[string]string{}
		for _, a := range b.Resource.Attributes {
			val := a.valueString()
			if a.Key == "service.name" && val != "" {
				svc = val
			} else if val != "" {
				resTags["resource."+a.Key] = val
			}
		}
		for _, ss := range b.ScopeSpans {
			for _, sp := range ss.Spans {
				startNS, _ := strconv.ParseInt(sp.StartTimeUnixNano, 10, 64)
				endNS, _ := strconv.ParseInt(sp.EndTimeUnixNano, 10, 64)
				durMS := float64(endNS-startNS) / 1_000_000.0
				if durMS < 0 {
					durMS = 0
				}
				tags := make(map[string]string, len(resTags)+len(sp.Attributes))
				for k, v := range resTags {
					tags[k] = v
				}
				for _, a := range sp.Attributes {
					if val := a.valueString(); val != "" {
						tags[a.Key] = val
					}
				}
				spanStatus := "ok"
				if isOTLPErrorStatus(sp.Status.Code, tags) {
					spanStatus = "error"
				}
				rawSpans = append(rawSpans, TraceSpan{
					SpanID:       normalizeSpanHex(sp.SpanID),
					ParentSpanID: normalizeSpanHex(sp.ParentSpanID),
					Operation:    sp.Name,
					Service:      svc,
					StartTimeMS:  float64(startNS) / 1_000_000.0,
					DurationMS:   durMS,
					Status:       spanStatus,
					Kind:         fmt.Sprintf("%v", sp.Kind),
					Tags:         tags,
				})
			}
		}
	}

	return finalizeTraceDetail(sc, traceID, rawSpans), nil
}

func searchJaeger(ctx context.Context, sc *storedConnection, req TracesSearchRequest) ([]TraceSummary, error) {
	svc := strings.TrimSpace(req.Service)
	if svc == "" {
		svc = "aurora-edge"
	}
	q := url.Values{}
	q.Set("service", svc)
	q.Set("start", strconv.FormatInt(req.Start*1_000_000, 10))
	q.Set("end", strconv.FormatInt(req.End*1_000_000, 10))
	q.Set("limit", strconv.Itoa(req.Limit))
	if op := strings.TrimSpace(req.Operation); op != "" {
		q.Set("operation", op)
	}
	if req.MinDuration != "" {
		q.Set("minDuration", req.MinDuration)
	}
	if req.MaxDuration != "" {
		q.Set("maxDuration", req.MaxDuration)
	}
	if req.ErrorsOnly {
		q.Set("tags", `{"error":"true"}`)
	}

	status, body, err := doUpstream(ctx, sc, http.MethodGet, sc.BaseURL+"/api/traces?"+q.Encode(), nil, "")
	if err != nil {
		return nil, httpx.BadGateway("jaeger_unreachable", "failed to reach Jaeger: "+err.Error())
	}
	if status >= 400 {
		return nil, httpx.Validation("jaeger_search_error", fmt.Sprintf("Jaeger HTTP %d: %s", status, truncateStr(strings.TrimSpace(string(body)), 240)))
	}

	var env jaegerResponse
	if err := json.Unmarshal(body, &env); err != nil {
		return nil, httpx.BadGateway("jaeger_invalid_json", "invalid JSON from Jaeger")
	}

	out := make([]TraceSummary, 0, len(env.Data))
	for _, tr := range env.Data {
		detail := parseJaegerTrace(sc, tr)
		rootOp := ""
		if len(detail.Spans) > 0 {
			rootOp = detail.Spans[0].Operation
		}
		out = append(out, TraceSummary{
			TraceID:       tr.TraceID,
			RootService:   detail.RootService,
			RootOperation: rootOp,
			StartTimeMS:   detail.StartTimeMS,
			DurationMS:    detail.DurationMS,
			SpanCount:     detail.SpanCount,
			ErrorCount:    detail.ErrorCount,
		})
	}
	return out, nil
}

func getJaegerTrace(ctx context.Context, sc *storedConnection, traceID string) (*TraceDetailResponse, error) {
	status, body, err := doUpstream(ctx, sc, http.MethodGet, sc.BaseURL+"/api/traces/"+url.PathEscape(traceID), nil, "")
	if err != nil {
		return nil, httpx.BadGateway("jaeger_unreachable", "failed to reach Jaeger: "+err.Error())
	}
	if status == http.StatusNotFound {
		return nil, httpx.NotFound("trace_not_found", "trace not found in Jaeger")
	}
	if status >= 400 {
		return nil, httpx.BadGateway("jaeger_error", fmt.Sprintf("Jaeger HTTP %d: %s", status, truncateStr(strings.TrimSpace(string(body)), 240)))
	}
	var env jaegerResponse
	if err := json.Unmarshal(body, &env); err != nil || len(env.Data) == 0 {
		return nil, httpx.NotFound("trace_not_found", "trace not found in Jaeger")
	}
	return parseJaegerTrace(sc, env.Data[0]), nil
}

type jaegerResponse struct {
	Data []jaegerTrace `json:"data"`
}

type jaegerTrace struct {
	TraceID   string `json:"traceID"`
	Processes map[string]struct {
		ServiceName string `json:"serviceName"`
	} `json:"processes"`
	Spans []struct {
		SpanID        string `json:"spanID"`
		OperationName string `json:"operationName"`
		StartTime     int64  `json:"startTime"`
		Duration      int64  `json:"duration"`
		ProcessID     string `json:"processID"`
		References    []struct {
			RefType string `json:"refType"`
			SpanID  string `json:"spanID"`
		} `json:"references"`
		Tags []struct {
			Key   string `json:"key"`
			Value any    `json:"value"`
		} `json:"tags"`
	} `json:"spans"`
}

func parseJaegerTrace(sc *storedConnection, tr jaegerTrace) *TraceDetailResponse {
	rawSpans := make([]TraceSpan, 0, len(tr.Spans))
	for _, sp := range tr.Spans {
		svc := tr.Processes[sp.ProcessID].ServiceName
		if svc == "" {
			svc = "unknown"
		}
		parent := ""
		for _, ref := range sp.References {
			if ref.RefType == "CHILD_OF" && ref.SpanID != "" {
				parent = ref.SpanID
				break
			}
		}
		tags := make(map[string]string, len(sp.Tags))
		st := "ok"
		for _, t := range sp.Tags {
			val := stringFromAny(t.Value)
			tags[t.Key] = val
			if (t.Key == "error" && val == "true") || (t.Key == "http.status_code" && intFromAny(t.Value) >= 500) {
				st = "error"
			}
		}
		rawSpans = append(rawSpans, TraceSpan{
			SpanID:       sp.SpanID,
			ParentSpanID: parent,
			Operation:    sp.OperationName,
			Service:      svc,
			StartTimeMS:  float64(sp.StartTime) / 1000.0,
			DurationMS:   float64(sp.Duration) / 1000.0,
			Status:       st,
			Tags:         tags,
		})
	}
	return finalizeTraceDetail(sc, tr.TraceID, rawSpans)
}

func finalizeTraceDetail(sc *storedConnection, traceID string, spans []TraceSpan) *TraceDetailResponse {
	if len(spans) == 0 {
		return &TraceDetailResponse{
			ConnectionID: sc.ID,
			Provider:     sc.Provider,
			TraceID:      traceID,
			Spans:        []TraceSpan{},
			Services:     []string{},
		}
	}

	sort.Slice(spans, func(i, j int) bool {
		return spans[i].StartTimeMS < spans[j].StartTimeMS
	})

	minStart := spans[0].StartTimeMS
	maxEnd := spans[0].StartTimeMS + spans[0].DurationMS
	svcSet := map[string]struct{}{}
	byID := make(map[string]int, len(spans))
	children := make(map[string][]int, len(spans))
	errCount := 0

	for i := range spans {
		byID[spans[i].SpanID] = i
		svcSet[spans[i].Service] = struct{}{}
		if spans[i].Status == "error" {
			errCount++
		}
		if spans[i].StartTimeMS < minStart {
			minStart = spans[i].StartTimeMS
		}
		if end := spans[i].StartTimeMS + spans[i].DurationMS; end > maxEnd {
			maxEnd = end
		}
	}

	roots := make([]int, 0, 2)
	for i := range spans {
		spans[i].OffsetMS = spans[i].StartTimeMS - minStart
		if p := spans[i].ParentSpanID; p != "" {
			if _, ok := byID[p]; ok {
				children[p] = append(children[p], i)
				continue
			}
		}
		roots = append(roots, i)
	}

	ordered := make([]TraceSpan, 0, len(spans))
	visited := make([]bool, len(spans))
	var walk func(idx, depth int)
	walk = func(idx, depth int) {
		if visited[idx] {
			return
		}
		visited[idx] = true
		sp := spans[idx]
		sp.Depth = depth
		ordered = append(ordered, sp)
		for _, ch := range children[sp.SpanID] {
			walk(ch, depth+1)
		}
	}
	for _, r := range roots {
		walk(r, 0)
	}
	for i := range spans {
		if !visited[i] {
			walk(i, 0)
		}
	}

	services := make([]string, 0, len(svcSet))
	for s := range svcSet {
		services = append(services, s)
	}
	sort.Strings(services)

	rootSvc := ordered[0].Service
	return &TraceDetailResponse{
		ConnectionID: sc.ID,
		Provider:     sc.Provider,
		TraceID:      traceID,
		RootService:  rootSvc,
		DurationMS:   maxEnd - minStart,
		StartTimeMS:  int64(minStart),
		SpanCount:    len(ordered),
		ErrorCount:   errCount,
		Services:     services,
		Spans:        ordered,
	}
}

type otlpAttr struct {
	Key   string `json:"key"`
	Value struct {
		StringValue *string  `json:"stringValue"`
		IntValue    any      `json:"intValue"`
		DoubleValue *float64 `json:"doubleValue"`
		BoolValue   *bool    `json:"boolValue"`
	} `json:"value"`
}

func (a otlpAttr) valueString() string {
	switch {
	case a.Value.StringValue != nil:
		return *a.Value.StringValue
	case a.Value.IntValue != nil:
		return stringFromAny(a.Value.IntValue)
	case a.Value.DoubleValue != nil:
		return strconv.FormatFloat(*a.Value.DoubleValue, 'f', -1, 64)
	case a.Value.BoolValue != nil:
		return strconv.FormatBool(*a.Value.BoolValue)
	default:
		return ""
	}
}

func isOTLPErrorStatus(code any, tags map[string]string) bool {
	switch v := code.(type) {
	case float64:
		if int(v) == 2 {
			return true
		}
	case string:
		if strings.Contains(strings.ToUpper(v), "ERROR") || v == "2" {
			return true
		}
	}
	if tags["error"] == "true" {
		return true
	}
	if sc, err := strconv.Atoi(tags["http.response.status_code"]); err == nil && sc >= 500 {
		return true
	}
	if sc, err := strconv.Atoi(tags["http.status_code"]); err == nil && sc >= 500 {
		return true
	}
	return false
}

func normalizeSpanHex(raw string) string {
	s := strings.TrimSpace(raw)
	if s == "" {
		return ""
	}
	if _, err := hex.DecodeString(s); err == nil {
		return s
	}
	if dec, err := base64.StdEncoding.DecodeString(s); err == nil && len(dec) > 0 {
		return hex.EncodeToString(dec)
	}
	return s
}

func extractTimestampMS(v any) int64 {
	switch t := v.(type) {
	case float64:
		if t > 1e15 {
			return int64(t / 1e6)
		}
		if t > 1e12 {
			return int64(t)
		}
		return int64(t * 1000)
	case string:
		if parsed, err := time.Parse(time.RFC3339Nano, t); err == nil {
			return parsed.UnixMilli()
		}
		if parsed, err := time.Parse("2006-01-02 15:04:05", t); err == nil {
			return parsed.UnixMilli()
		}
		if n, err := strconv.ParseInt(t, 10, 64); err == nil {
			if n > 1e15 {
				return n / 1e6
			}
			if n > 1e12 {
				return n
			}
			return n * 1000
		}
	}
	return time.Now().UnixMilli()
}

func stringFromAny(v any) string {
	switch x := v.(type) {
	case nil:
		return ""
	case string:
		return x
	case float64:
		if x == math.Trunc(x) {
			return strconv.FormatInt(int64(x), 10)
		}
		return strconv.FormatFloat(x, 'f', -1, 64)
	case bool:
		return strconv.FormatBool(x)
	default:
		return fmt.Sprintf("%v", x)
	}
}

func intFromAny(v any) int {
	switch x := v.(type) {
	case float64:
		return int(x)
	case int:
		return x
	case string:
		n, _ := strconv.Atoi(x)
		return n
	default:
		return 0
	}
}

func truncateStr(s string, max int) string {
	if len(s) <= max {
		return s
	}
	return s[:max] + "…"
}

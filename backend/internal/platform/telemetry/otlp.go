package telemetry

import (
	"bytes"
	"crypto/rand"
	"encoding/hex"
	"encoding/json"
	"net/http"
	"strconv"
	"strings"
	"sync"
	"time"
)

const (
	SpanKindInternal = 1
	SpanKindServer   = 2
	SpanKindClient   = 3

	HeaderRequestID    = "X-Request-Id"
	HeaderParentSpanID = "X-Parent-Span-Id"
)

type Attr struct {
	Key string
	Val string
}

type SpanContext struct {
	TraceID      string
	SpanID       string
	ParentSpanID string
}

type otlpSpan struct {
	TraceID           string     `json:"traceId"`
	SpanID            string     `json:"spanId"`
	ParentSpanID      string     `json:"parentSpanId,omitempty"`
	Name              string     `json:"name"`
	Kind              int        `json:"kind"`
	StartTimeUnixNano string     `json:"startTimeUnixNano"`
	EndTimeUnixNano   string     `json:"endTimeUnixNano"`
	Attributes        []otlpAttr `json:"attributes,omitempty"`
	Status            otlpStatus `json:"status"`
}

type otlpAttr struct {
	Key   string       `json:"key"`
	Value otlpAttrVal  `json:"value"`
}

type otlpAttrVal struct {
	StringValue string `json:"stringValue"`
}

type otlpStatus struct {
	Code    int    `json:"code"`
	Message string `json:"message,omitempty"`
}

type Tracer struct {
	service  string
	instance string
	endpoint string
	ch       chan otlpSpan
	stop     chan struct{}
	wg       sync.WaitGroup
	client   *http.Client
}

func NewTracer(service, instance, tempoURL string) *Tracer {
	endpoint := strings.TrimRight(tempoURL, "/")
	if endpoint != "" && !strings.HasSuffix(endpoint, "/v1/traces") {
		endpoint += "/v1/traces"
	}
	t := &Tracer{
		service:  service,
		instance: instance,
		endpoint: endpoint,
		ch:       make(chan otlpSpan, 2048),
		stop:     make(chan struct{}),
		client:   &http.Client{Timeout: 2 * time.Second},
	}
	if t.endpoint != "" {
		t.wg.Add(1)
		go t.drain()
	}
	return t
}

func (t *Tracer) Close() {
	if t == nil || t.endpoint == "" {
		return
	}
	close(t.stop)
	t.wg.Wait()
}

func Extract(r *http.Request) SpanContext {
	traceID := strings.ToLower(strings.TrimSpace(r.Header.Get(HeaderRequestID)))
	if !isHexLen(traceID, 32) {
		traceID = randHex(16)
	}
	parentID := strings.ToLower(strings.TrimSpace(r.Header.Get(HeaderParentSpanID)))
	if !isHexLen(parentID, 16) {
		// QUIRK: aurora-gateway derives its root edge span_id from the trailing 16 hex chars of x-request-id.
		parentID = traceID[16:32]
	}
	return SpanContext{
		TraceID:      traceID,
		SpanID:       randHex(8),
		ParentSpanID: parentID,
	}
}

func Inject(req *http.Request, sc SpanContext) {
	if sc.TraceID != "" {
		req.Header.Set(HeaderRequestID, sc.TraceID)
	}
	if sc.SpanID != "" {
		req.Header.Set(HeaderParentSpanID, sc.SpanID)
	}
}

func (t *Tracer) StartServerSpan(w http.ResponseWriter, r *http.Request, op string) (SpanContext, func(statusCode int, attrs ...Attr)) {
	sc := Extract(r)
	if w != nil && sc.TraceID != "" {
		w.Header().Set("X-Trace-Id", sc.TraceID)
	}
	start := time.Now()
	return sc, func(statusCode int, attrs ...Attr) {
		if t == nil || t.endpoint == "" {
			return
		}
		code := 1
		msg := ""
		if statusCode >= 500 {
			code = 2
			msg = http.StatusText(statusCode)
		}
		spanAttrs := make([]otlpAttr, 0, len(attrs)+4)
		spanAttrs = append(spanAttrs,
			otlpAttr{Key: "http.method", Value: otlpAttrVal{StringValue: r.Method}},
			otlpAttr{Key: "http.route", Value: otlpAttrVal{StringValue: r.URL.Path}},
			otlpAttr{Key: "http.status_code", Value: otlpAttrVal{StringValue: strconv.Itoa(statusCode)}},
			otlpAttr{Key: "service.instance.id", Value: otlpAttrVal{StringValue: t.instance}},
		)
		for _, a := range attrs {
			spanAttrs = append(spanAttrs, otlpAttr{Key: a.Key, Value: otlpAttrVal{StringValue: a.Val}})
		}
		t.emit(otlpSpan{
			TraceID:           sc.TraceID,
			SpanID:            sc.SpanID,
			ParentSpanID:      sc.ParentSpanID,
			Name:              op,
			Kind:              SpanKindServer,
			StartTimeUnixNano: strconv.FormatInt(start.UnixNano(), 10),
			EndTimeUnixNano:   strconv.FormatInt(time.Now().UnixNano(), 10),
			Attributes:        spanAttrs,
			Status:            otlpStatus{Code: code, Message: msg},
		})
	}
}

func (t *Tracer) StartChildSpan(parent SpanContext, op string, kind int) (SpanContext, func(err error, attrs ...Attr)) {
	child := SpanContext{
		TraceID:      parent.TraceID,
		SpanID:       randHex(8),
		ParentSpanID: parent.SpanID,
	}
	start := time.Now()
	return child, func(err error, attrs ...Attr) {
		if t == nil || t.endpoint == "" {
			return
		}
		code := 1
		msg := ""
		if err != nil {
			code = 2
			msg = err.Error()
		}
		spanAttrs := make([]otlpAttr, 0, len(attrs)+1)
		spanAttrs = append(spanAttrs, otlpAttr{Key: "service.instance.id", Value: otlpAttrVal{StringValue: t.instance}})
		for _, a := range attrs {
			spanAttrs = append(spanAttrs, otlpAttr{Key: a.Key, Value: otlpAttrVal{StringValue: a.Val}})
		}
		t.emit(otlpSpan{
			TraceID:           child.TraceID,
			SpanID:            child.SpanID,
			ParentSpanID:      child.ParentSpanID,
			Name:              op,
			Kind:              kind,
			StartTimeUnixNano: strconv.FormatInt(start.UnixNano(), 10),
			EndTimeUnixNano:   strconv.FormatInt(time.Now().UnixNano(), 10),
			Attributes:        spanAttrs,
			Status:            otlpStatus{Code: code, Message: msg},
		})
	}
}

func (t *Tracer) emit(s otlpSpan) {
	select {
	case t.ch <- s:
	default:
	}
}

func (t *Tracer) drain() {
	defer t.wg.Done()
	ticker := time.NewTicker(250 * time.Millisecond)
	defer ticker.Stop()
	batch := make([]otlpSpan, 0, 64)

	flush := func() {
		if len(batch) == 0 {
			return
		}
		t.sendBatch(batch)
		batch = batch[:0]
	}

	for {
		select {
		case s := <-t.ch:
			batch = append(batch, s)
			if len(batch) >= 64 {
				flush()
			}
		case <-ticker.C:
			flush()
		case <-t.stop:
			for {
				select {
				case s := <-t.ch:
					batch = append(batch, s)
					if len(batch) >= 64 {
						flush()
					}
				default:
					flush()
					return
				}
			}
		}
	}
}

func (t *Tracer) sendBatch(spans []otlpSpan) {
	payload := map[string]any{
		"resourceSpans": []any{
			map[string]any{
				"resource": map[string]any{
					"attributes": []otlpAttr{
						{Key: "service.name", Value: otlpAttrVal{StringValue: t.service}},
						{Key: "service.instance.id", Value: otlpAttrVal{StringValue: t.instance}},
					},
				},
				"scopeSpans": []any{
					map[string]any{
						"scope": map[string]any{"name": "aurora-social"},
						"spans": spans,
					},
				},
			},
		},
	}
	body, err := json.Marshal(payload)
	if err != nil {
		return
	}
	req, err := http.NewRequest(http.MethodPost, t.endpoint, bytes.NewReader(body))
	if err != nil {
		return
	}
	req.Header.Set("Content-Type", "application/json")
	resp, err := t.client.Do(req)
	if err != nil {
		return
	}
	_ = resp.Body.Close()
}

func randHex(nBytes int) string {
	b := make([]byte, nBytes)
	_, _ = rand.Read(b)
	return hex.EncodeToString(b)
}

func isHexLen(s string, want int) bool {
	if len(s) != want {
		return false
	}
	for i := 0; i < len(s); i++ {
		c := s[i]
		if !((c >= '0' && c <= '9') || (c >= 'a' && c <= 'f')) {
			return false
		}
	}
	return true
}

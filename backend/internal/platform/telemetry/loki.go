package telemetry

import (
	"bytes"
	"encoding/json"
	"net/http"
	"strconv"
	"strings"
	"sync"
	"time"
)

type logEntry struct {
	tsNano string
	line   string
}

type LogShipper struct {
	service  string
	instance string
	endpoint string
	ch       chan logEntry
	stop     chan struct{}
	wg       sync.WaitGroup
	client   *http.Client
}

func NewLogShipper(service, instance, lokiURL string) *LogShipper {
	ep := strings.TrimRight(strings.TrimSpace(lokiURL), "/")
	if ep != "" && !strings.HasSuffix(ep, "/loki/api/v1/push") {
		ep += "/loki/api/v1/push"
	}
	l := &LogShipper{
		service:  service,
		instance: instance,
		endpoint: ep,
		ch:       make(chan logEntry, 2048),
		stop:     make(chan struct{}),
		client:   &http.Client{Timeout: 2 * time.Second},
	}
	if l.endpoint != "" {
		l.wg.Add(1)
		go l.drain()
	}
	return l
}

func (l *LogShipper) Close() {
	if l == nil || l.endpoint == "" {
		return
	}
	close(l.stop)
	l.wg.Wait()
}

func (l *LogShipper) Record(traceID, method, path string, status int, dur time.Duration, fields map[string]any) {
	if l == nil || l.endpoint == "" {
		return
	}
	rec := map[string]any{
		"service":    l.service,
		"instance":   l.instance,
		"trace_id":   traceID,
		"method":     method,
		"path":       path,
		"status":     status,
		"latency_ms": float64(dur.Microseconds()) / 1000.0,
	}
	for k, v := range fields {
		rec[k] = v
	}
	raw, err := json.Marshal(rec)
	if err != nil {
		return
	}
	select {
	case l.ch <- logEntry{tsNano: strconv.FormatInt(time.Now().UnixNano(), 10), line: string(raw)}:
	default:
	}
}

func (l *LogShipper) drain() {
	defer l.wg.Done()
	ticker := time.NewTicker(400 * time.Millisecond)
	defer ticker.Stop()
	batch := make([]logEntry, 0, 64)

	flush := func() {
		if len(batch) == 0 {
			return
		}
		values := make([][2]string, len(batch))
		for i, e := range batch {
			values[i] = [2]string{e.tsNano, e.line}
		}
		payload := map[string]any{
			"streams": []any{
				map[string]any{
					"stream": map[string]string{
						"app":      "pulse-social",
						"service":  l.service,
						"instance": l.instance,
					},
					"values": values,
				},
			},
		}
		body, err := json.Marshal(payload)
		if err == nil {
			req, err := http.NewRequest(http.MethodPost, l.endpoint, bytes.NewReader(body))
			if err == nil {
				req.Header.Set("Content-Type", "application/json")
				if resp, err := l.client.Do(req); err == nil {
					_ = resp.Body.Close()
				}
			}
		}
		batch = batch[:0]
	}

	for {
		select {
		case e := <-l.ch:
			batch = append(batch, e)
			if len(batch) >= 64 {
				flush()
			}
		case <-ticker.C:
			flush()
		case <-l.stop:
			for {
				select {
				case e := <-l.ch:
					batch = append(batch, e)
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

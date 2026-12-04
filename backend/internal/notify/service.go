package notify

import (
	"context"
	"encoding/json"
	"fmt"
	"net/http"
	"strconv"
	"strings"
	"sync"
	"time"

	"aurora-backend/internal/platform/cache"
	"aurora-backend/internal/platform/httpx"
	"aurora-backend/internal/platform/telemetry"
)

const pubsubChannel = "social:notify:events"

type Config struct {
	Instance  string
	JWTSecret []byte
	Cache     *cache.Client
	Tracer    *telemetry.Tracer
	Logs      *telemetry.LogShipper
}

type Service struct {
	store     *Store
	instance  string
	jwtSecret []byte
	cache     *cache.Client
	tracer    *telemetry.Tracer
	logs      *telemetry.LogShipper

	mu   sync.RWMutex
	subs map[string]map[chan NotificationProjection]struct{}
}

func NewService(store *Store, cfg Config) *Service {
	return &Service{
		store:     store,
		instance:  cfg.Instance,
		jwtSecret: cfg.JWTSecret,
		cache:     cfg.Cache,
		tracer:    cfg.Tracer,
		logs:      cfg.Logs,
		subs:      make(map[string]map[chan NotificationProjection]struct{}),
	}
}

func (s *Service) StartPubSubListener(ctx context.Context) {
	if !s.cache.Enabled() {
		return
	}
	go func() {
		ps := s.cache.Raw().Subscribe(ctx, pubsubChannel)
		defer ps.Close()
		ch := ps.Channel()
		for {
			select {
			case <-ctx.Done():
				return
			case msg, ok := <-ch:
				if !ok {
					return
				}
				var item NotificationProjection
				if json.Unmarshal([]byte(msg.Payload), &item) == nil {
					s.publishLocal(item)
				}
			}
		}
	}()
}

func (s *Service) RegisterRoutes(mux *http.ServeMux) {
	mux.HandleFunc("GET /healthz", httpx.HealthHandler("social-notify", s.instance))
	mux.HandleFunc("GET /api/social/notifications", s.handleList)
	mux.HandleFunc("POST /api/social/notifications/read", s.handleMarkRead)
	mux.HandleFunc("GET /api/social/notifications/stream", s.handleStream)
	mux.HandleFunc("POST /internal/events", s.handleInternalEvent)
}

func (s *Service) handleList(w http.ResponseWriter, r *http.Request) {
	start := time.Now()
	sc, finish := s.tracer.StartServerSpan(w, r, "GET /api/social/notifications")
	status := http.StatusOK
	defer func() {
		finish(status)
		s.logs.Record(sc.TraceID, r.Method, r.URL.Path, status, time.Since(start), nil)
	}()

	user, err := httpx.ResolveUser(r, s.jwtSecret)
	if err != nil {
		status = http.StatusUnauthorized
		httpx.WriteError(w, status, err.Error())
		return
	}
	limit, _ := strconv.Atoi(r.URL.Query().Get("limit"))
	if limit <= 0 || limit > 50 {
		limit = 20
	}

	_, endDB := s.tracer.StartChildSpan(sc, "postgres.inbox_cte", telemetry.SpanKindInternal)
	inbox, err := s.store.ListInbox(r.Context(), user, limit)
	endDB(err, telemetry.Attr{Key: "db.system", Val: "postgresql"})
	if err != nil {
		status = http.StatusInternalServerError
		httpx.WriteError(w, status, "failed to list notifications")
		return
	}
	httpx.WriteJSON(w, status, inbox)
}

func (s *Service) handleMarkRead(w http.ResponseWriter, r *http.Request) {
	start := time.Now()
	sc, finish := s.tracer.StartServerSpan(w, r, "POST /api/social/notifications/read")
	status := http.StatusOK
	defer func() {
		finish(status)
		s.logs.Record(sc.TraceID, r.Method, r.URL.Path, status, time.Since(start), nil)
	}()

	user, err := httpx.ResolveUser(r, s.jwtSecret)
	if err != nil {
		status = http.StatusUnauthorized
		httpx.WriteError(w, status, err.Error())
		return
	}

	_, endDB := s.tracer.StartChildSpan(sc, "postgres.mark_read", telemetry.SpanKindInternal)
	updated, err := s.store.MarkAllRead(r.Context(), user)
	endDB(err, telemetry.Attr{Key: "db.system", Val: "postgresql"})
	if err != nil {
		status = http.StatusInternalServerError
		httpx.WriteError(w, status, "failed to mark notifications read")
		return
	}
	httpx.WriteJSON(w, status, map[string]any{"marked_read": updated})
}

func (s *Service) handleStream(w http.ResponseWriter, r *http.Request) {
	_, finish := s.tracer.StartServerSpan(w, r, "GET /api/social/notifications/stream")
	status := http.StatusOK
	defer func() { finish(status) }()

	user, err := httpx.ResolveUser(r, s.jwtSecret)
	if err != nil {
		status = http.StatusUnauthorized
		httpx.WriteError(w, status, err.Error())
		return
	}
	flusher, ok := w.(http.Flusher)
	if !ok {
		status = http.StatusInternalServerError
		httpx.WriteError(w, status, "streaming unsupported")
		return
	}

	w.Header().Set("Content-Type", "text/event-stream")
	w.Header().Set("Cache-Control", "no-cache")
	w.Header().Set("Connection", "keep-alive")
	w.WriteHeader(http.StatusOK)

	ch := s.subscribe(user)
	defer s.unsubscribe(user, ch)

	fmt.Fprintf(w, "event: connected\ndata: {\"user\":%q}\n\n", user)
	flusher.Flush()

	heartbeat := time.NewTicker(15 * time.Second)
	defer heartbeat.Stop()

	for {
		select {
		case <-r.Context().Done():
			return
		case <-heartbeat.C:
			fmt.Fprint(w, ": ping\n\n")
			flusher.Flush()
		case ev := <-ch:
			data, _ := json.Marshal(ev)
			fmt.Fprintf(w, "event: notification\ndata: %s\n\n", data)
			flusher.Flush()
		}
	}
}

func (s *Service) handleInternalEvent(w http.ResponseWriter, r *http.Request) {
	start := time.Now()
	sc, finish := s.tracer.StartServerSpan(w, r, "POST /internal/events")
	status := http.StatusAccepted
	defer func() {
		finish(status)
		s.logs.Record(sc.TraceID, r.Method, r.URL.Path, status, time.Since(start), nil)
	}()

	var cmd EventCommand
	if err := httpx.DecodeJSON(r, &cmd); err != nil {
		status = http.StatusBadRequest
		httpx.WriteError(w, status, "invalid event payload")
		return
	}
	cmd.Recipient = strings.TrimSpace(cmd.Recipient)
	cmd.Actor = strings.TrimSpace(cmd.Actor)
	cmd.Kind = strings.TrimSpace(cmd.Kind)
	if cmd.Recipient == "" || cmd.Actor == "" || cmd.Kind == "" {
		status = http.StatusBadRequest
		httpx.WriteError(w, status, "recipient, actor, and kind are required")
		return
	}

	_, endDB := s.tracer.StartChildSpan(sc, "postgres.insert_notification", telemetry.SpanKindInternal)
	item, err := s.store.InsertEvent(r.Context(), cmd)
	endDB(err, telemetry.Attr{Key: "db.system", Val: "postgresql"}, telemetry.Attr{Key: "notify.kind", Val: cmd.Kind})
	if err != nil {
		status = http.StatusInternalServerError
		httpx.WriteError(w, status, "failed to persist notification")
		return
	}

	if s.cache.Enabled() {
		_, endPub := s.tracer.StartChildSpan(sc, "redis.publish_notification", telemetry.SpanKindClient)
		raw, _ := json.Marshal(item)
		pubErr := s.cache.Raw().Publish(r.Context(), pubsubChannel, raw).Err()
		endPub(pubErr, telemetry.Attr{Key: "cache.system", Val: "redis"}, telemetry.Attr{Key: "messaging.destination", Val: pubsubChannel})
	} else {
		_, endPush := s.tracer.StartChildSpan(sc, "notify.sse_fanout", telemetry.SpanKindInternal)
		delivered := s.publishLocal(item)
		endPush(nil, telemetry.Attr{Key: "notify.subscribers", Val: strconv.Itoa(delivered)})
	}

	httpx.WriteJSON(w, status, item)
}

func (s *Service) subscribe(user string) chan NotificationProjection {
	ch := make(chan NotificationProjection, 16)
	s.mu.Lock()
	if s.subs[user] == nil {
		s.subs[user] = make(map[chan NotificationProjection]struct{})
	}
	s.subs[user][ch] = struct{}{}
	s.mu.Unlock()
	return ch
}

func (s *Service) unsubscribe(user string, ch chan NotificationProjection) {
	s.mu.Lock()
	if m := s.subs[user]; m != nil {
		delete(m, ch)
		if len(m) == 0 {
			delete(s.subs, user)
		}
	}
	s.mu.Unlock()
}

func (s *Service) publishLocal(item NotificationProjection) int {
	s.mu.RLock()
	defer s.mu.RUnlock()
	m := s.subs[item.Recipient]
	delivered := 0
	for ch := range m {
		select {
		case ch <- item:
			delivered++
		default:
		}
	}
	return delivered
}

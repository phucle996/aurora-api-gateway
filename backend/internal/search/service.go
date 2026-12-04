package search

import (
	"encoding/json"
	"errors"
	"net/http"
	"strconv"
	"strings"
	"time"

	"aurora-backend/internal/platform/cache"
	"aurora-backend/internal/platform/httpx"
	"aurora-backend/internal/platform/telemetry"
)

type Config struct {
	Instance string
	Cache    *cache.Client
	Tracer   *telemetry.Tracer
	Logs     *telemetry.LogShipper
}

type Service struct {
	store    *Store
	instance string
	cache    *cache.Client
	tracer   *telemetry.Tracer
	logs     *telemetry.LogShipper
}

func NewService(store *Store, cfg Config) *Service {
	return &Service{
		store:    store,
		instance: cfg.Instance,
		cache:    cfg.Cache,
		tracer:   cfg.Tracer,
		logs:     cfg.Logs,
	}
}

func (s *Service) RegisterRoutes(mux *http.ServeMux) {
	mux.HandleFunc("GET /healthz", httpx.HealthHandler("social-search", s.instance))
	mux.HandleFunc("GET /api/social/search", s.handleSearch)
	mux.HandleFunc("GET /api/social/search/trending", s.handleTrending)
	mux.HandleFunc("POST /internal/index", s.handleInternalIndex)
	mux.HandleFunc("DELETE /internal/index/{id}", s.handleInternalDelete)
}

func (s *Service) handleSearch(w http.ResponseWriter, r *http.Request) {
	start := time.Now()
	sc, finish := s.tracer.StartServerSpan(w, r, "GET /api/social/search")
	status := http.StatusOK
	cacheHit := false
	defer func() {
		finish(status)
		s.logs.Record(sc.TraceID, r.Method, r.URL.Path, status, time.Since(start), map[string]any{"cache_hit": cacheHit})
	}()

	q := strings.TrimSpace(r.URL.Query().Get("q"))
	if q == "" {
		status = http.StatusBadRequest
		httpx.WriteError(w, status, "query parameter q is required")
		return
	}
	lower := strings.ToLower(q)
	if lower == "boom" || lower == "timeout" {
		_, endFault := s.tracer.StartChildSpan(sc, "search.fault_injected", telemetry.SpanKindInternal)
		time.Sleep(15 * time.Millisecond)
		endFault(errors.New("simulated search shard unavailable"), telemetry.Attr{Key: "search.query", Val: q})
		status = http.StatusServiceUnavailable
		httpx.WriteError(w, status, "search shard temporarily unavailable")
		return
	}

	limit, _ := strconv.Atoi(r.URL.Query().Get("limit"))
	if limit <= 0 || limit > 50 {
		limit = 20
	}

	cacheKey := "search:q:" + lower + ":" + strconv.Itoa(limit)
	if s.cache.Enabled() {
		_, endGet := s.tracer.StartChildSpan(sc, "redis.get_search_cache", telemetry.SpanKindClient)
		raw, err := s.cache.Raw().Get(r.Context(), cacheKey).Bytes()
		if err == nil {
			var hits []SearchHitProjection
			if json.Unmarshal(raw, &hits) == nil {
				cacheHit = true
				endGet(nil, telemetry.Attr{Key: "cache.system", Val: "redis"}, telemetry.Attr{Key: "cache.hit", Val: "true"})
				httpx.WriteJSON(w, status, map[string]any{
					"query":      q,
					"count":      len(hits),
					"elapsed_ms": time.Since(start).Milliseconds(),
					"cached":     true,
					"hits":       hits,
				})
				return
			}
		}
		endGet(nil, telemetry.Attr{Key: "cache.system", Val: "redis"}, telemetry.Attr{Key: "cache.hit", Val: "false"})
	}

	_, endDB := s.tracer.StartChildSpan(sc, "postgres.fts_gin_query", telemetry.SpanKindInternal)
	hits, err := s.store.Search(r.Context(), q, limit)
	endDB(err, telemetry.Attr{Key: "db.system", Val: "postgresql"}, telemetry.Attr{Key: "search.query", Val: q})
	if err != nil {
		status = http.StatusInternalServerError
		httpx.WriteError(w, status, "search execution failed")
		return
	}

	if s.cache.Enabled() {
		if raw, err := json.Marshal(hits); err == nil {
			_, endSet := s.tracer.StartChildSpan(sc, "redis.set_search_cache", telemetry.SpanKindClient)
			_ = s.cache.Raw().Set(r.Context(), cacheKey, raw, 15*time.Second).Err()
			endSet(nil, telemetry.Attr{Key: "cache.system", Val: "redis"})
		}
	}

	httpx.WriteJSON(w, status, map[string]any{
		"query":      q,
		"count":      len(hits),
		"elapsed_ms": time.Since(start).Milliseconds(),
		"cached":     false,
		"hits":       hits,
	})
}

func (s *Service) handleTrending(w http.ResponseWriter, r *http.Request) {
	start := time.Now()
	sc, finish := s.tracer.StartServerSpan(w, r, "GET /api/social/search/trending")
	status := http.StatusOK
	cacheHit := false
	defer func() {
		finish(status)
		s.logs.Record(sc.TraceID, r.Method, r.URL.Path, status, time.Since(start), map[string]any{"cache_hit": cacheHit})
	}()

	const key = "search:trending"
	if s.cache.Enabled() {
		_, endGet := s.tracer.StartChildSpan(sc, "redis.get_trending", telemetry.SpanKindClient)
		raw, err := s.cache.Raw().Get(r.Context(), key).Bytes()
		if err == nil {
			var tags []TrendingTagProjection
			if json.Unmarshal(raw, &tags) == nil {
				cacheHit = true
				endGet(nil, telemetry.Attr{Key: "cache.system", Val: "redis"}, telemetry.Attr{Key: "cache.hit", Val: "true"})
				w.Header().Set("Cache-Control", "public, max-age=15")
				httpx.WriteJSON(w, status, map[string]any{"tags": tags})
				return
			}
		}
		endGet(nil, telemetry.Attr{Key: "cache.system", Val: "redis"}, telemetry.Attr{Key: "cache.hit", Val: "false"})
	}

	_, endDB := s.tracer.StartChildSpan(sc, "postgres.trending_tags_cte", telemetry.SpanKindInternal)
	tags, err := s.store.TrendingTags(r.Context(), 10)
	endDB(err, telemetry.Attr{Key: "db.system", Val: "postgresql"})
	if err != nil {
		status = http.StatusInternalServerError
		httpx.WriteError(w, status, "failed to compute trending tags")
		return
	}

	if s.cache.Enabled() {
		if raw, err := json.Marshal(tags); err == nil {
			_, endSet := s.tracer.StartChildSpan(sc, "redis.set_trending", telemetry.SpanKindClient)
			_ = s.cache.Raw().Set(r.Context(), key, raw, 30*time.Second).Err()
			endSet(nil, telemetry.Attr{Key: "cache.system", Val: "redis"})
		}
	}

	w.Header().Set("Cache-Control", "public, max-age=15")
	httpx.WriteJSON(w, status, map[string]any{"tags": tags})
}

func (s *Service) handleInternalIndex(w http.ResponseWriter, r *http.Request) {
	start := time.Now()
	sc, finish := s.tracer.StartServerSpan(w, r, "POST /internal/index")
	status := http.StatusAccepted
	defer func() {
		finish(status)
		s.logs.Record(sc.TraceID, r.Method, r.URL.Path, status, time.Since(start), nil)
	}()

	var cmd IndexedPostCommand
	if err := httpx.DecodeJSON(r, &cmd); err != nil || cmd.PostID <= 0 {
		status = http.StatusBadRequest
		httpx.WriteError(w, status, "invalid index payload")
		return
	}

	_, endDB := s.tracer.StartChildSpan(sc, "postgres.tsvector_upsert", telemetry.SpanKindInternal)
	err := s.store.Upsert(r.Context(), cmd)
	endDB(err, telemetry.Attr{Key: "db.system", Val: "postgresql"})
	if err != nil {
		status = http.StatusInternalServerError
		httpx.WriteError(w, status, "failed to index post")
		return
	}

	if s.cache.Enabled() {
		_, endInv := s.tracer.StartChildSpan(sc, "redis.del_trending", telemetry.SpanKindClient)
		_ = s.cache.Raw().Del(r.Context(), "search:trending").Err()
		endInv(nil, telemetry.Attr{Key: "cache.system", Val: "redis"})
	}
	httpx.WriteJSON(w, status, map[string]any{"indexed": cmd.PostID})
}

func (s *Service) handleInternalDelete(w http.ResponseWriter, r *http.Request) {
	start := time.Now()
	sc, finish := s.tracer.StartServerSpan(w, r, "DELETE /internal/index/{id}")
	status := http.StatusNoContent
	defer func() {
		finish(status)
		s.logs.Record(sc.TraceID, r.Method, r.URL.Path, status, time.Since(start), nil)
	}()

	postID, err := strconv.ParseInt(r.PathValue("id"), 10, 64)
	if err != nil || postID <= 0 {
		status = http.StatusBadRequest
		httpx.WriteError(w, status, "invalid post id")
		return
	}

	_, endDB := s.tracer.StartChildSpan(sc, "postgres.tsvector_delete", telemetry.SpanKindInternal)
	err = s.store.Delete(r.Context(), postID)
	endDB(err, telemetry.Attr{Key: "db.system", Val: "postgresql"})
	if err != nil {
		status = http.StatusInternalServerError
		httpx.WriteError(w, status, "failed to delete index entry")
		return
	}
	if s.cache.Enabled() {
		_ = s.cache.Raw().Del(r.Context(), "search:trending").Err()
	}
	w.WriteHeader(status)
}

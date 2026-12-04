package feed

import (
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"net/http"
	"strconv"
	"strings"
	"time"

	"aurora-backend/internal/platform/cache"
	"aurora-backend/internal/platform/httpx"
	"aurora-backend/internal/platform/telemetry"
)

type Config struct {
	Instance  string
	JWTSecret []byte
	AuthURL   string
	SearchURL string
	NotifyURL string
	Cache     *cache.Client
	Tracer    *telemetry.Tracer
	Logs      *telemetry.LogShipper
}

type Service struct {
	store     *Store
	instance  string
	jwtSecret []byte
	authURL   string
	searchURL string
	notifyURL string
	cache     *cache.Client
	tracer    *telemetry.Tracer
	logs      *telemetry.LogShipper
	client    *http.Client
}

type CreatePostCommand struct {
	Title string `json:"title"`
	Body  string `json:"body"`
	Tags  string `json:"tags"`
}

type CreateCommentCommand struct {
	Body string `json:"body"`
}

func NewService(store *Store, cfg Config) *Service {
	return &Service{
		store:     store,
		instance:  cfg.Instance,
		jwtSecret: cfg.JWTSecret,
		authURL:   strings.TrimRight(cfg.AuthURL, "/"),
		searchURL: strings.TrimRight(cfg.SearchURL, "/"),
		notifyURL: strings.TrimRight(cfg.NotifyURL, "/"),
		cache:     cfg.Cache,
		tracer:    cfg.Tracer,
		logs:      cfg.Logs,
		client:    &http.Client{Timeout: 2 * time.Second},
	}
}

func (s *Service) RegisterRoutes(mux *http.ServeMux) {
	mux.HandleFunc("GET /healthz", httpx.HealthHandler("social-feed", s.instance))
	mux.HandleFunc("GET /api/social/feed", s.handleListFeed)
	mux.HandleFunc("GET /api/social/feed/prefetch", s.handlePrefetchFeed)
	mux.HandleFunc("GET /api/social/posts/{id}", s.handleGetPost)
	mux.HandleFunc("POST /api/social/posts", s.handleCreatePost)
	mux.HandleFunc("POST /api/social/posts/{id}/like", s.handleToggleLike)
	mux.HandleFunc("POST /api/social/posts/{id}/comments", s.handleAddComment)
	mux.HandleFunc("DELETE /api/social/posts/{id}", s.handleDeletePost)
}

func (s *Service) handleListFeed(w http.ResponseWriter, r *http.Request) {
	start := time.Now()
	sc, finish := s.tracer.StartServerSpan(w, r, "GET /api/social/feed")
	status := http.StatusOK
	logMeta := map[string]any{"replica": s.instance}
	defer func() {
		finish(status, telemetry.Attr{Key: "social.replica", Val: s.instance})
		s.logs.Record(sc.TraceID, r.Method, r.URL.Path, status, time.Since(start), logMeta)
	}()

	limit, _ := strconv.Atoi(r.URL.Query().Get("limit"))
	if limit <= 0 || limit > 50 {
		limit = 15
	}
	offset, _ := strconv.Atoi(r.URL.Query().Get("offset"))
	if offset < 0 {
		offset = 0
	}
	tag := strings.TrimSpace(r.URL.Query().Get("tag"))
	author := strings.TrimSpace(r.URL.Query().Get("author"))
	viewer, _ := httpx.ResolveUser(r, s.jwtSecret)

	var items []FeedPostProjection
	var total int64
	var err error
	source := "postgres_author"

	if author != "" {
		_, endDB := s.tracer.StartChildSpan(sc, "postgres.author_feed_cte", telemetry.SpanKindInternal)
		items, total, err = s.store.ListFeed(r.Context(), limit, offset, tag, author)
		endDB(err, telemetry.Attr{Key: "db.system", Val: "postgresql"})
	} else {
		var ranked rankedFeedResult
		ranked, err = s.readRankedFeed(r.Context(), sc, viewer, tag, limit, offset)
		items = ranked.Items
		total = ranked.Total
		source = ranked.Source
		logMeta["cache_hits"] = ranked.CacheHits
		logMeta["cache_misses"] = ranked.CacheMisses
	}
	logMeta["rank_source"] = source

	if err != nil {
		status = http.StatusInternalServerError
		httpx.WriteError(w, status, "failed to load feed")
		return
	}

	if viewer == "" {
		w.Header().Set("Cache-Control", "public, max-age=8")
	} else {
		w.Header().Set("Cache-Control", "private, max-age=4")
	}
	w.Header().Set("Vary", "Accept-Encoding, Authorization")
	w.Header().Set("X-Social-Replica", s.instance)
	httpx.WriteJSON(w, status, map[string]any{
		"replica":     s.instance,
		"source":      source,
		"limit":       limit,
		"offset":      offset,
		"next_cursor": offset + len(items),
		"has_more":    int64(offset+len(items)) < total,
		"total":       total,
		"items":       items,
	})
}

func (s *Service) handlePrefetchFeed(w http.ResponseWriter, r *http.Request) {
	start := time.Now()
	sc, finish := s.tracer.StartServerSpan(w, r, "GET /api/social/feed/prefetch")
	status := http.StatusOK
	logMeta := map[string]any{"replica": s.instance, "prefetch": true}
	defer func() {
		finish(status, telemetry.Attr{Key: "social.replica", Val: s.instance}, telemetry.Attr{Key: "feed.prefetch", Val: "true"})
		s.logs.Record(sc.TraceID, r.Method, r.URL.Path, status, time.Since(start), logMeta)
	}()

	cursor, _ := strconv.Atoi(r.URL.Query().Get("cursor"))
	if cursor < 0 {
		cursor = 0
	}
	limit, _ := strconv.Atoi(r.URL.Query().Get("limit"))
	if limit <= 0 || limit > 30 {
		limit = 15
	}
	tag := strings.TrimSpace(r.URL.Query().Get("tag"))
	viewer, _ := httpx.ResolveUser(r, s.jwtSecret)

	ranked, err := s.readRankedFeed(r.Context(), sc, viewer, tag, limit, cursor)
	if err != nil {
		status = http.StatusInternalServerError
		httpx.WriteError(w, status, "failed to prefetch feed")
		return
	}

	logMeta["rank_source"] = ranked.Source
	logMeta["cache_hits"] = ranked.CacheHits
	logMeta["cache_misses"] = ranked.CacheMisses
	logMeta["cursor"] = cursor

	nextCursor := cursor + len(ranked.Items)
	w.Header().Set("Cache-Control", "no-store")
	w.Header().Set("X-Social-Replica", s.instance)
	httpx.WriteJSON(w, status, map[string]any{
		"cursor":       cursor,
		"next_cursor":  nextCursor,
		"has_more":     int64(nextCursor) < ranked.Total,
		"total":        ranked.Total,
		"source":       ranked.Source,
		"cache_hits":   ranked.CacheHits,
		"cache_misses": ranked.CacheMisses,
		"items":        ranked.Items,
	})
}

func (s *Service) handleGetPost(w http.ResponseWriter, r *http.Request) {
	start := time.Now()
	sc, finish := s.tracer.StartServerSpan(w, r, "GET /api/social/posts/{id}")
	status := http.StatusOK
	defer func() {
		finish(status, telemetry.Attr{Key: "social.replica", Val: s.instance})
		s.logs.Record(sc.TraceID, r.Method, r.URL.Path, status, time.Since(start), map[string]any{"replica": s.instance})
	}()

	postID, err := strconv.ParseInt(r.PathValue("id"), 10, 64)
	if err != nil || postID <= 0 {
		status = http.StatusBadRequest
		httpx.WriteError(w, status, "invalid post id")
		return
	}

	_, endDB := s.tracer.StartChildSpan(sc, "postgres.post_detail_cte", telemetry.SpanKindInternal)
	post, err := s.store.GetPostDetail(r.Context(), postID)
	endDB(err, telemetry.Attr{Key: "db.system", Val: "postgresql"})
	if errors.Is(err, ErrPostNotFound) {
		status = http.StatusNotFound
		httpx.WriteError(w, status, "post not found")
		return
	}
	if err != nil {
		status = http.StatusInternalServerError
		httpx.WriteError(w, status, "failed to load post")
		return
	}
	w.Header().Set("X-Social-Replica", s.instance)
	httpx.WriteJSON(w, status, post)
}

func (s *Service) handleCreatePost(w http.ResponseWriter, r *http.Request) {
	start := time.Now()
	sc, finish := s.tracer.StartServerSpan(w, r, "POST /api/social/posts")
	status := http.StatusCreated
	defer func() {
		finish(status, telemetry.Attr{Key: "social.replica", Val: s.instance})
		s.logs.Record(sc.TraceID, r.Method, r.URL.Path, status, time.Since(start), map[string]any{"replica": s.instance})
	}()

	author, err := httpx.ResolveUser(r, s.jwtSecret)
	if err != nil {
		status = http.StatusUnauthorized
		httpx.WriteError(w, status, err.Error())
		return
	}
	var cmd CreatePostCommand
	if err := httpx.DecodeJSON(r, &cmd); err != nil {
		status = http.StatusBadRequest
		httpx.WriteError(w, status, "invalid json payload")
		return
	}
	cmd.Title = strings.TrimSpace(cmd.Title)
	cmd.Body = strings.TrimSpace(cmd.Body)
	cmd.Tags = strings.TrimSpace(cmd.Tags)
	if cmd.Title == "" || cmd.Body == "" {
		status = http.StatusBadRequest
		httpx.WriteError(w, status, "title and body are required")
		return
	}

	_, endDB := s.tracer.StartChildSpan(sc, "postgres.insert_post", telemetry.SpanKindInternal)
	post, created, err := s.store.CreatePost(r.Context(), author, cmd.Title, cmd.Body, cmd.Tags)
	endDB(err, telemetry.Attr{Key: "db.system", Val: "postgresql"})
	if err != nil {
		status = http.StatusInternalServerError
		httpx.WriteError(w, status, "failed to create post")
		return
	}

	s.writeThroughPostRank(r.Context(), sc, post, created)

	if s.searchURL != "" {
		s.syncSearchIndex(r.Context(), sc, post)
	}
	if s.notifyURL != "" {
		s.emitNotifyEvent(r.Context(), sc, author, author, "post_published", post.ID, fmt.Sprintf("Published post #%d: %s", post.ID, post.Title))
	}

	w.Header().Set("X-Social-Replica", s.instance)
	httpx.WriteJSON(w, status, post)
}

func (s *Service) handleToggleLike(w http.ResponseWriter, r *http.Request) {
	start := time.Now()
	sc, finish := s.tracer.StartServerSpan(w, r, "POST /api/social/posts/{id}/like")
	status := http.StatusOK
	defer func() {
		finish(status, telemetry.Attr{Key: "social.replica", Val: s.instance})
		s.logs.Record(sc.TraceID, r.Method, r.URL.Path, status, time.Since(start), map[string]any{"replica": s.instance})
	}()

	actor, err := httpx.ResolveUser(r, s.jwtSecret)
	if err != nil {
		status = http.StatusUnauthorized
		httpx.WriteError(w, status, err.Error())
		return
	}
	postID, err := strconv.ParseInt(r.PathValue("id"), 10, 64)
	if err != nil || postID <= 0 {
		status = http.StatusBadRequest
		httpx.WriteError(w, status, "invalid post id")
		return
	}

	_, endDB := s.tracer.StartChildSpan(sc, "postgres.toggle_like", telemetry.SpanKindInternal)
	res, post, created, err := s.store.ToggleLike(r.Context(), postID, actor)
	endDB(err, telemetry.Attr{Key: "db.system", Val: "postgresql"})
	if errors.Is(err, ErrPostNotFound) {
		status = http.StatusNotFound
		httpx.WriteError(w, status, "post not found")
		return
	}
	if err != nil {
		status = http.StatusInternalServerError
		httpx.WriteError(w, status, "failed to update like")
		return
	}

	s.writeThroughPostRank(r.Context(), sc, post, created)

	if res.Liked && s.notifyURL != "" {
		s.emitNotifyEvent(r.Context(), sc, res.Author, actor, "like", postID, fmt.Sprintf("%s liked your post #%d", actor, postID))
	}
	w.Header().Set("X-Social-Replica", s.instance)
	httpx.WriteJSON(w, status, res)
}

func (s *Service) handleAddComment(w http.ResponseWriter, r *http.Request) {
	start := time.Now()
	sc, finish := s.tracer.StartServerSpan(w, r, "POST /api/social/posts/{id}/comments")
	status := http.StatusCreated
	defer func() {
		finish(status, telemetry.Attr{Key: "social.replica", Val: s.instance})
		s.logs.Record(sc.TraceID, r.Method, r.URL.Path, status, time.Since(start), map[string]any{"replica": s.instance})
	}()

	actor, err := httpx.ResolveUser(r, s.jwtSecret)
	if err != nil {
		status = http.StatusUnauthorized
		httpx.WriteError(w, status, err.Error())
		return
	}
	postID, err := strconv.ParseInt(r.PathValue("id"), 10, 64)
	if err != nil || postID <= 0 {
		status = http.StatusBadRequest
		httpx.WriteError(w, status, "invalid post id")
		return
	}
	var cmd CreateCommentCommand
	if err := httpx.DecodeJSON(r, &cmd); err != nil {
		status = http.StatusBadRequest
		httpx.WriteError(w, status, "invalid json payload")
		return
	}
	cmd.Body = strings.TrimSpace(cmd.Body)
	if cmd.Body == "" {
		status = http.StatusBadRequest
		httpx.WriteError(w, status, "comment body is required")
		return
	}

	_, endDB := s.tracer.StartChildSpan(sc, "postgres.insert_comment", telemetry.SpanKindInternal)
	comment, post, created, err := s.store.AddComment(r.Context(), postID, actor, cmd.Body)
	endDB(err, telemetry.Attr{Key: "db.system", Val: "postgresql"})
	if errors.Is(err, ErrPostNotFound) {
		status = http.StatusNotFound
		httpx.WriteError(w, status, "post not found")
		return
	}
	if err != nil {
		status = http.StatusInternalServerError
		httpx.WriteError(w, status, "failed to create comment")
		return
	}

	s.writeThroughPostRank(r.Context(), sc, post, created)

	if s.notifyURL != "" {
		s.emitNotifyEvent(r.Context(), sc, post.Author, actor, "comment", postID, fmt.Sprintf("%s commented on post #%d", actor, postID))
	}
	w.Header().Set("X-Social-Replica", s.instance)
	httpx.WriteJSON(w, status, comment)
}

func (s *Service) handleDeletePost(w http.ResponseWriter, r *http.Request) {
	start := time.Now()
	sc, finish := s.tracer.StartServerSpan(w, r, "DELETE /api/social/posts/{id}")
	status := http.StatusNoContent
	defer func() {
		finish(status, telemetry.Attr{Key: "social.replica", Val: s.instance})
		s.logs.Record(sc.TraceID, r.Method, r.URL.Path, status, time.Since(start), map[string]any{"replica": s.instance})
	}()

	actor, err := httpx.ResolveUser(r, s.jwtSecret)
	if err != nil {
		status = http.StatusUnauthorized
		httpx.WriteError(w, status, err.Error())
		return
	}
	postID, err := strconv.ParseInt(r.PathValue("id"), 10, 64)
	if err != nil || postID <= 0 {
		status = http.StatusBadRequest
		httpx.WriteError(w, status, "invalid post id")
		return
	}

	_, endDB := s.tracer.StartChildSpan(sc, "postgres.delete_post", telemetry.SpanKindInternal)
	tags, err := s.store.DeletePost(r.Context(), postID, actor)
	endDB(err, telemetry.Attr{Key: "db.system", Val: "postgresql"})
	if errors.Is(err, ErrPostNotFound) {
		status = http.StatusNotFound
		httpx.WriteError(w, status, "post not found")
		return
	}
	if errors.Is(err, ErrForbidden) {
		status = http.StatusForbidden
		httpx.WriteError(w, status, "not post author")
		return
	}
	if err != nil {
		status = http.StatusInternalServerError
		httpx.WriteError(w, status, "failed to delete post")
		return
	}

	s.removePostFromRank(r.Context(), sc, postID, tags, actor)

	if s.searchURL != "" {
		s.deleteSearchIndex(r.Context(), sc, postID)
	}
	w.WriteHeader(status)
}

func (s *Service) syncSearchIndex(ctx context.Context, parent telemetry.SpanContext, post FeedPostProjection) {
	rpcSC, endRPC := s.tracer.StartChildSpan(parent, "rpc.search.index", telemetry.SpanKindClient)
	body, _ := json.Marshal(map[string]any{
		"post_id":    post.ID,
		"author":     post.Author,
		"title":      post.Title,
		"body":       post.Body,
		"tags":       post.Tags,
		"created_at": post.CreatedAt,
	})
	req, err := http.NewRequestWithContext(ctx, http.MethodPost, s.searchURL+"/internal/index", bytes.NewReader(body))
	if err != nil {
		endRPC(err)
		return
	}
	req.Header.Set("Content-Type", "application/json")
	telemetry.Inject(req, rpcSC)
	resp, err := s.client.Do(req)
	if err != nil {
		endRPC(err, telemetry.Attr{Key: "peer.service", Val: "social-search"})
		return
	}
	_ = resp.Body.Close()
	endRPC(nil, telemetry.Attr{Key: "peer.service", Val: "social-search"})
}

func (s *Service) deleteSearchIndex(ctx context.Context, parent telemetry.SpanContext, postID int64) {
	rpcSC, endRPC := s.tracer.StartChildSpan(parent, "rpc.search.delete", telemetry.SpanKindClient)
	req, err := http.NewRequestWithContext(ctx, http.MethodDelete, fmt.Sprintf("%s/internal/index/%d", s.searchURL, postID), nil)
	if err != nil {
		endRPC(err)
		return
	}
	telemetry.Inject(req, rpcSC)
	resp, err := s.client.Do(req)
	if err != nil {
		endRPC(err, telemetry.Attr{Key: "peer.service", Val: "social-search"})
		return
	}
	_ = resp.Body.Close()
	endRPC(nil, telemetry.Attr{Key: "peer.service", Val: "social-search"})
}

func (s *Service) emitNotifyEvent(ctx context.Context, parent telemetry.SpanContext, recipient, actor, kind string, postID int64, msg string) {
	rpcSC, endRPC := s.tracer.StartChildSpan(parent, "rpc.notify."+kind, telemetry.SpanKindClient)
	body, _ := json.Marshal(map[string]any{
		"recipient": recipient,
		"actor":     actor,
		"kind":      kind,
		"post_id":   postID,
		"message":   msg,
	})
	req, err := http.NewRequestWithContext(ctx, http.MethodPost, s.notifyURL+"/internal/events", bytes.NewReader(body))
	if err != nil {
		endRPC(err)
		return
	}
	req.Header.Set("Content-Type", "application/json")
	telemetry.Inject(req, rpcSC)
	resp, err := s.client.Do(req)
	if err != nil {
		endRPC(err, telemetry.Attr{Key: "peer.service", Val: "social-notify"})
		return
	}
	_ = resp.Body.Close()
	endRPC(nil, telemetry.Attr{Key: "peer.service", Val: "social-notify"})
}

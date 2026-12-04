package auth

import (
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"net/http"
	"regexp"
	"strconv"
	"strings"
	"time"

	"aurora-backend/internal/platform/cache"
	"aurora-backend/internal/platform/httpx"
	"aurora-backend/internal/platform/telemetry"

	"golang.org/x/crypto/bcrypt"
)

var usernamePattern = regexp.MustCompile(`^[a-z0-9_]{3,32}$`)

type Config struct {
	Instance  string
	JWTSecret []byte
	NotifyURL string
	Cache     *cache.Client
	Tracer    *telemetry.Tracer
	Logs      *telemetry.LogShipper
}

type Service struct {
	store     *Store
	instance  string
	jwtSecret []byte
	notifyURL string
	cache     *cache.Client
	tracer    *telemetry.Tracer
	logs      *telemetry.LogShipper
	client    *http.Client
}

type RegisterCommand struct {
	Username    string `json:"username"`
	Password    string `json:"password"`
	DisplayName string `json:"display_name"`
	Bio         string `json:"bio"`
}

type LoginCommand struct {
	Username string `json:"username"`
	Password string `json:"password"`
}

type UpdateProfileCommand struct {
	DisplayName string `json:"display_name"`
	Bio         string `json:"bio"`
}

type AuthTokenResult struct {
	Token     string `json:"token"`
	Username  string `json:"username"`
	Role      string `json:"role"`
	ExpiresIn int    `json:"expires_in"`
}

func NewService(store *Store, cfg Config) *Service {
	return &Service{
		store:     store,
		instance:  cfg.Instance,
		jwtSecret: cfg.JWTSecret,
		notifyURL: strings.TrimRight(cfg.NotifyURL, "/"),
		cache:     cfg.Cache,
		tracer:    cfg.Tracer,
		logs:      cfg.Logs,
		client:    &http.Client{Timeout: 2 * time.Second},
	}
}

func (s *Service) RegisterRoutes(mux *http.ServeMux) {
	mux.HandleFunc("GET /healthz", httpx.HealthHandler("social-auth", s.instance))
	mux.HandleFunc("POST /api/social/auth/register", s.handleRegister)
	mux.HandleFunc("POST /api/social/auth/login", s.handleLogin)
	mux.HandleFunc("GET /api/social/auth/me", s.handleMe)
	mux.HandleFunc("PATCH /api/social/auth/me", s.handleUpdateMe)
	mux.HandleFunc("GET /api/social/auth/users", s.handleListUsers)
	mux.HandleFunc("GET /api/social/auth/users/{username}", s.handleUserProfile)
	mux.HandleFunc("POST /api/social/auth/users/{username}/follow", s.handleToggleFollow)
	mux.HandleFunc("GET /internal/following/{username}", s.handleInternalFollowing)
}

func (s *Service) handleRegister(w http.ResponseWriter, r *http.Request) {
	start := time.Now()
	sc, finish := s.tracer.StartServerSpan(w, r, "POST /api/social/auth/register")
	status := http.StatusCreated
	defer func() {
		finish(status)
		s.logs.Record(sc.TraceID, r.Method, r.URL.Path, status, time.Since(start), nil)
	}()

	var cmd RegisterCommand
	if err := httpx.DecodeJSON(r, &cmd); err != nil {
		status = http.StatusBadRequest
		httpx.WriteError(w, status, "invalid json payload")
		return
	}
	cmd.Username = strings.ToLower(strings.TrimSpace(cmd.Username))
	if !usernamePattern.MatchString(cmd.Username) {
		status = http.StatusBadRequest
		httpx.WriteError(w, status, "username must be 3-32 lowercase alphanumeric or underscore")
		return
	}
	if len(cmd.Password) < 6 {
		status = http.StatusBadRequest
		httpx.WriteError(w, status, "password must be at least 6 characters")
		return
	}
	if strings.TrimSpace(cmd.DisplayName) == "" {
		cmd.DisplayName = cmd.Username
	}

	_, endDB := s.tracer.StartChildSpan(sc, "postgres.insert_user", telemetry.SpanKindInternal)
	profile, err := s.store.RegisterUser(r.Context(), cmd.Username, cmd.Password, strings.TrimSpace(cmd.DisplayName), strings.TrimSpace(cmd.Bio))
	endDB(err, telemetry.Attr{Key: "db.system", Val: "postgresql"})
	if errors.Is(err, ErrUserExists) {
		status = http.StatusConflict
		httpx.WriteError(w, status, "username already exists")
		return
	}
	if err != nil {
		status = http.StatusInternalServerError
		httpx.WriteError(w, status, "registration failed")
		return
	}

	tok, err := httpx.IssueJWT(s.jwtSecret, profile.Username, profile.Role, 24*time.Hour)
	if err != nil {
		status = http.StatusInternalServerError
		httpx.WriteError(w, status, "token signing failed")
		return
	}
	httpx.WriteJSON(w, status, map[string]any{
		"user":       profile,
		"token":      tok,
		"expires_in": 86400,
	})
}

func (s *Service) handleLogin(w http.ResponseWriter, r *http.Request) {
	start := time.Now()
	sc, finish := s.tracer.StartServerSpan(w, r, "POST /api/social/auth/login")
	status := http.StatusOK
	defer func() {
		finish(status)
		s.logs.Record(sc.TraceID, r.Method, r.URL.Path, status, time.Since(start), nil)
	}()

	var cmd LoginCommand
	if err := httpx.DecodeJSON(r, &cmd); err != nil {
		status = http.StatusBadRequest
		httpx.WriteError(w, status, "invalid json payload")
		return
	}
	username := strings.ToLower(strings.TrimSpace(cmd.Username))
	if username == "" || cmd.Password == "" {
		status = http.StatusBadRequest
		httpx.WriteError(w, status, "username and password are required")
		return
	}

	_, endDB := s.tracer.StartChildSpan(sc, "postgres.select_user_auth", telemetry.SpanKindInternal)
	rec, err := s.store.GetAuthRecord(r.Context(), username)
	endDB(err, telemetry.Attr{Key: "db.system", Val: "postgresql"})
	if err != nil {
		status = http.StatusUnauthorized
		httpx.WriteError(w, status, "invalid credentials")
		return
	}

	_, endBcrypt := s.tracer.StartChildSpan(sc, "crypto.bcrypt_verify", telemetry.SpanKindInternal)
	err = bcrypt.CompareHashAndPassword([]byte(rec.PasswordHash), []byte(cmd.Password))
	endBcrypt(err)
	if err != nil {
		status = http.StatusUnauthorized
		httpx.WriteError(w, status, "invalid credentials")
		return
	}

	tok, err := httpx.IssueJWT(s.jwtSecret, rec.Username, rec.Role, 24*time.Hour)
	if err != nil {
		status = http.StatusInternalServerError
		httpx.WriteError(w, status, "token signing failed")
		return
	}
	httpx.WriteJSON(w, status, AuthTokenResult{
		Token:     tok,
		Username:  rec.Username,
		Role:      rec.Role,
		ExpiresIn: 86400,
	})
}

func (s *Service) handleMe(w http.ResponseWriter, r *http.Request) {
	start := time.Now()
	sc, finish := s.tracer.StartServerSpan(w, r, "GET /api/social/auth/me")
	status := http.StatusOK
	cacheHit := false
	defer func() {
		finish(status)
		s.logs.Record(sc.TraceID, r.Method, r.URL.Path, status, time.Since(start), map[string]any{"cache_hit": cacheHit})
	}()

	user, err := httpx.ResolveUser(r, s.jwtSecret)
	if err != nil {
		status = http.StatusUnauthorized
		httpx.WriteError(w, status, err.Error())
		return
	}

	profile, hit, err := s.loadProfileCached(r.Context(), sc, user, user)
	cacheHit = hit
	if errors.Is(err, ErrUserNotFound) {
		status = http.StatusNotFound
		httpx.WriteError(w, status, "user not found")
		return
	}
	if err != nil {
		status = http.StatusInternalServerError
		httpx.WriteError(w, status, "failed to load profile")
		return
	}
	httpx.WriteJSON(w, status, profile)
}

func (s *Service) handleUpdateMe(w http.ResponseWriter, r *http.Request) {
	start := time.Now()
	sc, finish := s.tracer.StartServerSpan(w, r, "PATCH /api/social/auth/me")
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
	var cmd UpdateProfileCommand
	if err := httpx.DecodeJSON(r, &cmd); err != nil {
		status = http.StatusBadRequest
		httpx.WriteError(w, status, "invalid json payload")
		return
	}
	cmd.DisplayName = strings.TrimSpace(cmd.DisplayName)
	cmd.Bio = strings.TrimSpace(cmd.Bio)
	if cmd.DisplayName == "" {
		cmd.DisplayName = user
	}

	_, endDB := s.tracer.StartChildSpan(sc, "postgres.update_profile", telemetry.SpanKindInternal)
	profile, err := s.store.UpdateProfile(r.Context(), user, cmd.DisplayName, cmd.Bio)
	endDB(err, telemetry.Attr{Key: "db.system", Val: "postgresql"})
	if err != nil {
		status = http.StatusInternalServerError
		httpx.WriteError(w, status, "failed to update profile")
		return
	}
	if s.cache.Enabled() {
		_, endDel := s.tracer.StartChildSpan(sc, "redis.del_profile_cache", telemetry.SpanKindClient)
		_ = s.cache.Raw().Del(r.Context(), "auth:profile:"+user+":"+user, "auth:profile:"+user+":").Err()
		endDel(nil, telemetry.Attr{Key: "cache.system", Val: "redis"})
	}
	httpx.WriteJSON(w, status, profile)
}

func (s *Service) handleListUsers(w http.ResponseWriter, r *http.Request) {
	start := time.Now()
	sc, finish := s.tracer.StartServerSpan(w, r, "GET /api/social/auth/users")
	status := http.StatusOK
	defer func() {
		finish(status)
		s.logs.Record(sc.TraceID, r.Method, r.URL.Path, status, time.Since(start), nil)
	}()

	viewer, _ := httpx.ResolveUser(r, s.jwtSecret)
	limit, _ := strconv.Atoi(r.URL.Query().Get("limit"))
	if limit <= 0 || limit > 20 {
		limit = 5
	}
	_, endDB := s.tracer.StartChildSpan(sc, "postgres.suggested_users", telemetry.SpanKindInternal)
	users, err := s.store.ListSuggestedUsers(r.Context(), viewer, limit)
	endDB(err, telemetry.Attr{Key: "db.system", Val: "postgresql"})
	if err != nil {
		status = http.StatusInternalServerError
		httpx.WriteError(w, status, "failed to load users")
		return
	}
	httpx.WriteJSON(w, status, map[string]any{"users": users})
}

func (s *Service) handleUserProfile(w http.ResponseWriter, r *http.Request) {
	start := time.Now()
	sc, finish := s.tracer.StartServerSpan(w, r, "GET /api/social/auth/users/{username}")
	status := http.StatusOK
	cacheHit := false
	defer func() {
		finish(status)
		s.logs.Record(sc.TraceID, r.Method, r.URL.Path, status, time.Since(start), map[string]any{"cache_hit": cacheHit})
	}()

	viewer, _ := httpx.ResolveUser(r, s.jwtSecret)
	username := strings.ToLower(strings.TrimSpace(r.PathValue("username")))
	profile, hit, err := s.loadProfileCached(r.Context(), sc, username, viewer)
	cacheHit = hit
	if errors.Is(err, ErrUserNotFound) {
		status = http.StatusNotFound
		httpx.WriteError(w, status, "user not found")
		return
	}
	if err != nil {
		status = http.StatusInternalServerError
		httpx.WriteError(w, status, "failed to load profile")
		return
	}
	httpx.WriteJSON(w, status, profile)
}

func (s *Service) handleToggleFollow(w http.ResponseWriter, r *http.Request) {
	start := time.Now()
	sc, finish := s.tracer.StartServerSpan(w, r, "POST /api/social/auth/users/{username}/follow")
	status := http.StatusOK
	defer func() {
		finish(status)
		s.logs.Record(sc.TraceID, r.Method, r.URL.Path, status, time.Since(start), nil)
	}()

	actor, err := httpx.ResolveUser(r, s.jwtSecret)
	if err != nil {
		status = http.StatusUnauthorized
		httpx.WriteError(w, status, err.Error())
		return
	}
	target := strings.ToLower(strings.TrimSpace(r.PathValue("username")))

	_, endDB := s.tracer.StartChildSpan(sc, "postgres.toggle_follow", telemetry.SpanKindInternal)
	res, err := s.store.ToggleFollow(r.Context(), actor, target)
	endDB(err, telemetry.Attr{Key: "db.system", Val: "postgresql"})
	if errors.Is(err, ErrSelfFollow) {
		status = http.StatusBadRequest
		httpx.WriteError(w, status, err.Error())
		return
	}
	if errors.Is(err, ErrUserNotFound) {
		status = http.StatusNotFound
		httpx.WriteError(w, status, "user not found")
		return
	}
	if err != nil {
		status = http.StatusInternalServerError
		httpx.WriteError(w, status, "follow update failed")
		return
	}

	if s.cache.Enabled() {
		_, endInv := s.tracer.StartChildSpan(sc, "redis.invalidate_follow_graph", telemetry.SpanKindClient)
		_ = s.cache.Raw().Del(
			r.Context(),
			"auth:following:"+actor,
			"auth:profile:"+target+":"+actor,
			"auth:profile:"+target+":",
			"auth:profile:"+actor+":"+actor,
			"feed:ranked:user:"+actor,
		).Err()
		endInv(nil, telemetry.Attr{Key: "cache.system", Val: "redis"})
	}

	if res.Following && s.notifyURL != "" {
		s.emitFollowEvent(r.Context(), sc, actor, target)
	}
	httpx.WriteJSON(w, status, res)
}

func (s *Service) handleInternalFollowing(w http.ResponseWriter, r *http.Request) {
	start := time.Now()
	sc, finish := s.tracer.StartServerSpan(w, r, "GET /internal/following/{username}")
	status := http.StatusOK
	cacheHit := false
	defer func() {
		finish(status)
		s.logs.Record(sc.TraceID, r.Method, r.URL.Path, status, time.Since(start), map[string]any{"cache_hit": cacheHit})
	}()

	username := strings.ToLower(strings.TrimSpace(r.PathValue("username")))
	cacheKey := "auth:following:" + username
	if s.cache.Enabled() {
		_, endGet := s.tracer.StartChildSpan(sc, "redis.get_following", telemetry.SpanKindClient)
		raw, err := s.cache.Raw().Get(r.Context(), cacheKey).Bytes()
		if err == nil {
			var cached []string
			if json.Unmarshal(raw, &cached) == nil {
				cacheHit = true
				endGet(nil, telemetry.Attr{Key: "cache.system", Val: "redis"}, telemetry.Attr{Key: "cache.hit", Val: "true"})
				httpx.WriteJSON(w, status, map[string]any{"username": username, "following": cached})
				return
			}
		}
		endGet(nil, telemetry.Attr{Key: "cache.system", Val: "redis"}, telemetry.Attr{Key: "cache.hit", Val: "false"})
	}

	_, endDB := s.tracer.StartChildSpan(sc, "postgres.select_following", telemetry.SpanKindInternal)
	list, err := s.store.ListFollowing(r.Context(), username)
	endDB(err, telemetry.Attr{Key: "db.system", Val: "postgresql"})
	if err != nil {
		status = http.StatusInternalServerError
		httpx.WriteError(w, status, "failed to list following")
		return
	}

	if s.cache.Enabled() {
		if raw, err := json.Marshal(list); err == nil {
			_, endSet := s.tracer.StartChildSpan(sc, "redis.set_following", telemetry.SpanKindClient)
			_ = s.cache.Raw().Set(r.Context(), cacheKey, raw, 60*time.Second).Err()
			endSet(nil, telemetry.Attr{Key: "cache.system", Val: "redis"})
		}
	}
	httpx.WriteJSON(w, status, map[string]any{"username": username, "following": list})
}

func (s *Service) loadProfileCached(ctx context.Context, sc telemetry.SpanContext, username, viewer string) (UserProfileProjection, bool, error) {
	key := "auth:profile:" + username + ":" + viewer
	if s.cache.Enabled() {
		_, endGet := s.tracer.StartChildSpan(sc, "redis.get_profile", telemetry.SpanKindClient)
		raw, err := s.cache.Raw().Get(ctx, key).Bytes()
		if err == nil {
			var p UserProfileProjection
			if json.Unmarshal(raw, &p) == nil {
				endGet(nil, telemetry.Attr{Key: "cache.system", Val: "redis"}, telemetry.Attr{Key: "cache.hit", Val: "true"})
				return p, true, nil
			}
		}
		endGet(nil, telemetry.Attr{Key: "cache.system", Val: "redis"}, telemetry.Attr{Key: "cache.hit", Val: "false"})
	}

	_, endDB := s.tracer.StartChildSpan(sc, "postgres.profile_cte", telemetry.SpanKindInternal)
	profile, err := s.store.GetUserProfile(ctx, username, viewer)
	endDB(err, telemetry.Attr{Key: "db.system", Val: "postgresql"})
	if err != nil {
		return UserProfileProjection{}, false, err
	}
	if s.cache.Enabled() {
		if raw, err := json.Marshal(profile); err == nil {
			_, endSet := s.tracer.StartChildSpan(sc, "redis.set_profile", telemetry.SpanKindClient)
			_ = s.cache.Raw().Set(ctx, key, raw, 20*time.Second).Err()
			endSet(nil, telemetry.Attr{Key: "cache.system", Val: "redis"})
		}
	}
	return profile, false, nil
}

func (s *Service) emitFollowEvent(ctx context.Context, parent telemetry.SpanContext, actor, target string) {
	rpcSC, endRPC := s.tracer.StartChildSpan(parent, "rpc.notify.follow", telemetry.SpanKindClient)
	body, _ := json.Marshal(map[string]any{
		"recipient": target,
		"actor":     actor,
		"kind":      "follow",
		"message":   actor + " started following you",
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

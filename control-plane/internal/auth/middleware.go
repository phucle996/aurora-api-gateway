package auth

import (
	"net/http"
	"net/url"
	"strconv"
	"strings"
	"sync"
	"time"

	"github.com/gin-gonic/gin"
	"github.com/phucle996/aurora-api-gateway/control-plane/internal/platform/httpx"
)

const principalContextKey = "aurora_auth_principal"

func RequireAdmin(svc *Service) gin.HandlerFunc {
	return requireScope(svc, ScopeAdmin)
}

func RequireSync(svc *Service) gin.HandlerFunc {
	return requireScope(svc, ScopeSync)
}

func PrincipalFromContext(c *gin.Context) (Principal, bool) {
	v, ok := c.Get(principalContextKey)
	if !ok {
		return Principal{}, false
	}
	p, ok := v.(Principal)
	return p, ok
}

func requireScope(svc *Service, required string) gin.HandlerFunc {
	return func(c *gin.Context) {
		c.Header("Cache-Control", "no-store")

		rawToken, viaCookie := extractCredential(c)
		if rawToken == "" {
			c.Header("WWW-Authenticate", `Bearer realm="aurora-control-plane"`)
			httpx.WriteError(c, httpx.Unauthorized("missing_credentials", "valid Bearer token or session cookie is required"))
			c.Abort()
			return
		}

		if viaCookie && isMutatingMethod(c.Request.Method) {
			if err := checkCookieCSRF(c); err != nil {
				httpx.WriteError(c, err)
				c.Abort()
				return
			}
		}

		principal, err := svc.Authenticate(c.Request.Context(), rawToken)
		if err != nil {
			httpx.WriteError(c, err)
			c.Abort()
			return
		}
		if principal == nil {
			c.Header("WWW-Authenticate", `Bearer realm="aurora-control-plane"`)
			httpx.WriteError(c, httpx.Unauthorized("invalid_credentials", "token is invalid, expired, or revoked"))
			c.Abort()
			return
		}

		if !scopeAllows(principal.Scope, required) {
			httpx.WriteError(c, httpx.Forbidden("insufficient_scope", "credential scope does not allow this operation"))
			c.Abort()
			return
		}

		if required == ScopeAdmin && principal.MustChangePassword && !allowedDuringPasswordChange(c.Request.Method, c.Request.URL.Path) {
			httpx.WriteError(c, httpx.Forbidden("password_change_required", "you must change your initial password before accessing the control plane"))
			c.Abort()
			return
		}

		c.Set(principalContextKey, *principal)
		c.Next()
	}
}

func allowedDuringPasswordChange(method, path string) bool {
	if method == http.MethodGet && path == "/api/v1/auth/me" {
		return true
	}
	if method == http.MethodPost && (path == "/api/v1/auth/password" || path == "/api/v1/auth/logout") {
		return true
	}
	return false
}

func extractCredential(c *gin.Context) (token string, viaCookie bool) {
	authz := strings.TrimSpace(c.GetHeader("Authorization"))
	if len(authz) > 7 && strings.EqualFold(authz[:7], "Bearer ") {
		if tok := strings.TrimSpace(authz[7:]); tok != "" {
			return tok, false
		}
	}
	if cookie, err := c.Cookie(CookieName); err == nil {
		if tok := strings.TrimSpace(cookie); tok != "" {
			return tok, true
		}
	}
	return "", false
}

func isMutatingMethod(method string) bool {
	switch method {
	case http.MethodPost, http.MethodPut, http.MethodPatch, http.MethodDelete:
		return true
	default:
		return false
	}
}

func checkCookieCSRF(c *gin.Context) error {
	if sfs := strings.ToLower(strings.TrimSpace(c.GetHeader("Sec-Fetch-Site"))); sfs == "cross-site" {
		return httpx.Forbidden("csrf_blocked", "cross-site cookie mutation rejected")
	}
	if origin := strings.TrimSpace(c.GetHeader("Origin")); origin != "" {
		u, err := url.Parse(origin)
		if err != nil || !strings.EqualFold(u.Host, c.Request.Host) {
			return httpx.Forbidden("csrf_blocked", "origin header does not match host")
		}
	}
	return nil
}

func scopeAllows(have, required string) bool {
	if have == ScopeAdmin {
		return true
	}
	return have == required
}

type bucket struct {
	count   int
	resetAt time.Time
}

type LoginRateLimiter struct {
	mu       sync.Mutex
	limit    int
	window   time.Duration
	buckets  map[string]*bucket
	stopCh   chan struct{}
	stopOnce sync.Once
}

func NewLoginRateLimiter(limit int, window time.Duration) *LoginRateLimiter {
	if limit <= 0 {
		limit = 5
	}
	if window <= 0 {
		window = time.Minute
	}
	l := &LoginRateLimiter{
		limit:   limit,
		window:  window,
		buckets: make(map[string]*bucket),
		stopCh:  make(chan struct{}),
	}
	go l.cleanupLoop()
	return l
}

func (l *LoginRateLimiter) Stop() {
	l.stopOnce.Do(func() {
		close(l.stopCh)
	})
}

func (l *LoginRateLimiter) cleanupLoop() {
	ticker := time.NewTicker(l.window)
	defer ticker.Stop()
	for {
		select {
		case <-l.stopCh:
			return
		case now := <-ticker.C:
			l.mu.Lock()
			for ip, b := range l.buckets {
				if !now.Before(b.resetAt) {
					delete(l.buckets, ip)
				}
			}
			l.mu.Unlock()
		}
	}
}

func (l *LoginRateLimiter) Handler() gin.HandlerFunc {
	return func(c *gin.Context) {
		ip := c.ClientIP()
		now := time.Now()

		l.mu.Lock()
		b, ok := l.buckets[ip]
		if !ok || !now.Before(b.resetAt) {
			b = &bucket{count: 0, resetAt: now.Add(l.window)}
			l.buckets[ip] = b
		}
		b.count++
		allowed := b.count <= l.limit
		retrySecs := int(time.Until(b.resetAt).Seconds()) + 1
		l.mu.Unlock()

		if !allowed {
			if retrySecs < 1 {
				retrySecs = 1
			}
			c.Header("Retry-After", strconv.Itoa(retrySecs))
			httpx.WriteError(c, httpx.TooManyRequests("rate_limited", "too many login attempts; retry later"))
			c.Abort()
			return
		}
		c.Next()
	}
}

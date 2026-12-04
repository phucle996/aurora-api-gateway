package main

import (
	"bytes"
	"context"
	"crypto/ecdsa"
	"crypto/elliptic"
	"crypto/rand"
	"crypto/sha256"
	"crypto/tls"
	"crypto/x509"
	"crypto/x509/pkix"
	"encoding/hex"
	"encoding/json"
	"encoding/pem"
	"io"
	"math/big"
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
	"strings"
	"testing"
	"time"

	"github.com/andybalholm/brotli"
	"github.com/gin-gonic/gin"
	"github.com/phucle996/aurora-api-gateway/control-plane/internal/auth"
	"github.com/phucle996/aurora-api-gateway/control-plane/internal/platform/db"
	"github.com/phucle996/aurora-api-gateway/control-plane/internal/platform/httpx"
	syncbranch "github.com/phucle996/aurora-api-gateway/control-plane/internal/sync"
)

func generateTestCert(t *testing.T, dnsNames ...string) (string, string) {
	t.Helper()
	key, err := ecdsa.GenerateKey(elliptic.P256(), rand.Reader)
	if err != nil {
		t.Fatalf("generate key: %v", err)
	}
	tmpl := &x509.Certificate{
		SerialNumber: big.NewInt(1),
		Subject:      pkix.Name{CommonName: dnsNames[0]},
		DNSNames:     dnsNames,
		NotBefore:    time.Now().Add(-time.Hour),
		NotAfter:     time.Now().Add(24 * time.Hour),
		KeyUsage:     x509.KeyUsageDigitalSignature | x509.KeyUsageKeyEncipherment,
		ExtKeyUsage:  []x509.ExtKeyUsage{x509.ExtKeyUsageServerAuth},
	}
	der, err := x509.CreateCertificate(rand.Reader, tmpl, tmpl, &key.PublicKey, key)
	if err != nil {
		t.Fatalf("create cert: %v", err)
	}
	keyDER, err := x509.MarshalECPrivateKey(key)
	if err != nil {
		t.Fatalf("marshal key: %v", err)
	}
	certPEM := pem.EncodeToMemory(&pem.Block{Type: "CERTIFICATE", Bytes: der})
	keyPEM := pem.EncodeToMemory(&pem.Block{Type: "EC PRIVATE KEY", Bytes: keyDER})
	return string(certPEM), string(keyPEM)
}

func doReq(t *testing.T, h http.Handler, method, path, bearer string, body any) *httptest.ResponseRecorder {
	t.Helper()
	var buf bytes.Buffer
	if body != nil {
		if err := json.NewEncoder(&buf).Encode(body); err != nil {
			t.Fatalf("encode json: %v", err)
		}
	}
	req := httptest.NewRequest(method, path, &buf)
	if body != nil {
		req.Header.Set("Content-Type", "application/json")
	}
	if bearer != "" {
		req.Header.Set("Authorization", "Bearer "+bearer)
	}
	rec := httptest.NewRecorder()
	h.ServeHTTP(rec, req)
	return rec
}

func TestAuthWorkflowAndSecurity(t *testing.T) {
	gin.SetMode(gin.TestMode)
	pools, err := db.Open(filepath.Join(t.TempDir(), "auth.db"))
	if err != nil {
		t.Fatalf("open db: %v", err)
	}
	defer func() { _ = pools.Close() }()

	authSvc := auth.NewService(auth.NewRepository(pools), auth.Options{SessionTTL: time.Hour})
	if err := authSvc.SeedDefaultAdminIfEmpty(context.Background(), "", ""); err != nil {
		t.Fatalf("seed default admin: %v", err)
	}
	limiter := auth.NewLoginRateLimiter(6, time.Minute)
	defer limiter.Stop()

	syncRepo := syncbranch.NewRepository(pools)
	scheduler := syncbranch.NewScheduler(syncRepo, 0)
	router := newRouter(pools, authSvc, limiter, scheduler, syncRepo)

	// Public bootstrap endpoint must not exist
	if rec := doReq(t, router, http.MethodPost, "/api/v1/auth/bootstrap", "", map[string]any{
		"username": "attacker",
		"password": "StrongPassword!123",
	}); rec.Code != http.StatusNotFound {
		t.Fatalf("expected 404 on removed /auth/bootstrap, got %d", rec.Code)
	}

	// Unauthenticated protected endpoints must return 401
	if rec := doReq(t, router, http.MethodGet, "/api/v1/routes", "", nil); rec.Code != http.StatusUnauthorized {
		t.Fatalf("expected 401 on /routes without auth, got %d", rec.Code)
	}
	if rec := doReq(t, router, http.MethodGet, "/api/v1/sync/spec", "", nil); rec.Code != http.StatusUnauthorized {
		t.Fatalf("expected 401 on /sync/spec without auth, got %d", rec.Code)
	}

	// First login with default seeded admin/admin must require password change
	firstLogin := doReq(t, router, http.MethodPost, "/api/v1/auth/login", "", map[string]any{
		"username": "admin",
		"password": "admin",
	})
	if firstLogin.Code != http.StatusOK {
		t.Fatalf("default admin login = %d: %s", firstLogin.Code, firstLogin.Body.String())
	}
	var firstRes auth.LoginResponse
	_ = json.Unmarshal(firstLogin.Body.Bytes(), &firstRes)
	if !firstRes.Principal.MustChangePassword {
		t.Fatalf("expected must_change_password=true on seeded default admin")
	}

	// Admin endpoints must be blocked (403) until initial password is changed
	if rec := doReq(t, router, http.MethodGet, "/api/v1/routes", firstRes.Token, nil); rec.Code != http.StatusForbidden {
		t.Fatalf("expected 403 password_change_required on /routes, got %d", rec.Code)
	}
	// /auth/me stays accessible so UI knows must_change_password=true
	if rec := doReq(t, router, http.MethodGet, "/api/v1/auth/me", firstRes.Token, nil); rec.Code != http.StatusOK {
		t.Fatalf("expected 200 on /auth/me during forced password change, got %d", rec.Code)
	}

	// Rotating initial password unlocks full admin access
	if rec := doReq(t, router, http.MethodPost, "/api/v1/auth/password", firstRes.Token, map[string]any{
		"current_password": "admin",
		"new_password":     "StrongPassword!123",
	}); rec.Code != http.StatusNoContent {
		t.Fatalf("initial password change = %d: %s", rec.Code, rec.Body.String())
	}
	if rec := doReq(t, router, http.MethodGet, "/api/v1/routes", firstRes.Token, nil); rec.Code != http.StatusOK {
		t.Fatalf("expected 200 on /routes after password change, got %d", rec.Code)
	}

	// Login twice to get two sessions
	login1 := doReq(t, router, http.MethodPost, "/api/v1/auth/login", "", map[string]any{
		"username": "admin",
		"password": "StrongPassword!123",
	})
	if login1.Code != http.StatusOK {
		t.Fatalf("login1 = %d: %s", login1.Code, login1.Body.String())
	}
	var res1 auth.LoginResponse
	_ = json.Unmarshal(login1.Body.Bytes(), &res1)
	if res1.Principal.MustChangePassword {
		t.Fatalf("expected must_change_password=false after rotation")
	}

	login2 := doReq(t, router, http.MethodPost, "/api/v1/auth/login", "", map[string]any{
		"username": "admin",
		"password": "StrongPassword!123",
	})
	var res2 auth.LoginResponse
	_ = json.Unmarshal(login2.Body.Bytes(), &res2)

	// Query param ?token= must NEVER be accepted
	if rec := doReq(t, router, http.MethodGet, "/api/v1/auth/me?token="+res1.Token, "", nil); rec.Code != http.StatusUnauthorized {
		t.Fatalf("expected 401 for query ?token=, got %d", rec.Code)
	}

	// Valid Bearer session works on /auth/me
	if rec := doReq(t, router, http.MethodGet, "/api/v1/auth/me", res1.Token, nil); rec.Code != http.StatusOK {
		t.Fatalf("auth/me = %d: %s", rec.Code, rec.Body.String())
	}

	// Create least-privilege sync token
	tokRec := doReq(t, router, http.MethodPost, "/api/v1/auth/tokens", res1.Token, map[string]any{
		"name":  "velda-gw-sync",
		"scope": "sync",
	})
	if tokRec.Code != http.StatusCreated {
		t.Fatalf("create sync token = %d: %s", tokRec.Code, tokRec.Body.String())
	}
	var syncTok auth.CreateTokenResponse
	_ = json.Unmarshal(tokRec.Body.Bytes(), &syncTok)

	// Sync token can pull spec, CANNOT access admin routes (403 Forbidden)
	if rec := doReq(t, router, http.MethodGet, "/api/v1/sync/spec", syncTok.Token, nil); rec.Code != http.StatusOK {
		t.Fatalf("sync token on /sync/spec = %d: %s", rec.Code, rec.Body.String())
	}
	if rec := doReq(t, router, http.MethodGet, "/api/v1/routes", syncTok.Token, nil); rec.Code != http.StatusForbidden {
		t.Fatalf("expected 403 for sync token on /routes, got %d", rec.Code)
	}
	if rec := doReq(t, router, http.MethodGet, "/api/v1/sync/status", syncTok.Token, nil); rec.Code != http.StatusForbidden {
		t.Fatalf("expected 403 for sync token on /sync/status, got %d", rec.Code)
	}

	// Revoking sync token immediately invalidates it
	if rec := doReq(t, router, http.MethodDelete, "/api/v1/auth/tokens/"+syncTok.ID, res1.Token, nil); rec.Code != http.StatusNoContent {
		t.Fatalf("revoke sync token = %d", rec.Code)
	}
	if rec := doReq(t, router, http.MethodGet, "/api/v1/sync/spec", syncTok.Token, nil); rec.Code != http.StatusUnauthorized {
		t.Fatalf("expected 401 for revoked sync token, got %d", rec.Code)
	}

	// Cookie CSRF check blocks cross-site mutations
	csrfReq := httptest.NewRequest(http.MethodPost, "/api/v1/auth/tokens", bytes.NewBufferString(`{"name":"x","scope":"sync"}`))
	csrfReq.Header.Set("Content-Type", "application/json")
	csrfReq.Header.Set("Sec-Fetch-Site", "cross-site")
	csrfReq.AddCookie(&http.Cookie{Name: auth.CookieName, Value: res1.Token})
	csrfRec := httptest.NewRecorder()
	router.ServeHTTP(csrfRec, csrfReq)
	if csrfRec.Code != http.StatusForbidden {
		t.Fatalf("expected 403 for cross-site cookie CSRF, got %d", csrfRec.Code)
	}

	// Password change revokes other sessions (res2) while keeping current session (res1)
	if rec := doReq(t, router, http.MethodPost, "/api/v1/auth/password", res1.Token, map[string]any{
		"current_password": "StrongPassword!123",
		"new_password":     "RotatedPassword!456",
	}); rec.Code != http.StatusNoContent {
		t.Fatalf("change password = %d: %s", rec.Code, rec.Body.String())
	}
	if rec := doReq(t, router, http.MethodGet, "/api/v1/auth/me", res2.Token, nil); rec.Code != http.StatusUnauthorized {
		t.Fatalf("expected old session res2 revoked after password change, got %d", rec.Code)
	}
	if rec := doReq(t, router, http.MethodGet, "/api/v1/auth/me", res1.Token, nil); rec.Code != http.StatusOK {
		t.Fatalf("expected current session res1 still valid, got %d", rec.Code)
	}

	// Logout immediately revokes res1
	if rec := doReq(t, router, http.MethodPost, "/api/v1/auth/logout", res1.Token, nil); rec.Code != http.StatusNoContent {
		t.Fatalf("logout = %d", rec.Code)
	}
	if rec := doReq(t, router, http.MethodGet, "/api/v1/auth/me", res1.Token, nil); rec.Code != http.StatusUnauthorized {
		t.Fatalf("expected 401 after logout, got %d", rec.Code)
	}

	// Login rate limiter trips 429 after 5 attempts from same IP (we already did 2 logins above)
	for i := 0; i < 3; i++ {
		_ = doReq(t, router, http.MethodPost, "/api/v1/auth/login", "", map[string]any{
			"username": "admin",
			"password": "wrong-password-123",
		})
	}
	rlRec := doReq(t, router, http.MethodPost, "/api/v1/auth/login", "", map[string]any{
		"username": "admin",
		"password": "wrong-password-123",
	})
	if rlRec.Code != http.StatusTooManyRequests {
		t.Fatalf("expected 429 from login rate limiter, got %d", rlRec.Code)
	}
}

func TestControlPlaneEndToEnd(t *testing.T) {
	gin.SetMode(gin.TestMode)
	dbPath := filepath.Join(t.TempDir(), "cp.db")
	pools, err := db.Open(dbPath)
	if err != nil {
		t.Fatalf("open db: %v", err)
	}
	defer func() { _ = pools.Close() }()

	authSvc := auth.NewService(auth.NewRepository(pools), auth.Options{SessionTTL: time.Hour})
	if err := authSvc.SeedDefaultAdminIfEmpty(context.Background(), "admin", "StrongPassword!123"); err != nil {
		t.Fatalf("seed admin: %v", err)
	}
	syncRepo := syncbranch.NewRepository(pools)
	scheduler := syncbranch.NewScheduler(syncRepo, 0)
	router := newRouter(pools, authSvc, nil, scheduler, syncRepo)

	// Health (public)
	if rec := doReq(t, router, http.MethodGet, "/healthz", "", nil); rec.Code != http.StatusOK {
		t.Fatalf("healthz = %d", rec.Code)
	}
	if rec := doReq(t, router, http.MethodGet, "/readyz", "", nil); rec.Code != http.StatusOK {
		t.Fatalf("readyz = %d", rec.Code)
	}

	// Login as admin + create sync token for dataplane
	loginRec := doReq(t, router, http.MethodPost, "/api/v1/auth/login", "", map[string]any{
		"username": "admin",
		"password": "StrongPassword!123",
	})
	if loginRec.Code != http.StatusOK {
		t.Fatalf("login = %d: %s", loginRec.Code, loginRec.Body.String())
	}
	var loginRes auth.LoginResponse
	_ = json.Unmarshal(loginRec.Body.Bytes(), &loginRes)
	adminTok := loginRes.Token

	syncTokRec := doReq(t, router, http.MethodPost, "/api/v1/auth/tokens", adminTok, map[string]any{
		"name":  "dataplane-node",
		"scope": "sync",
	})
	var syncTokRes auth.CreateTokenResponse
	_ = json.Unmarshal(syncTokRec.Body.Bytes(), &syncTokRes)
	syncTok := syncTokRes.Token

	// Catalog counts (28 ETPs, 32 plugins)
	etpCat := doReq(t, router, http.MethodGet, "/api/v1/etps/catalog", adminTok, nil)
	if etpCat.Code != http.StatusOK {
		t.Fatalf("etps catalog = %d", etpCat.Code)
	}
	var catResp struct {
		Total int `json:"total"`
	}
	_ = json.Unmarshal(etpCat.Body.Bytes(), &catResp)
	if catResp.Total != 28 {
		t.Fatalf("expected 28 ETP kinds, got %d", catResp.Total)
	}

	plgCat := doReq(t, router, http.MethodGet, "/api/v1/plugins/catalog", adminTok, nil)
	_ = json.Unmarshal(plgCat.Body.Bytes(), &catResp)
	if catResp.Total != 32 {
		t.Fatalf("expected 32 plugin kinds, got %d", catResp.Total)
	}

	// 1. SSL
	certPEM, keyPEM := generateTestCert(t, "api.example.com")
	rec := doReq(t, router, http.MethodPut, "/api/v1/ssls/api-tls", adminTok, map[string]any{
		"name":     "API TLS",
		"cert_pem": certPEM,
		"key_pem":  keyPEM,
	})
	if rec.Code != http.StatusCreated {
		t.Fatalf("put ssl = %d: %s", rec.Code, rec.Body.String())
	}
	rec = doReq(t, router, http.MethodPut, "/api/v1/ssls/api-tls", adminTok, map[string]any{
		"name":     "API TLS Updated",
		"cert_pem": certPEM,
	})
	if rec.Code != http.StatusOK {
		t.Fatalf("update ssl without key_pem = %d: %s", rec.Code, rec.Body.String())
	}

	// 2. Upstreams
	for _, id := range []string{"orders-api", "orders-canary", "pg-pool"} {
		rec = doReq(t, router, http.MethodPut, "/api/v1/upstreams/"+id, adminTok, map[string]any{
			"algorithm": "least_conn",
			"keepalive": 64,
			"servers":   []map[string]any{{"addr": "10.0.0.10:8080", "weight": 2, "max_fails": 3, "fail_timeout": "10s"}},
		})
		if rec.Code != http.StatusCreated {
			t.Fatalf("put upstream %s = %d: %s", id, rec.Code, rec.Body.String())
		}
	}

	// 3. ETPs
	rec = doReq(t, router, http.MethodPut, "/api/v1/etps/bad-url", adminTok, map[string]any{
		"kind":     "redis",
		"security": "plain",
		"settings": map[string]any{"url": "redis://127.0.0.1:6379"},
	})
	if rec.Code != http.StatusBadRequest {
		t.Fatalf("expected 400 for forbidden url key, got %d", rec.Code)
	}

	rec = doReq(t, router, http.MethodPut, "/api/v1/etps/redis-main", adminTok, map[string]any{
		"kind":     "redis",
		"security": "plain",
		"pool":     map[string]any{"pool_size": 16, "connect_timeout_ms": 2000, "idle_timeout_ms": 30000},
		"settings": map[string]any{"host": "10.0.0.20", "port": 6379},
	})
	if rec.Code != http.StatusCreated {
		t.Fatalf("put etp redis-main = %d: %s", rec.Code, rec.Body.String())
	}

	rec = doReq(t, router, http.MethodPut, "/api/v1/etps/idp-kc", adminTok, map[string]any{
		"kind":     "keycloak",
		"security": "plain",
		"settings": map[string]any{"host": "10.0.0.21", "port": 8080},
	})
	if rec.Code != http.StatusCreated {
		t.Fatalf("put etp idp-kc = %d: %s", rec.Code, rec.Body.String())
	}

	// 4. Listeners
	rec = doReq(t, router, http.MethodPut, "/api/v1/listeners/https-8443", adminTok, map[string]any{
		"bind":           "0.0.0.0",
		"port":           8443,
		"protocol":       "https",
		"http2":          true,
		"http3":          true,
		"default_ssl_id": "api-tls",
	})
	if rec.Code != http.StatusCreated {
		t.Fatalf("put listener https-8443 = %d: %s", rec.Code, rec.Body.String())
	}

	rec = doReq(t, router, http.MethodPut, "/api/v1/listeners/udp-clash", adminTok, map[string]any{
		"bind":            "0.0.0.0",
		"port":            8443,
		"protocol":        "udp",
		"direct_endpoint": "10.0.0.30:53",
	})
	if rec.Code != http.StatusConflict {
		t.Fatalf("expected 409 UDP/HTTP3 port conflict, got %d: %s", rec.Code, rec.Body.String())
	}

	rec = doReq(t, router, http.MethodPut, "/api/v1/listeners/pg-l4", adminTok, map[string]any{
		"bind":                  "0.0.0.0",
		"port":                  15432,
		"protocol":              "tcp",
		"forward_target_type":   "upstream",
		"upstream_id":           "pg-pool",
		"proxy_timeout":         "1h",
		"proxy_connect_timeout": "5s",
		"acl":                   []map[string]any{{"cidr": "10.0.0.1", "action": "allow", "priority": 100}},
	})
	if rec.Code != http.StatusCreated {
		t.Fatalf("put listener pg-l4 = %d: %s", rec.Code, rec.Body.String())
	}

	// 5. Plugins (deep schema validation catches bad/unknown fields immediately)
	rec = doReq(t, router, http.MethodPut, "/api/v1/plugins/rl-unknown", adminTok, map[string]any{
		"kind":   "rate_limit",
		"config": map[string]any{"etp_id": "redis-main", "requests": 100},
	})
	if rec.Code != http.StatusBadRequest {
		t.Fatalf("expected 400 for unknown rate_limit field, got %d: %s", rec.Code, rec.Body.String())
	}

	rec = doReq(t, router, http.MethodPut, "/api/v1/plugins/sec-missing", adminTok, map[string]any{
		"kind":   "security_headers",
		"config": map[string]any{},
	})
	if rec.Code != http.StatusBadRequest {
		t.Fatalf("expected 400 for missing security_headers required keys, got %d: %s", rec.Code, rec.Body.String())
	}

	rec = doReq(t, router, http.MethodPut, "/api/v1/plugins/rl-bad", adminTok, map[string]any{
		"kind":   "rate_limit",
		"config": map[string]any{"etp_id": "idp-kc", "rate_per_second": 100, "burst_capacity": 100},
	})
	if rec.Code != http.StatusBadRequest {
		t.Fatalf("expected 400 incompatible etp kind, got %d: %s", rec.Code, rec.Body.String())
	}

	rec = doReq(t, router, http.MethodPut, "/api/v1/plugins/rl-orders", adminTok, map[string]any{
		"kind": "rate_limit",
		"config": map[string]any{
			"algorithm":       "token_bucket",
			"etp_id":          "redis-main",
			"rate_per_second": 100,
			"burst_capacity":  200,
			"key_strategy":    "header",
			"key_headers":     []string{"x-tenant-id"},
		},
	})
	if rec.Code != http.StatusCreated {
		t.Fatalf("put plugin rl-orders = %d: %s", rec.Code, rec.Body.String())
	}

	rec = doReq(t, router, http.MethodPut, "/api/v1/plugins/sec-hdr", adminTok, map[string]any{
		"kind": "security_headers",
		"config": map[string]any{
			"hsts":                         map[string]any{"enable": true, "max_age_secs": 31536000, "include_subdomains": true, "preload": false},
			"frame_options":                "DENY",
			"content_type_nosniff":         true,
			"referrer_policy":              "strict-origin-when-cross-origin",
			"content_security_policy":      nil,
			"permissions_policy":           nil,
			"cross_origin_opener_policy":   nil,
			"cross_origin_embedder_policy": nil,
			"cross_origin_resource_policy": nil,
			"cross_domain_policies":        nil,
			"xss_protection":               nil,
		},
	})
	if rec.Code != http.StatusCreated {
		t.Fatalf("put plugin sec-hdr = %d: %s", rec.Code, rec.Body.String())
	}

	rec = doReq(t, router, http.MethodPut, "/api/v1/plugins/health", adminTok, map[string]any{
		"kind": "health_probe",
		"config": map[string]any{
			"listen":            "0.0.0.0:19081",
			"liveness_path":     "/healthz",
			"readiness_path":    "/readyz",
			"check_interval_ms": 1000,
			"timeout_ms":        500,
		},
	})
	if rec.Code != http.StatusCreated {
		t.Fatalf("put plugin health = %d: %s", rec.Code, rec.Body.String())
	}

	// 6. Routes
	rec = doReq(t, router, http.MethodPut, "/api/v1/routes/bad-phase", adminTok, map[string]any{
		"host":        "api.example.com",
		"path":        "/bad",
		"upstream_id": "orders-api",
		"ingress":     []string{"sec-hdr"},
	})
	if rec.Code != http.StatusBadRequest {
		t.Fatalf("expected 400 egress plugin in ingress slot, got %d", rec.Code)
	}

	rec = doReq(t, router, http.MethodPut, "/api/v1/routes/bad-lis", adminTok, map[string]any{
		"host":         "api.example.com",
		"path":         "/bad2",
		"upstream_id":  "orders-api",
		"listener_ids": []string{"pg-l4"},
	})
	if rec.Code != http.StatusBadRequest {
		t.Fatalf("expected 400 L4 listener on L7 route, got %d", rec.Code)
	}

	rec = doReq(t, router, http.MethodPut, "/api/v1/routes/orders-v1", adminTok, map[string]any{
		"host":                    "api.example.com",
		"path":                    "/api/orders",
		"priority":                100,
		"listener_ids":            []string{"https-8443"},
		"upstream_id":             "orders-api",
		"extra_upstreams":         []string{"orders-canary"},
		"ingress":                 []string{"rl-orders"},
		"egress":                  []string{"sec-hdr"},
		"max_compress_body_bytes": 1048576,
	})
	if rec.Code != http.StatusCreated {
		t.Fatalf("put route orders-v1 = %d: %s", rec.Code, rec.Body.String())
	}

	// Referential integrity DELETE guards
	for _, p := range []string{
		"/api/v1/etps/redis-main",
		"/api/v1/plugins/rl-orders",
		"/api/v1/upstreams/orders-api",
		"/api/v1/upstreams/orders-canary",
		"/api/v1/upstreams/pg-pool",
		"/api/v1/listeners/https-8443",
		"/api/v1/ssls/api-tls",
	} {
		if del := doReq(t, router, http.MethodDelete, p, adminTok, nil); del.Code != http.StatusConflict {
			t.Fatalf("expected 409 deleting referenced %s, got %d: %s", p, del.Code, del.Body.String())
		}
	}

	// Sync v5 pull using least-privilege sync token
	if _, err := scheduler.ReconcileNow(context.Background()); err != nil {
		t.Fatalf("reconcile: %v", err)
	}

	specRec := doReq(t, router, http.MethodGet, "/api/v1/sync/spec", syncTok, nil)
	if specRec.Code != http.StatusOK {
		t.Fatalf("get sync spec = %d: %s", specRec.Code, specRec.Body.String())
	}
	specHash := specRec.Header().Get("X-Aurora-Spec-Hash")
	sum := sha256.Sum256(specRec.Body.Bytes())
	if specHash != hex.EncodeToString(sum[:]) {
		t.Fatalf("spec hash mismatch")
	}

	var spec syncbranch.SpecV5
	if err := json.Unmarshal(specRec.Body.Bytes(), &spec); err != nil {
		t.Fatalf("unmarshal spec v5: %v", err)
	}
	if spec.Version != 5 || spec.Generation != 1 || spec.ReleaseID != 1 {
		t.Fatalf("unexpected spec metadata: v=%d gen=%d rel=%d", spec.Version, spec.Generation, spec.ReleaseID)
	}

	// Conditional 304 Not Modified
	req304 := httptest.NewRequest(http.MethodGet, "/api/v1/sync/spec", nil)
	req304.Header.Set("Authorization", "Bearer "+syncTok)
	req304.Header.Set("If-None-Match", `"`+specHash+`"`)
	rec304 := httptest.NewRecorder()
	router.ServeHTTP(rec304, req304)
	if rec304.Code != http.StatusNotModified {
		t.Fatalf("expected 304, got %d", rec304.Code)
	}

	// Brotli compression parity
	reqBr := httptest.NewRequest(http.MethodGet, "/api/v1/sync/spec", nil)
	reqBr.Header.Set("Authorization", "Bearer "+syncTok)
	reqBr.Header.Set("Accept-Encoding", "br")
	recBr := httptest.NewRecorder()
	router.ServeHTTP(recBr, reqBr)
	if recBr.Code != http.StatusOK || recBr.Header().Get("Content-Encoding") != "br" {
		t.Fatalf("expected 200 br, got %d ce=%q", recBr.Code, recBr.Header().Get("Content-Encoding"))
	}
	rawFromBr, err := io.ReadAll(brotli.NewReader(recBr.Body))
	if err != nil || !bytes.Equal(rawFromBr, specRec.Body.Bytes()) {
		t.Fatalf("brotli decoded payload mismatch: %v", err)
	}

	// Report persistence using sync token; status read using admin token
	repRec := doReq(t, router, http.MethodPost, "/api/v1/sync/spec/report", syncTok, map[string]any{
		"release_id": 1,
		"hash":       specHash,
		"status":     "applied",
		"message":    "ok",
	})
	if repRec.Code != http.StatusNoContent {
		t.Fatalf("post report = %d: %s", repRec.Code, repRec.Body.String())
	}

	statusRec := doReq(t, router, http.MethodGet, "/api/v1/sync/status", adminTok, nil)
	if statusRec.Code != http.StatusOK {
		t.Fatalf("sync status = %d", statusRec.Code)
	}
	var statusResp struct {
		ActiveRelease syncbranch.Release        `json:"active_release"`
		RecentReports []syncbranch.ReportRecord `json:"recent_reports"`
	}
	_ = json.Unmarshal(statusRec.Body.Bytes(), &statusResp)
	if statusResp.ActiveRelease.Generation != 1 || len(statusResp.RecentReports) != 1 || statusResp.RecentReports[0].Status != "applied" {
		t.Fatalf("unexpected sync status: %+v", statusResp)
	}

	if valRec := doReq(t, router, http.MethodPost, "/api/v1/sync/validate", adminTok, nil); valRec.Code != http.StatusOK {
		t.Fatalf("sync validate = %d: %s", valRec.Code, valRec.Body.String())
	}

	// Monotonic generation bump on mutation & atomic rollback to gen 1
	if rec := doReq(t, router, http.MethodPatch, "/api/v1/routes/orders-v1/enabled", adminTok, map[string]any{"enabled": false}); rec.Code != http.StatusOK {
		t.Fatalf("toggle route = %d", rec.Code)
	}
	rel2, err := scheduler.ReconcileNow(context.Background())
	if err != nil || rel2.Generation != 2 {
		t.Fatalf("expected generation=2, got %v %v", rel2, err)
	}

	// List releases & get release 1 detail
	relList := doReq(t, router, http.MethodGet, "/api/v1/sync/releases", adminTok, nil)
	if relList.Code != http.StatusOK {
		t.Fatalf("list releases = %d: %s", relList.Code, relList.Body.String())
	}
	relDetail := doReq(t, router, http.MethodGet, "/api/v1/sync/releases/1", adminTok, nil)
	if relDetail.Code != http.StatusOK {
		t.Fatalf("get release 1 = %d: %s", relDetail.Code, relDetail.Body.String())
	}

	// Rollback atomically restores DB state (route re-enabled) and bumps monotonic generation to 3
	rbRec := doReq(t, router, http.MethodPost, "/api/v1/sync/releases/1/rollback", adminTok, nil)
	if rbRec.Code != http.StatusOK {
		t.Fatalf("rollback to gen 1 = %d: %s", rbRec.Code, rbRec.Body.String())
	}
	var rbResp struct {
		RolledBackTo  uint64             `json:"rolled_back_to"`
		ActiveRelease syncbranch.Release `json:"active_release"`
	}
	_ = json.Unmarshal(rbRec.Body.Bytes(), &rbResp)
	if rbResp.RolledBackTo != 1 || rbResp.ActiveRelease.Generation != 3 {
		t.Fatalf("unexpected rollback response: %+v", rbResp)
	}
	rtCheck := doReq(t, router, http.MethodGet, "/api/v1/routes/orders-v1", adminTok, nil)
	var rtView struct {
		Enabled bool `json:"enabled"`
	}
	_ = json.Unmarshal(rtCheck.Body.Bytes(), &rtView)
	if !rtView.Enabled {
		t.Fatalf("expected route orders-v1 restored to enabled=true after rollback")
	}
}

func TestNativeTLSAndMTLS(t *testing.T) {
	dir := t.TempDir()
	certPEM, keyPEM := generateTestCert(t, "127.0.0.1", "localhost")
	certFile := filepath.Join(dir, "server.crt")
	keyFile := filepath.Join(dir, "server.key")
	_ = os.WriteFile(certFile, []byte(certPEM), 0o600)
	_ = os.WriteFile(keyFile, []byte(keyPEM), 0o600)

	// Unpaired cert/key rejected
	if _, err := httpx.BuildServerTLSConfig(certFile, "", ""); err == nil {
		t.Fatalf("expected error when keyFile missing")
	}
	if _, err := httpx.BuildServerTLSConfig("", "", certFile); err == nil {
		t.Fatalf("expected error when clientCA set without server cert/key")
	}

	// Valid TLS config
	cfg, err := httpx.BuildServerTLSConfig(certFile, keyFile, "")
	if err != nil || cfg == nil || cfg.MinVersion != tls.VersionTLS12 || cfg.ClientCAs != nil {
		t.Fatalf("unexpected TLS config: %v %v", cfg, err)
	}

	// Valid mTLS config requires client cert verification
	mcfg, err := httpx.BuildServerTLSConfig(certFile, keyFile, certFile)
	if err != nil || mcfg == nil || mcfg.ClientAuth != tls.RequireAndVerifyClientCert || mcfg.ClientCAs == nil {
		t.Fatalf("unexpected mTLS config: %v %v", mcfg, err)
	}
}

func doReqWithHeaders(t *testing.T, h http.Handler, method, path, bearer string, headers map[string]string, body any) *httptest.ResponseRecorder {
	t.Helper()
	var buf bytes.Buffer
	if body != nil {
		if err := json.NewEncoder(&buf).Encode(body); err != nil {
			t.Fatalf("encode json: %v", err)
		}
	}
	req := httptest.NewRequest(method, path, &buf)
	if body != nil {
		req.Header.Set("Content-Type", "application/json")
	}
	if bearer != "" {
		req.Header.Set("Authorization", "Bearer "+bearer)
	}
	for k, v := range headers {
		req.Header.Set(k, v)
	}
	rec := httptest.NewRecorder()
	h.ServeHTTP(rec, req)
	return rec
}

func TestGroup2Operations(t *testing.T) {
	gin.SetMode(gin.TestMode)
	pools, err := db.Open(filepath.Join(t.TempDir(), "ops.db"))
	if err != nil {
		t.Fatalf("open db: %v", err)
	}
	defer func() { _ = pools.Close() }()

	authSvc := auth.NewService(auth.NewRepository(pools), auth.Options{SessionTTL: time.Hour})
	if err := authSvc.SeedDefaultAdminIfEmpty(context.Background(), "admin", "StrongPassword!123"); err != nil {
		t.Fatalf("seed admin: %v", err)
	}
	syncRepo := syncbranch.NewRepository(pools)
	scheduler := syncbranch.NewScheduler(syncRepo, 0)
	router := newRouter(pools, authSvc, nil, scheduler, syncRepo)

	loginRec := doReq(t, router, http.MethodPost, "/api/v1/auth/login", "", map[string]any{
		"username": "admin",
		"password": "StrongPassword!123",
	})
	var loginRes auth.LoginResponse
	_ = json.Unmarshal(loginRec.Body.Bytes(), &loginRes)
	tok := loginRes.Token

	certPEM, keyPEM := generateTestCert(t, "ops.example.com")

	// 1. Atomic declarative apply (replace)
	applyPayload := map[string]any{
		"mode": "replace",
		"ssls": []map[string]any{
			{"id": "ops-tls", "cert_pem": certPEM, "key_pem": keyPEM},
		},
		"upstreams": []map[string]any{
			{"id": "up-a", "servers": []map[string]any{{"addr": "10.0.0.1:8080"}}},
			{"id": "up-b", "servers": []map[string]any{{"addr": "10.0.0.2:8080"}}},
		},
		"listeners": []map[string]any{
			{"id": "http-80", "bind": "0.0.0.0", "port": 8080, "protocol": "http"},
			{"id": "https-443", "bind": "0.0.0.0", "port": 8443, "protocol": "https", "default_ssl_id": "ops-tls"},
		},
		"routes": []map[string]any{
			{"id": "r-a", "host": "a.example.com", "path": "/", "listener_ids": []string{"http-80"}, "upstream_id": "up-a"},
			{"id": "r-b", "host": "b.example.com", "path": "/", "listener_ids": []string{"https-443"}, "upstream_id": "up-b"},
		},
	}
	rec := doReq(t, router, http.MethodPost, "/api/v1/config/apply", tok, applyPayload)
	if rec.Code != http.StatusOK {
		t.Fatalf("config apply = %d: %s", rec.Code, rec.Body.String())
	}
	var applyResp struct {
		Mode    string `json:"mode"`
		Applied struct {
			Upstreams int `json:"upstreams"`
			Routes    int `json:"routes"`
		} `json:"applied"`
		Release struct {
			Generation uint64 `json:"generation"`
		} `json:"release"`
	}
	_ = json.Unmarshal(rec.Body.Bytes(), &applyResp)
	if applyResp.Applied.Upstreams != 2 || applyResp.Applied.Routes != 2 || applyResp.Release.Generation != 1 {
		t.Fatalf("unexpected apply response: %+v", applyResp)
	}

	// Failed atomic apply (bad upstream ref) must roll back completely
	badApply := doReq(t, router, http.MethodPost, "/api/v1/config/apply", tok, map[string]any{
		"mode": "replace",
		"routes": []map[string]any{
			{"id": "broken", "host": "x.example.com", "path": "/", "upstream_id": "missing-up"},
		},
	})
	if badApply.Code != http.StatusBadRequest {
		t.Fatalf("expected 400 on broken declarative apply, got %d: %s", badApply.Code, badApply.Body.String())
	}
	// Previous routes must remain intact after failed replace
	if chk := doReq(t, router, http.MethodGet, "/api/v1/routes/r-a", tok, nil); chk.Code != http.StatusOK {
		t.Fatalf("expected r-a intact after rolled-back apply, got %d", chk.Code)
	}

	// 2. Pagination & filters
	pageRec := doReq(t, router, http.MethodGet, "/api/v1/routes?limit=1&offset=1", tok, nil)
	if pageRec.Code != http.StatusOK {
		t.Fatalf("paginated routes = %d: %s", pageRec.Code, pageRec.Body.String())
	}
	var pageResp struct {
		Items  []map[string]any `json:"items"`
		Total  int              `json:"total"`
		Limit  int              `json:"limit"`
		Offset int              `json:"offset"`
	}
	_ = json.Unmarshal(pageRec.Body.Bytes(), &pageResp)
	if pageResp.Total != 2 || len(pageResp.Items) != 1 || pageResp.Limit != 1 || pageResp.Offset != 1 {
		t.Fatalf("unexpected page response: %+v", pageResp)
	}
	hostRec := doReq(t, router, http.MethodGet, "/api/v1/routes?host=b.example.com", tok, nil)
	_ = json.Unmarshal(hostRec.Body.Bytes(), &pageResp)
	if pageResp.Total != 1 || len(pageResp.Items) != 1 {
		t.Fatalf("unexpected host filter response: %+v", pageResp)
	}

	// 3. Optimistic locking via ETag / If-Match
	getR := doReq(t, router, http.MethodGet, "/api/v1/routes/r-a", tok, nil)
	etag := getR.Header().Get("ETag")
	if etag != `"1"` {
		t.Fatalf("expected ETag \"1\", got %q", etag)
	}
	stalePatch := doReqWithHeaders(t, router, http.MethodPatch, "/api/v1/routes/r-a/enabled", tok,
		map[string]string{"If-Match": `"99"`}, map[string]any{"enabled": false})
	if stalePatch.Code != http.StatusPreconditionFailed {
		t.Fatalf("expected 412 for stale If-Match, got %d: %s", stalePatch.Code, stalePatch.Body.String())
	}
	okPatch := doReqWithHeaders(t, router, http.MethodPatch, "/api/v1/routes/r-a/enabled", tok,
		map[string]string{"If-Match": `"1"`}, map[string]any{"enabled": false})
	if okPatch.Code != http.StatusOK || okPatch.Header().Get("ETag") != `"2"` {
		t.Fatalf("expected 200 ETag \"2\", got %d etag=%q", okPatch.Code, okPatch.Header().Get("ETag"))
	}

	// 4. Declarative export (redacted vs include_secrets)
	expDefault := doReq(t, router, http.MethodGet, "/api/v1/config/export", tok, nil)
	if expDefault.Code != http.StatusOK {
		t.Fatalf("export default = %d: %s", expDefault.Code, expDefault.Body.String())
	}
	var expDoc struct {
		SSLs []struct {
			ID     string `json:"id"`
			KeyPEM string `json:"key_pem"`
		} `json:"ssls"`
	}
	_ = json.Unmarshal(expDefault.Body.Bytes(), &expDoc)
	if len(expDoc.SSLs) != 1 || expDoc.SSLs[0].KeyPEM != "" {
		t.Fatalf("expected redacted key_pem in default export, got %+v", expDoc.SSLs)
	}

	expFull := doReq(t, router, http.MethodGet, "/api/v1/config/export?include_secrets=true", tok, nil)
	_ = json.Unmarshal(expFull.Body.Bytes(), &expDoc)
	if len(expDoc.SSLs) != 1 || expDoc.SSLs[0].KeyPEM == "" {
		t.Fatalf("expected key_pem present with include_secrets=true")
	}

	// 5. SQLite backup download & verified restore
	dlRec := doReq(t, router, http.MethodGet, "/api/v1/backup/download", tok, nil)
	if dlRec.Code != http.StatusOK || dlRec.Body.Len() < 4096 {
		t.Fatalf("backup download = %d len=%d", dlRec.Code, dlRec.Body.Len())
	}
	backupBytes := append([]byte(nil), dlRec.Body.Bytes()...)

	// Mutate state after backup (delete route r-b)
	if del := doReq(t, router, http.MethodDelete, "/api/v1/routes/r-b", tok, nil); del.Code != http.StatusNoContent {
		t.Fatalf("delete r-b = %d", del.Code)
	}
	if _, err := scheduler.ReconcileNow(context.Background()); err != nil {
		t.Fatalf("reconcile after delete: %v", err)
	}

	// Invalid backup payload rejected with 400
	badRestoreReq := httptest.NewRequest(http.MethodPost, "/api/v1/backup/restore", bytes.NewBufferString("not-a-sqlite-db"))
	badRestoreReq.Header.Set("Authorization", "Bearer "+tok)
	badRestoreRec := httptest.NewRecorder()
	router.ServeHTTP(badRestoreRec, badRestoreReq)
	if badRestoreRec.Code != http.StatusBadRequest {
		t.Fatalf("expected 400 for invalid backup upload, got %d", badRestoreRec.Code)
	}

	// Valid backup restore brings r-b back and bumps generation monotonically
	restoreReq := httptest.NewRequest(http.MethodPost, "/api/v1/backup/restore", bytes.NewReader(backupBytes))
	restoreReq.Header.Set("Authorization", "Bearer "+tok)
	restoreRec := httptest.NewRecorder()
	router.ServeHTTP(restoreRec, restoreReq)
	if restoreRec.Code != http.StatusOK {
		t.Fatalf("backup restore = %d: %s", restoreRec.Code, restoreRec.Body.String())
	}
	var restoreResp struct {
		Restored struct {
			Routes int `json:"routes"`
		} `json:"restored"`
		Release struct {
			Generation uint64 `json:"generation"`
		} `json:"release"`
	}
	_ = json.Unmarshal(restoreRec.Body.Bytes(), &restoreResp)
	if restoreResp.Restored.Routes != 2 || restoreResp.Release.Generation < 3 {
		t.Fatalf("unexpected restore response: %+v", restoreResp)
	}
	if chk := doReq(t, router, http.MethodGet, "/api/v1/routes/r-b", tok, nil); chk.Code != http.StatusOK {
		t.Fatalf("expected r-b restored, got %d", chk.Code)
	}

	// 6. Audit logs captured all admin mutations
	auditRec := doReq(t, router, http.MethodGet, "/api/v1/audit/logs?resource=routes&actor=admin", tok, nil)
	if auditRec.Code != http.StatusOK {
		t.Fatalf("audit logs = %d: %s", auditRec.Code, auditRec.Body.String())
	}
	var auditResp struct {
		Items []struct {
			ActorName string `json:"actor_name"`
			Resource  string `json:"resource"`
			Method    string `json:"method"`
		} `json:"items"`
		Total int `json:"total"`
	}
	_ = json.Unmarshal(auditRec.Body.Bytes(), &auditResp)
	if auditResp.Total < 3 || len(auditResp.Items) < 3 {
		t.Fatalf("expected >=3 route audit entries, got total=%d len=%d", auditResp.Total, len(auditResp.Items))
	}
}

func TestRBACUsersAndRoles(t *testing.T) {
	gin.SetMode(gin.TestMode)
	pools, err := db.Open(filepath.Join(t.TempDir(), "rbac.db"))
	if err != nil {
		t.Fatalf("open db: %v", err)
	}
	defer func() { _ = pools.Close() }()

	authSvc := auth.NewService(auth.NewRepository(pools), auth.Options{SessionTTL: time.Hour})
	if err := authSvc.SeedDefaultAdminIfEmpty(context.Background(), "admin", "StrongPassword!123"); err != nil {
		t.Fatalf("seed admin: %v", err)
	}
	syncRepo := syncbranch.NewRepository(pools)
	scheduler := syncbranch.NewScheduler(syncRepo, 0)
	router := newRouter(pools, authSvc, nil, scheduler, syncRepo)

	loginAdmin := doReq(t, router, http.MethodPost, "/api/v1/auth/login", "", map[string]any{
		"username": "admin",
		"password": "StrongPassword!123",
	})
	var adminRes auth.LoginResponse
	_ = json.Unmarshal(loginAdmin.Body.Bytes(), &adminRes)
	adminTok := adminRes.Token

	// Built-in roles seeded and immutable
	rolesRec := doReq(t, router, http.MethodGet, "/api/v1/auth/roles", adminTok, nil)
	if rolesRec.Code != http.StatusOK {
		t.Fatalf("list roles = %d: %s", rolesRec.Code, rolesRec.Body.String())
	}
	if delBI := doReq(t, router, http.MethodDelete, "/api/v1/auth/roles/viewer", adminTok, nil); delBI.Code != http.StatusForbidden {
		t.Fatalf("expected 403 deleting built-in role, got %d", delBI.Code)
	}

	// Create viewer user alice
	createAlice := doReq(t, router, http.MethodPost, "/api/v1/auth/users", adminTok, map[string]any{
		"username":             "alice",
		"password":             "AliceTempPass!123",
		"role":                 "viewer",
		"must_change_password": false,
	})
	if createAlice.Code != http.StatusCreated {
		t.Fatalf("create alice = %d: %s", createAlice.Code, createAlice.Body.String())
	}
	var alice auth.User
	_ = json.Unmarshal(createAlice.Body.Bytes(), &alice)

	loginAlice := doReq(t, router, http.MethodPost, "/api/v1/auth/login", "", map[string]any{
		"username": "alice",
		"password": "AliceTempPass!123",
	})
	var aliceRes auth.LoginResponse
	_ = json.Unmarshal(loginAlice.Body.Bytes(), &aliceRes)
	aliceTok := aliceRes.Token

	// Viewer can read routes, cannot write routes, cannot view users, cannot export secrets
	if rec := doReq(t, router, http.MethodGet, "/api/v1/routes", aliceTok, nil); rec.Code != http.StatusOK {
		t.Fatalf("viewer GET /routes = %d", rec.Code)
	}
	if rec := doReq(t, router, http.MethodPost, "/api/v1/routes", aliceTok, map[string]any{"host": "a.com", "path": "/"}); rec.Code != http.StatusForbidden {
		t.Fatalf("expected 403 viewer POST /routes, got %d", rec.Code)
	}
	if rec := doReq(t, router, http.MethodGet, "/api/v1/auth/users", aliceTok, nil); rec.Code != http.StatusForbidden {
		t.Fatalf("expected 403 viewer GET /auth/users, got %d", rec.Code)
	}
	if rec := doReq(t, router, http.MethodGet, "/api/v1/config/export", aliceTok, nil); rec.Code != http.StatusOK {
		t.Fatalf("expected 200 viewer config export, got %d", rec.Code)
	}
	if rec := doReq(t, router, http.MethodPost, "/api/v1/config/apply", aliceTok, map[string]any{"mode": "merge"}); rec.Code != http.StatusForbidden {
		t.Fatalf("expected 403 viewer config apply, got %d", rec.Code)
	}

	// Create custom role route-ops and assign to alice -> live session gains routes:write immediately
	createRole := doReq(t, router, http.MethodPost, "/api/v1/auth/roles", adminTok, map[string]any{
		"id":          "route-ops",
		"name":        "Route Operator",
		"description": "Manage routes only",
		"permissions": []string{"routes:read", "routes:write"},
	})
	if createRole.Code != http.StatusCreated {
		t.Fatalf("create custom role = %d: %s", createRole.Code, createRole.Body.String())
	}
	updAlice := doReq(t, router, http.MethodPut, "/api/v1/auth/users/"+alice.ID, adminTok, map[string]any{
		"role":     "route-ops",
		"disabled": false,
	})
	if updAlice.Code != http.StatusOK {
		t.Fatalf("assign route-ops to alice = %d: %s", updAlice.Code, updAlice.Body.String())
	}
	if rec := doReq(t, router, http.MethodPost, "/api/v1/routes", aliceTok, map[string]any{"host": "ops.example.com", "path": "/"}); rec.Code != http.StatusCreated {
		t.Fatalf("route-ops POST /routes = %d: %s", rec.Code, rec.Body.String())
	}
	if rec := doReq(t, router, http.MethodPost, "/api/v1/listeners", aliceTok, map[string]any{"port": 8089, "protocol": "http"}); rec.Code != http.StatusForbidden {
		t.Fatalf("expected 403 route-ops POST /listeners, got %d", rec.Code)
	}

	// Role in use cannot be deleted (409)
	if rec := doReq(t, router, http.MethodDelete, "/api/v1/auth/roles/route-ops", adminTok, nil); rec.Code != http.StatusConflict {
		t.Fatalf("expected 409 deleting role in use, got %d", rec.Code)
	}

	// Disabling alice immediately revokes active session
	if rec := doReq(t, router, http.MethodPut, "/api/v1/auth/users/"+alice.ID, adminTok, map[string]any{
		"role":     "route-ops",
		"disabled": true,
	}); rec.Code != http.StatusOK {
		t.Fatalf("disable alice = %d: %s", rec.Code, rec.Body.String())
	}
	if rec := doReq(t, router, http.MethodGet, "/api/v1/routes", aliceTok, nil); rec.Code != http.StatusUnauthorized {
		t.Fatalf("expected 401 after disabling alice, got %d", rec.Code)
	}

	// Admin cannot delete self
	if rec := doReq(t, router, http.MethodDelete, "/api/v1/auth/users/"+adminRes.Principal.ID, adminTok, nil); rec.Code != http.StatusBadRequest {
		t.Fatalf("expected 400 deleting self, got %d", rec.Code)
	}

	// Delete alice then delete route-ops cleanly
	if rec := doReq(t, router, http.MethodDelete, "/api/v1/auth/users/"+alice.ID, adminTok, nil); rec.Code != http.StatusNoContent {
		t.Fatalf("delete alice = %d", rec.Code)
	}
	if rec := doReq(t, router, http.MethodDelete, "/api/v1/auth/roles/route-ops", adminTok, nil); rec.Code != http.StatusNoContent {
		t.Fatalf("delete route-ops = %d", rec.Code)
	}
}

func TestChangeRequestGitOpsWorkflow(t *testing.T) {
	gin.SetMode(gin.TestMode)
	pools, err := db.Open(filepath.Join(t.TempDir(), "gitops.db"))
	if err != nil {
		t.Fatalf("open db: %v", err)
	}
	defer func() { _ = pools.Close() }()

	authSvc := auth.NewService(auth.NewRepository(pools), auth.Options{SessionTTL: time.Hour})
	if err := authSvc.SeedDefaultAdminIfEmpty(context.Background(), "admin", "StrongPassword!123"); err != nil {
		t.Fatalf("seed admin: %v", err)
	}
	syncRepo := syncbranch.NewRepository(pools)
	scheduler := syncbranch.NewScheduler(syncRepo, 0)
	router := newRouter(pools, authSvc, nil, scheduler, syncRepo)

	login := func(user, pass string) string {
		rec := doReq(t, router, http.MethodPost, "/api/v1/auth/login", "", map[string]any{
			"username": user,
			"password": pass,
		})
		if rec.Code != http.StatusOK {
			t.Fatalf("login %s = %d: %s", user, rec.Code, rec.Body.String())
		}
		var res auth.LoginResponse
		_ = json.Unmarshal(rec.Body.Bytes(), &res)
		return res.Token
	}

	adminTok := login("admin", "StrongPassword!123")

	// Create contributor (spec:write + pr:read, NO spec:apply) and viewer (pr:read only)
	for _, u := range []map[string]any{
		{"username": "dev1", "password": "Dev1Password!123", "role": "contributor", "must_change_password": false},
		{"username": "rev1", "password": "Rev1Password!123", "role": "viewer", "must_change_password": false},
	} {
		if rec := doReq(t, router, http.MethodPost, "/api/v1/auth/users", adminTok, u); rec.Code != http.StatusCreated {
			t.Fatalf("create user = %d: %s", rec.Code, rec.Body.String())
		}
	}
	devTok := login("dev1", "Dev1Password!123")
	revTok := login("rev1", "Rev1Password!123")

	// 1. dev1 creates a private commit (ONLY visible to dev1)
	commitRec := doReq(t, router, http.MethodPost, "/api/v1/changes/commits", devTok, map[string]any{
		"message": "Add payments upstream and route",
		"mode":    "merge",
		"payload": map[string]any{
			"upstreams": []map[string]any{
				{"id": "payments-svc", "servers": []map[string]any{{"addr": "10.0.1.5:8080"}}},
			},
			"routes": []map[string]any{
				{"id": "payments-api", "host": "pay.example.com", "path": "/v1", "upstream_id": "payments-svc"},
			},
		},
	})
	if commitRec.Code != http.StatusCreated {
		t.Fatalf("create commit = %d: %s", commitRec.Code, commitRec.Body.String())
	}
	var cmt struct {
		ID string `json:"id"`
	}
	_ = json.Unmarshal(commitRec.Body.Bytes(), &cmt)

	// Privacy invariant: admin sees 0 private commits, dev1 sees 1
	adminCommits := doReq(t, router, http.MethodGet, "/api/v1/changes/commits", adminTok, nil)
	var listResp struct {
		Total int `json:"total"`
	}
	_ = json.Unmarshal(adminCommits.Body.Bytes(), &listResp)
	if listResp.Total != 0 {
		t.Fatalf("expected admin to see 0 of dev1's private commits, got %d", listResp.Total)
	}
	devCommits := doReq(t, router, http.MethodGet, "/api/v1/changes/commits", devTok, nil)
	_ = json.Unmarshal(devCommits.Body.Bytes(), &listResp)
	if listResp.Total != 1 {
		t.Fatalf("expected dev1 to see 1 private commit, got %d", listResp.Total)
	}

	// 2. dev1 opens PR #1 from their commit
	prRec := doReq(t, router, http.MethodPost, "/api/v1/changes/prs", devTok, map[string]any{
		"commit_id":   cmt.ID,
		"title":       "Expose Payments API v1",
		"description": "Adds payments-svc upstream and /v1 route",
	})
	if prRec.Code != http.StatusCreated {
		t.Fatalf("create pr = %d: %s", prRec.Code, prRec.Body.String())
	}
	var pr struct {
		ID     string `json:"id"`
		Number int64  `json:"number"`
	}
	_ = json.Unmarshal(prRec.Body.Bytes(), &pr)
	if pr.Number != 1 {
		t.Fatalf("expected PR #1, got #%d", pr.Number)
	}

	// 3. Reviewer with pr:read inspects live diff and leaves comment
	detailRec := doReq(t, router, http.MethodGet, "/api/v1/changes/prs/"+pr.ID, revTok, nil)
	if detailRec.Code != http.StatusOK {
		t.Fatalf("get pr detail = %d: %s", detailRec.Code, detailRec.Body.String())
	}
	var detail struct {
		Diff struct {
			Added int `json:"added"`
		} `json:"diff"`
	}
	_ = json.Unmarshal(detailRec.Body.Bytes(), &detail)
	if detail.Diff.Added != 2 {
		t.Fatalf("expected 2 added items in diff, got %d", detail.Diff.Added)
	}
	if rec := doReq(t, router, http.MethodPost, "/api/v1/changes/prs/"+pr.ID+"/comments", revTok, map[string]any{
		"body": "LGTM, ready for operator apply",
	}); rec.Code != http.StatusCreated {
		t.Fatalf("add comment = %d: %s", rec.Code, rec.Body.String())
	}

	// 4. Neither dev1 nor rev1 can apply (403); rev1 cannot close (403)
	if rec := doReq(t, router, http.MethodPost, "/api/v1/changes/prs/"+pr.ID+"/apply", devTok, nil); rec.Code != http.StatusForbidden {
		t.Fatalf("expected 403 for contributor self-apply, got %d", rec.Code)
	}
	if rec := doReq(t, router, http.MethodPost, "/api/v1/changes/prs/"+pr.ID+"/apply", revTok, nil); rec.Code != http.StatusForbidden {
		t.Fatalf("expected 403 for viewer apply, got %d", rec.Code)
	}
	if rec := doReq(t, router, http.MethodPost, "/api/v1/changes/prs/"+pr.ID+"/close", revTok, nil); rec.Code != http.StatusForbidden {
		t.Fatalf("expected 403 for viewer close, got %d", rec.Code)
	}

	// 5. Admin with spec:apply merges & applies PR #1 atomically to live gateway
	applyRec := doReq(t, router, http.MethodPost, "/api/v1/changes/prs/"+pr.ID+"/apply", adminTok, map[string]any{
		"review_note": "Approved and merged",
	})
	if applyRec.Code != http.StatusOK {
		t.Fatalf("apply pr = %d: %s", applyRec.Code, applyRec.Body.String())
	}
	if rec := doReq(t, router, http.MethodGet, "/api/v1/routes/payments-api", adminTok, nil); rec.Code != http.StatusOK {
		t.Fatalf("expected payments-api live after PR apply, got %d", rec.Code)
	}
	// Re-applying merged PR returns 409
	if rec := doReq(t, router, http.MethodPost, "/api/v1/changes/prs/"+pr.ID+"/apply", adminTok, nil); rec.Code != http.StatusConflict {
		t.Fatalf("expected 409 re-applying merged PR, got %d", rec.Code)
	}
}

func TestObservabilityProxyAndRBAC(t *testing.T) {
	promSrv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.Header.Get("Authorization") != "Bearer secret-prom-tok" {
			http.Error(w, "unauthorized", http.StatusUnauthorized)
			return
		}
		w.Header().Set("Content-Type", "application/json")
		switch r.URL.Path {
		case "/api/v1/status/buildinfo":
			_, _ = w.Write([]byte(`{"status":"success","data":{"version":"2.53.0"}}`))
		case "/api/v1/query_range":
			_, _ = w.Write([]byte(`{"status":"success","data":{"resultType":"matrix","result":[{"metric":{"__name__":"aurora_http_requests_total","code":"200"},"values":[[1700000000,"12.5"],[1700000060,"18.0"]]}]}}`))
		case "/api/v1/label/__name__/values":
			_, _ = w.Write([]byte(`{"status":"success","data":["aurora_http_requests_total","aurora_requests_in_flight"]}`))
		default:
			http.NotFound(w, r)
		}
	}))
	defer promSrv.Close()

	lokiSrv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		switch r.URL.Path {
		case "/ready":
			_, _ = w.Write([]byte("ready"))
		case "/loki/api/v1/query_range":
			w.Header().Set("Content-Type", "application/json")
			_, _ = w.Write([]byte(`{"status":"success","data":{"resultType":"streams","result":[{"stream":{"service_name":"aurora-edge","level":"error"},"values":[["1700000060000000000","{\"method\":\"GET\",\"path\":\"/api/fail\",\"status\":502}"]]}]}}`))
		default:
			http.NotFound(w, r)
		}
	}))
	defer lokiSrv.Close()

	tempoSrv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		switch r.URL.Path {
		case "/ready":
			_, _ = w.Write([]byte("ready"))
		case "/api/search":
			w.Header().Set("Content-Type", "application/json")
			_, _ = w.Write([]byte(`{"traces":[{"traceID":"abc123def456","rootServiceName":"aurora-edge","rootTraceName":"GET /api/orders","startTimeUnixNano":"1700000060000000000","durationMs":42.5,"spanSet":{"matched":2}}]}`))
		case "/api/traces/abc123def456":
			w.Header().Set("Content-Type", "application/json")
			_, _ = w.Write([]byte(`{"batches":[{"resource":{"attributes":[{"key":"service.name","value":{"stringValue":"aurora-edge"}}]},"scopeSpans":[{"spans":[{"traceId":"abc123def456","spanId":"1111","name":"GET /api/orders","startTimeUnixNano":"1700000060000000000","endTimeUnixNano":"1700000060042500000","attributes":[{"key":"http.status_code","value":{"intValue":200}}]},{"traceId":"abc123def456","spanId":"2222","parentSpanId":"1111","name":"upstream:orders","startTimeUnixNano":"1700000060005000000","endTimeUnixNano":"1700000060040000000","attributes":[{"key":"http.status_code","value":{"intValue":200}}]}]}]}]}`))
		default:
			http.NotFound(w, r)
		}
	}))
	defer tempoSrv.Close()

	dbPath := filepath.Join(t.TempDir(), "obs.db")
	pools, err := db.Open(dbPath)
	if err != nil {
		t.Fatalf("open db: %v", err)
	}
	defer func() { _ = pools.Close() }()

	authSvc := auth.NewService(auth.NewRepository(pools), auth.Options{SessionTTL: time.Hour})
	if err := authSvc.SeedDefaultAdminIfEmpty(context.Background(), "admin", "StrongPassword!123"); err != nil {
		t.Fatalf("seed admin: %v", err)
	}
	syncRepo := syncbranch.NewRepository(pools)
	scheduler := syncbranch.NewScheduler(syncRepo, 0)
	router := newRouter(pools, authSvc, nil, scheduler, syncRepo)

	loginAdmin := doReq(t, router, http.MethodPost, "/api/v1/auth/login", "", map[string]any{
		"username": "admin",
		"password": "StrongPassword!123",
	})
	var adminAuth auth.LoginResponse
	_ = json.Unmarshal(loginAdmin.Body.Bytes(), &adminAuth)
	adminTok := adminAuth.Token

	// 1. Create Prometheus, Loki, Tempo connections (admin)
	recProm := doReq(t, router, http.MethodPost, "/api/v1/obs/connections", adminTok, map[string]any{
		"id":          "prom-main",
		"name":        "Main Prometheus",
		"signal":      "metrics",
		"provider":    "prometheus",
		"base_url":    promSrv.URL,
		"auth_type":   "bearer",
		"auth_secret": "secret-prom-tok",
	})
	if recProm.Code != http.StatusCreated {
		t.Fatalf("create prom conn = %d: %s", recProm.Code, recProm.Body.String())
	}
	if strings.Contains(recProm.Body.String(), "secret-prom-tok") {
		t.Fatalf("auth_secret must never be returned in API response")
	}
	if rec := doReq(t, router, http.MethodPost, "/api/v1/obs/connections/prom-main/test", adminTok, nil); rec.Code != http.StatusOK || !strings.Contains(rec.Body.String(), `"ok":true`) {
		t.Fatalf("test prom conn = %d: %s", rec.Code, rec.Body.String())
	}

	if rec := doReq(t, router, http.MethodPost, "/api/v1/obs/connections", adminTok, map[string]any{
		"id":       "loki-main",
		"name":     "Main Loki",
		"signal":   "logs",
		"provider": "loki",
		"base_url": lokiSrv.URL,
	}); rec.Code != http.StatusCreated {
		t.Fatalf("create loki conn = %d: %s", rec.Code, rec.Body.String())
	}
	if rec := doReq(t, router, http.MethodPost, "/api/v1/obs/connections", adminTok, map[string]any{
		"id":       "tempo-main",
		"name":     "Main Tempo",
		"signal":   "tracing",
		"provider": "tempo",
		"base_url": tempoSrv.URL,
	}); rec.Code != http.StatusCreated {
		t.Fatalf("create tempo conn = %d: %s", rec.Code, rec.Body.String())
	}

	// 2. Proxy queries across all 3 signals
	mRec := doReq(t, router, http.MethodPost, "/api/v1/obs/metrics/query", adminTok, map[string]any{
		"query": "aurora_http_requests_total",
		"start": 1700000000,
		"end":   1700000120,
	})
	if mRec.Code != http.StatusOK || !strings.Contains(mRec.Body.String(), "aurora_http_requests_total") {
		t.Fatalf("metrics query = %d: %s", mRec.Code, mRec.Body.String())
	}

	lRec := doReq(t, router, http.MethodPost, "/api/v1/obs/logs/query", adminTok, map[string]any{
		"query": `{service_name="aurora-edge"}`,
		"start": 1700000000,
		"end":   1700000120,
	})
	if lRec.Code != http.StatusOK || !strings.Contains(lRec.Body.String(), "/api/fail") {
		t.Fatalf("logs query = %d: %s", lRec.Code, lRec.Body.String())
	}

	tSearch := doReq(t, router, http.MethodPost, "/api/v1/obs/traces/search", adminTok, map[string]any{
		"service": "aurora-edge",
		"start":   1700000000,
		"end":     1700000120,
	})
	if tSearch.Code != http.StatusOK || !strings.Contains(tSearch.Body.String(), "abc123def456") {
		t.Fatalf("traces search = %d: %s", tSearch.Code, tSearch.Body.String())
	}

	tDetail := doReq(t, router, http.MethodGet, "/api/v1/obs/traces/abc123def456", adminTok, nil)
	if tDetail.Code != http.StatusOK || !strings.Contains(tDetail.Body.String(), "upstream:orders") {
		t.Fatalf("trace detail = %d: %s", tDetail.Code, tDetail.Body.String())
	}

	// 3. RBAC isolation: metrics-only user can query metrics, cannot query logs/traces or mutate connections
	if rec := doReq(t, router, http.MethodPost, "/api/v1/auth/roles", adminTok, map[string]any{
		"id":          "metrics-viewer",
		"name":        "Metrics Only",
		"permissions": []string{"obs:metrics:read"},
	}); rec.Code != http.StatusCreated {
		t.Fatalf("create metrics-viewer role = %d: %s", rec.Code, rec.Body.String())
	}
	if rec := doReq(t, router, http.MethodPost, "/api/v1/auth/users", adminTok, map[string]any{
		"username":             "sre_m",
		"password":             "SreMetricsPass!123",
		"role":                 "metrics-viewer",
		"must_change_password": false,
	}); rec.Code != http.StatusCreated {
		t.Fatalf("create sre_m = %d: %s", rec.Code, rec.Body.String())
	}
	loginRes := doReq(t, router, http.MethodPost, "/api/v1/auth/login", "", map[string]any{
		"username": "sre_m",
		"password": "SreMetricsPass!123",
	})
	var sreAuth auth.LoginResponse
	_ = json.Unmarshal(loginRes.Body.Bytes(), &sreAuth)

	if rec := doReq(t, router, http.MethodPost, "/api/v1/obs/metrics/query", sreAuth.Token, map[string]any{"query": "aurora_http_requests_total"}); rec.Code != http.StatusOK {
		t.Fatalf("metrics-viewer metrics query = %d", rec.Code)
	}
	if rec := doReq(t, router, http.MethodPost, "/api/v1/obs/logs/query", sreAuth.Token, map[string]any{"query": `{service_name="aurora-edge"}`}); rec.Code != http.StatusForbidden {
		t.Fatalf("expected 403 logs query for metrics-viewer, got %d", rec.Code)
	}
	if rec := doReq(t, router, http.MethodPost, "/api/v1/obs/traces/search", sreAuth.Token, map[string]any{"service": "aurora-edge"}); rec.Code != http.StatusForbidden {
		t.Fatalf("expected 403 traces search for metrics-viewer, got %d", rec.Code)
	}
	if rec := doReq(t, router, http.MethodDelete, "/api/v1/obs/connections/prom-main", sreAuth.Token, nil); rec.Code != http.StatusForbidden {
		t.Fatalf("expected 403 delete connection for metrics-viewer, got %d", rec.Code)
	}
}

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
	limiter := auth.NewLoginRateLimiter(5, time.Minute)
	defer limiter.Stop()

	syncRepo := syncbranch.NewRepository(pools)
	scheduler := syncbranch.NewScheduler(syncRepo, 0)
	router := newRouter(pools, authSvc, limiter, scheduler, syncRepo)

	// Unauthenticated protected endpoints must return 401
	if rec := doReq(t, router, http.MethodGet, "/api/v1/routes", "", nil); rec.Code != http.StatusUnauthorized {
		t.Fatalf("expected 401 on /routes without auth, got %d", rec.Code)
	}
	if rec := doReq(t, router, http.MethodGet, "/api/v1/sync/spec", "", nil); rec.Code != http.StatusUnauthorized {
		t.Fatalf("expected 401 on /sync/spec without auth, got %d", rec.Code)
	}

	// Bootstrap admin once
	rec := doReq(t, router, http.MethodPost, "/api/v1/auth/bootstrap", "", map[string]any{
		"username": "admin",
		"password": "StrongPassword!123",
	})
	if rec.Code != http.StatusCreated {
		t.Fatalf("bootstrap = %d: %s", rec.Code, rec.Body.String())
	}
	// Second bootstrap must fail with 409 Conflict
	rec = doReq(t, router, http.MethodPost, "/api/v1/auth/bootstrap", "", map[string]any{
		"username": "attacker",
		"password": "StrongPassword!123",
	})
	if rec.Code != http.StatusConflict {
		t.Fatalf("expected 409 on second bootstrap, got %d", rec.Code)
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
	if err := authSvc.SeedBootstrapIfEmpty(context.Background(), "admin", "StrongPassword!123"); err != nil {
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
	if err := authSvc.SeedBootstrapIfEmpty(context.Background(), "admin", "StrongPassword!123"); err != nil {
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

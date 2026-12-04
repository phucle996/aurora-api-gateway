package auth

import (
	"bytes"
	"encoding/json"
	"net/http"
	"net/http/httptest"
	"os"
	"testing"

	"aurora-backend/internal/platform/cache"
	"aurora-backend/internal/platform/storage"
)

func TestAuthPostgresWorkflow(t *testing.T) {
	dsn := os.Getenv("TEST_POSTGRES_DSN")
	if dsn == "" {
		t.Skip("set TEST_POSTGRES_DSN to run PostgreSQL integration test")
	}
	db, err := storage.OpenPostgres(dsn, "auth")
	if err != nil {
		t.Fatal(err)
	}
	defer db.Close()

	rdb, _ := cache.OpenRedis(os.Getenv("TEST_REDIS_ADDR"), "", 0)
	defer rdb.Close()

	store, err := NewStore(db)
	if err != nil {
		t.Fatal(err)
	}
	notifyHits := 0
	notifySrv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.URL.Path == "/internal/events" && r.Header.Get("X-Request-Id") != "" {
			notifyHits++
		}
		w.WriteHeader(http.StatusAccepted)
	}))
	defer notifySrv.Close()

	svc := NewService(store, Config{
		Instance:  "auth-test",
		JWTSecret: []byte("test-secret-key-123456"),
		NotifyURL: notifySrv.URL,
		Cache:     rdb,
	})
	mux := http.NewServeMux()
	svc.RegisterRoutes(mux)

	loginRec := httptest.NewRecorder()
	loginReq := httptest.NewRequest(http.MethodPost, "/api/social/auth/login", bytes.NewBufferString(`{"username":"alice","password":"SocialPass2026!"}`))
	mux.ServeHTTP(loginRec, loginReq)
	if loginRec.Code != http.StatusOK {
		t.Fatalf("login status = %d, body = %s", loginRec.Code, loginRec.Body.String())
	}
	var tokResp AuthTokenResult
	if err := json.Unmarshal(loginRec.Body.Bytes(), &tokResp); err != nil || tokResp.Token == "" {
		t.Fatalf("missing jwt token: %s", loginRec.Body.String())
	}

	meRec := httptest.NewRecorder()
	meReq := httptest.NewRequest(http.MethodGet, "/api/social/auth/me", nil)
	meReq.Header.Set("Authorization", "Bearer "+tokResp.Token)
	mux.ServeHTTP(meRec, meReq)
	if meRec.Code != http.StatusOK {
		t.Fatalf("me status = %d", meRec.Code)
	}

	followRec := httptest.NewRecorder()
	followReq := httptest.NewRequest(http.MethodGet, "/internal/following/alice", nil)
	mux.ServeHTTP(followRec, followReq)
	if followRec.Code != http.StatusOK {
		t.Fatalf("internal following status = %d", followRec.Code)
	}
}

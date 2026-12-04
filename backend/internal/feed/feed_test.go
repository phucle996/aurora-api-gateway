package feed

import (
	"bytes"
	"encoding/json"
	"net/http"
	"net/http/httptest"
	"os"
	"testing"
	"time"

	"aurora-backend/internal/platform/cache"
	"aurora-backend/internal/platform/storage"
)

func TestComputeRankScore(t *testing.T) {
	now := time.Unix(1700000000, 0)
	base := ComputeRankScore(now, 0, 0, false)
	engaged := ComputeRankScore(now, 5, 2, false)
	followed := ComputeRankScore(now, 0, 0, true)
	if engaged <= base || followed <= base {
		t.Fatalf("expected engagement (%v) and followed (%v) > base (%v)", engaged, followed, base)
	}
}

func TestFeedPostgresRedisPrefetch(t *testing.T) {
	dsn := os.Getenv("TEST_POSTGRES_DSN")
	if dsn == "" {
		t.Skip("set TEST_POSTGRES_DSN to run PostgreSQL+Redis integration test")
	}
	db, err := storage.OpenPostgres(dsn, "feed")
	if err != nil {
		t.Fatal(err)
	}
	defer db.Close()

	rdb, err := cache.OpenRedis(os.Getenv("TEST_REDIS_ADDR"), "", 0)
	if err != nil {
		t.Fatal(err)
	}
	defer rdb.Close()

	store, err := NewStore(db)
	if err != nil {
		t.Fatal(err)
	}
	svc := NewService(store, Config{
		Instance:  "feed-test",
		JWTSecret: []byte("test-secret-key-123456"),
		Cache:     rdb,
	})
	svc.precomputeGlobalFeed(t.Context())

	mux := http.NewServeMux()
	svc.RegisterRoutes(mux)

	rec := httptest.NewRecorder()
	req := httptest.NewRequest(http.MethodGet, "/api/social/feed/prefetch?cursor=0&limit=5", nil)
	mux.ServeHTTP(rec, req)
	if rec.Code != http.StatusOK {
		t.Fatalf("prefetch status = %d, body = %s", rec.Code, rec.Body.String())
	}
	var body struct {
		Source string               `json:"source"`
		Items  []FeedPostProjection `json:"items"`
	}
	if err := json.Unmarshal(rec.Body.Bytes(), &body); err != nil || len(body.Items) == 0 {
		t.Fatalf("unexpected prefetch payload: %s", rec.Body.String())
	}

	cRec := httptest.NewRecorder()
	cReq := httptest.NewRequest(http.MethodPost, "/api/social/posts", bytes.NewBufferString(`{"title":"PG Test","body":"Verify write-through rank","tags":"test"}`))
	cReq.Header.Set("X-User", "alice")
	mux.ServeHTTP(cRec, cReq)
	if cRec.Code != http.StatusCreated {
		t.Fatalf("create status = %d, body = %s", cRec.Code, cRec.Body.String())
	}
}

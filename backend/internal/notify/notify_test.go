package notify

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

func TestNotifyPostgresPubSub(t *testing.T) {
	dsn := os.Getenv("TEST_POSTGRES_DSN")
	if dsn == "" {
		t.Skip("set TEST_POSTGRES_DSN to run PostgreSQL notify test")
	}
	db, err := storage.OpenPostgres(dsn, "notify")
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
	svc := NewService(store, Config{
		Instance:  "notify-test",
		JWTSecret: []byte("test-secret-key-123456"),
		Cache:     rdb,
	})
	mux := http.NewServeMux()
	svc.RegisterRoutes(mux)

	evRec := httptest.NewRecorder()
	evReq := httptest.NewRequest(http.MethodPost, "/internal/events", bytes.NewBufferString(`{"recipient":"alice","actor":"bob","kind":"like","post_id":12,"message":"bob liked post #12"}`))
	mux.ServeHTTP(evRec, evReq)
	if evRec.Code != http.StatusAccepted {
		t.Fatalf("event status = %d", evRec.Code)
	}

	listRec := httptest.NewRecorder()
	listReq := httptest.NewRequest(http.MethodGet, "/api/social/notifications", nil)
	listReq.Header.Set("X-User", "alice")
	mux.ServeHTTP(listRec, listReq)
	if listRec.Code != http.StatusOK {
		t.Fatalf("list status = %d", listRec.Code)
	}
	var inbox InboxProjection
	if err := json.Unmarshal(listRec.Body.Bytes(), &inbox); err != nil || len(inbox.Items) == 0 {
		t.Fatalf("unexpected inbox: %s", listRec.Body.String())
	}
}

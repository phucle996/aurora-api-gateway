package search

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

func TestSearchPostgresGIN(t *testing.T) {
	dsn := os.Getenv("TEST_POSTGRES_DSN")
	if dsn == "" {
		t.Skip("set TEST_POSTGRES_DSN to run PostgreSQL search test")
	}
	db, err := storage.OpenPostgres(dsn, "search")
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
	svc := NewService(store, Config{Instance: "search-test", Cache: rdb})
	mux := http.NewServeMux()
	svc.RegisterRoutes(mux)

	idxRec := httptest.NewRecorder()
	idxReq := httptest.NewRequest(http.MethodPost, "/internal/index", bytes.NewBufferString(`{"post_id":99999,"author":"alice","title":"Espresso Craft","body":"Pour-over jasmine coffee notes","tags":"coffee,craft"}`))
	mux.ServeHTTP(idxRec, idxReq)
	if idxRec.Code != http.StatusAccepted {
		t.Fatalf("index status = %d", idxRec.Code)
	}

	qRec := httptest.NewRecorder()
	mux.ServeHTTP(qRec, httptest.NewRequest(http.MethodGet, "/api/social/search?q=espresso", nil))
	if qRec.Code != http.StatusOK {
		t.Fatalf("search status = %d", qRec.Code)
	}
	var resp struct {
		Count int `json:"count"`
	}
	if err := json.Unmarshal(qRec.Body.Bytes(), &resp); err != nil || resp.Count == 0 {
		t.Fatalf("expected hits, got %s", qRec.Body.String())
	}

	faultRec := httptest.NewRecorder()
	mux.ServeHTTP(faultRec, httptest.NewRequest(http.MethodGet, "/api/social/search?q=boom", nil))
	if faultRec.Code != http.StatusServiceUnavailable {
		t.Fatalf("expected 503 fault injection, got %d", faultRec.Code)
	}
}

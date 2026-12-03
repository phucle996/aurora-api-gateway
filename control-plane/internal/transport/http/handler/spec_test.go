package handler_test

import (
	"bytes"
	"context"
	"crypto/sha256"
	"encoding/hex"
	"io"
	"net/http"
	"net/http/httptest"
	"testing"

	"github.com/andybalholm/brotli"
	"github.com/gin-gonic/gin"
	"github.com/phucle996/aurora-api-gateway/control-plane/internal/domain/entity"
	"github.com/phucle996/aurora-api-gateway/control-plane/internal/service"
	"github.com/phucle996/aurora-api-gateway/control-plane/internal/transport/http/handler"
)

type stubSpecRepo struct {
	active     *entity.ClusterSpecRelease
	lastReport *entity.SpecReportCommand
}

func (s *stubSpecRepo) GetAuthorityData(ctx context.Context) (*entity.SpecAuthorityData, error) {
	return nil, nil
}

func (s *stubSpecRepo) RecordReport(ctx context.Context, cmd entity.SpecReportCommand) error {
	s.lastReport = &cmd
	return nil
}

func (s *stubSpecRepo) GetActiveSpecRelease(ctx context.Context) (*entity.ClusterSpecRelease, error) {
	return s.active, nil
}

func (s *stubSpecRepo) PublishSpecRelease(ctx context.Context, release entity.ClusterSpecRelease) (*entity.ClusterSpecRelease, error) {
	s.active = &release
	return &release, nil
}

func setupSpecTestRouter(repo *stubSpecRepo) *gin.Engine {
	gin.SetMode(gin.TestMode)
	r := gin.New()
	svc := service.NewSpecSyncService(repo)
	h := handler.NewSpecHandler(svc)
	r.GET("/api/v1/sync/spec", h.GetSpec)
	r.POST("/api/v1/sync/spec/report", h.ReportSpec)
	return r
}

func TestSpecHandler_GetSpec_And_ReportSpec(t *testing.T) {
	specJSON := `{"version":5,"release_id":7,"routes":[{"name":"r1","host":"api.local","path_prefix":"/"}]}`
	sum := sha256.Sum256([]byte(specJSON))
	digest := hex.EncodeToString(sum[:])

	repo := &stubSpecRepo{
		active: &entity.ClusterSpecRelease{
			ID:       7,
			Digest:   digest,
			SpecJSON: specJSON,
		},
	}
	router := setupSpecTestRouter(repo)

	// 1. 200 OK uncompressed JSON (no Accept-Encoding: br)
	w := httptest.NewRecorder()
	req := httptest.NewRequest(http.MethodGet, "/api/v1/sync/spec", nil)
	router.ServeHTTP(w, req)
	if w.Code != http.StatusOK {
		t.Fatalf("expected 200 OK, got %d: %s", w.Code, w.Body.String())
	}
	if w.Header().Get("Content-Encoding") != "" {
		t.Fatalf("expected no Content-Encoding, got %q", w.Header().Get("Content-Encoding"))
	}
	if w.Header().Get("ETag") != `"`+digest+`"` {
		t.Fatalf("expected ETag %q, got %q", `"`+digest+`"`, w.Header().Get("ETag"))
	}
	if w.Header().Get("X-Aurora-Spec-Hash") != digest {
		t.Fatalf("expected X-Aurora-Spec-Hash %q, got %q", digest, w.Header().Get("X-Aurora-Spec-Hash"))
	}
	if w.Header().Get("X-Aurora-Release-ID") != "7" {
		t.Fatalf("expected X-Aurora-Release-ID 7, got %q", w.Header().Get("X-Aurora-Release-ID"))
	}
	if w.Header().Get("Vary") != "Accept-Encoding" {
		t.Fatalf("expected Vary: Accept-Encoding, got %q", w.Header().Get("Vary"))
	}
	if w.Body.String() != specJSON {
		t.Fatalf("unexpected uncompressed JSON body: got %q, want %q", w.Body.String(), specJSON)
	}

	// 2. 200 OK with Accept-Encoding: br -> Content-Encoding: br, decodes to identical SpecJSON & SHA-256
	w = httptest.NewRecorder()
	req = httptest.NewRequest(http.MethodGet, "/api/v1/sync/spec", nil)
	req.Header.Set("Accept-Encoding", "gzip, br;q=0.9")
	router.ServeHTTP(w, req)
	if w.Code != http.StatusOK {
		t.Fatalf("expected 200 OK for br, got %d", w.Code)
	}
	if w.Header().Get("Content-Encoding") != "br" {
		t.Fatalf("expected Content-Encoding: br, got %q", w.Header().Get("Content-Encoding"))
	}
	if w.Header().Get("ETag") != `"`+digest+`"` || w.Header().Get("X-Aurora-Spec-Hash") != digest {
		t.Fatalf("expected ETag and X-Aurora-Spec-Hash to match %s", digest)
	}
	decoded, err := io.ReadAll(brotli.NewReader(bytes.NewReader(w.Body.Bytes())))
	if err != nil {
		t.Fatalf("failed to decompress brotli response: %v", err)
	}
	if string(decoded) != specJSON {
		t.Fatalf("decompressed JSON mismatch: got %q, want %q", string(decoded), specJSON)
	}
	decodedSum := sha256.Sum256(decoded)
	if hex.EncodeToString(decodedSum[:]) != digest {
		t.Fatalf("SHA-256 of decoded payload does not match header hash")
	}

	// 3. 304 Not Modified on If-None-Match (quoted and weak W/"...")
	for _, inm := range []string{`"` + digest + `"`, `W/"` + digest + `"`, digest} {
		w = httptest.NewRecorder()
		req = httptest.NewRequest(http.MethodGet, "/api/v1/sync/spec", nil)
		req.Header.Set("If-None-Match", inm)
		req.Header.Set("Accept-Encoding", "br")
		router.ServeHTTP(w, req)
		if w.Code != http.StatusNotModified {
			t.Fatalf("expected 304 Not Modified for If-None-Match=%q, got %d", inm, w.Code)
		}
		if w.Header().Get("ETag") != `"`+digest+`"` {
			t.Fatalf("expected ETag on 304, got %q", w.Header().Get("ETag"))
		}
		if w.Body.Len() != 0 {
			t.Fatalf("expected empty body on 304, got %d bytes", w.Body.Len())
		}
	}

	// 4. POST /api/v1/sync/spec/report -> 204 No Content
	w = httptest.NewRecorder()
	req = httptest.NewRequest(
		http.MethodPost,
		"/api/v1/sync/spec/report",
		bytes.NewBufferString(`{"release_id":7,"hash":"`+digest+`","status":"applied","message":"ok"}`),
	)
	req.Header.Set("Content-Type", "application/json")
	router.ServeHTTP(w, req)
	if w.Code != http.StatusNoContent {
		t.Fatalf("expected 204 No Content, got %d: %s", w.Code, w.Body.String())
	}
	if repo.lastReport == nil || repo.lastReport.ReleaseID != 7 || repo.lastReport.Hash != digest || repo.lastReport.Status != "applied" || repo.lastReport.Message != "ok" {
		t.Fatalf("unexpected recorded report: %+v", repo.lastReport)
	}

	// 5. POST /api/v1/sync/spec/report -> 400 Bad Request when hash or status missing
	for _, body := range []string{
		`{"release_id":7,"hash":"","status":"applied","message":"ok"}`,
		`{"release_id":7,"hash":"` + digest + `","status":"","message":"ok"}`,
		`{invalid`,
	} {
		w = httptest.NewRecorder()
		req = httptest.NewRequest(http.MethodPost, "/api/v1/sync/spec/report", bytes.NewBufferString(body))
		req.Header.Set("Content-Type", "application/json")
		router.ServeHTTP(w, req)
		if w.Code != http.StatusBadRequest {
			t.Fatalf("expected 400 Bad Request for payload %s, got %d", body, w.Code)
		}
	}
}

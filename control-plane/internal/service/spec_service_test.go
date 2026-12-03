package service_test

import (
	"bytes"
	"context"
	"io"
	"strings"
	"testing"

	"github.com/andybalholm/brotli"
	"github.com/phucle996/aurora-api-gateway/control-plane/internal/domain/entity"
	"github.com/phucle996/aurora-api-gateway/control-plane/internal/service"
)

type mockSpecRepo struct {
	authorityData     *entity.SpecAuthorityData
	authorityErr      error
	lastReport        *entity.SpecReportCommand
	activeRelease     *entity.ClusterSpecRelease
	publishedReleases []entity.ClusterSpecRelease
}

func (m *mockSpecRepo) GetAuthorityData(ctx context.Context) (*entity.SpecAuthorityData, error) {
	if m.authorityErr != nil {
		return nil, m.authorityErr
	}
	return m.authorityData, nil
}

func (m *mockSpecRepo) RecordReport(ctx context.Context, cmd entity.SpecReportCommand) error {
	m.lastReport = &cmd
	return nil
}

func (m *mockSpecRepo) GetActiveSpecRelease(ctx context.Context) (*entity.ClusterSpecRelease, error) {
	return m.activeRelease, nil
}

func (m *mockSpecRepo) PublishSpecRelease(ctx context.Context, release entity.ClusterSpecRelease) (*entity.ClusterSpecRelease, error) {
	rel := release
	rel.ID = int64(len(m.publishedReleases) + 1)
	m.publishedReleases = append(m.publishedReleases, rel)
	m.activeRelease = &rel
	return &rel, nil
}

func TestSpecSyncService_InSyncAndMismatch(t *testing.T) {
	specJSON := `{
  "version": 1,
  "release_id": 1,
  "routing_conf": "upstream backend { server 127.0.0.1:8080; }\nserver { server_name example.com; }",
  "extensions": [
    {
      "key": "builtin/metrics"
    }
  ]
}`
	mockRepo := &mockSpecRepo{
		activeRelease: &entity.ClusterSpecRelease{
			ID:       1,
			Digest:   "abcd1234efgh5678",
			SpecJSON: specJSON,
		},
	}
	svc := service.NewSpecSyncService(mockRepo)

	// 1. Query with empty/mismatch hash -> returns full JSON, Brotli payload, and InSync=false
	res1, err := svc.SyncSpec(context.Background(), entity.SpecSyncQuery{
		CurrentHash: "",
	})
	if err != nil {
		t.Fatalf("unexpected error: %v", err)
	}
	if res1.InSync {
		t.Fatalf("expected InSync=false on first query")
	}
	if res1.Hash != "abcd1234efgh5678" {
		t.Fatalf("expected hash 'abcd1234efgh5678', got %q", res1.Hash)
	}
	if res1.SpecJSON == "" {
		t.Fatalf("expected non-empty SpecJSON")
	}
	if len(res1.SpecBrotli) == 0 {
		t.Fatalf("expected non-empty SpecBrotli")
	}
	decoded, err := io.ReadAll(brotli.NewReader(bytes.NewReader(res1.SpecBrotli)))
	if err != nil {
		t.Fatalf("failed to decode SpecBrotli: %v", err)
	}
	if string(decoded) != specJSON {
		t.Fatalf("decoded SpecBrotli mismatch: got %q, want %q", string(decoded), specJSON)
	}
	if res1.ReleaseID != 1 {
		t.Fatalf("expected ReleaseID=1, got %d", res1.ReleaseID)
	}

	// Verify JSON content has authority items
	if !strings.Contains(res1.SpecJSON, "upstream backend") {
		t.Fatalf("expected SpecJSON to contain upstreams config")
	}
	if !strings.Contains(res1.SpecJSON, "example.com") {
		t.Fatalf("expected SpecJSON to contain routing for example.com")
	}
	if !strings.Contains(res1.SpecJSON, "builtin/metrics") {
		t.Fatalf("expected SpecJSON to contain extensions.metrics config")
	}

	// Second read hits cached Brotli slice (pointer identity)
	res1Cached, err := svc.SyncSpec(context.Background(), entity.SpecSyncQuery{})
	if err != nil {
		t.Fatalf("unexpected error: %v", err)
	}
	if len(res1Cached.SpecBrotli) == 0 || &res1Cached.SpecBrotli[0] != &res1.SpecBrotli[0] {
		t.Fatalf("expected second SyncSpec call to reuse cached SpecBrotli slice")
	}

	// 2. Query with matching hash -> returns InSync=true, SpecJSON="" (0 bytes payload)
	res2, err := svc.SyncSpec(context.Background(), entity.SpecSyncQuery{
		CurrentHash: res1.Hash,
	})
	if err != nil {
		t.Fatalf("unexpected error: %v", err)
	}
	if !res2.InSync {
		t.Fatalf("expected InSync=true when hash matches")
	}
	if res2.SpecJSON != "" {
		t.Fatalf("expected empty SpecJSON when InSync=true, got %q", res2.SpecJSON)
	}
	if res2.Hash != res1.Hash {
		t.Fatalf("expected matching hash, got %s vs %s", res2.Hash, res1.Hash)
	}

	// 3. ReportSpec forwards to repo
	reportCmd := entity.SpecReportCommand{
		ReleaseID: res1.ReleaseID,
		Hash:      res1.Hash,
		Status:    "in_sync",
		Message:   "Applied spec cleanly",
	}
	if err := svc.ReportSpec(context.Background(), reportCmd); err != nil {
		t.Fatalf("unexpected error on ReportSpec: %v", err)
	}
	if mockRepo.lastReport == nil || mockRepo.lastReport.Status != "in_sync" {
		t.Fatalf("expected report recorded in repo")
	}
}

func TestSpecSyncService_NoActiveRelease(t *testing.T) {
	mockRepo := &mockSpecRepo{}
	svc := service.NewSpecSyncService(mockRepo)

	res, err := svc.SyncSpec(context.Background(), entity.SpecSyncQuery{})
	if err != nil {
		t.Fatalf("unexpected error when no active release exists: %v", err)
	}
	if res == nil {
		t.Fatalf("expected result, got nil")
	}
	if res.InSync || res.SpecJSON != "" || len(res.SpecBrotli) != 0 {
		t.Fatalf("unexpected result for empty active release: %+v", res)
	}
}

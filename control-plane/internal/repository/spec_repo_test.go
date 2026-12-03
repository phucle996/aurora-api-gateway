package repository_test

import (
	"context"
	"database/sql"
	"testing"

	"github.com/phucle996/aurora-api-gateway/control-plane/internal/domain/entity"
	"github.com/phucle996/aurora-api-gateway/control-plane/internal/repository"
	"github.com/phucle996/aurora-api-gateway/control-plane/migrations"
	_ "modernc.org/sqlite"
)

func setupSpecTestDB(t *testing.T) *sql.DB {
	db, err := sql.Open("sqlite", ":memory:")
	if err != nil {
		t.Fatalf("failed to open sqlite in-memory: %v", err)
	}

	if _, err := db.Exec(migrations.Tables); err != nil {
		t.Fatalf("failed to execute migrations: %v", err)
	}
	if _, err := db.Exec(migrations.Seeds); err != nil {
		t.Fatalf("failed to execute seeds: %v", err)
	}

	// Seed Upstream
	_, err = db.Exec(`
		INSERT INTO upstreams (name, architecture_type, algorithm, servers_json, transport_json)
		VALUES ('app', 'Load Balancer', 'round_robin', '[{"address":"10.0.1.1:8080"}]', '{"keepAliveConnections":32}');

		-- Seed Route
		INSERT INTO routes (id, name, host, path, upstream_name, enabled)
		VALUES ('rt_1', 'service-root', 'service.local', '/', 'app', 1);

		INSERT INTO extension_instances (id, manifest_key, manifest_version, enabled, config_json)
		VALUES ('prometheus', 'builtin/prometheus', 1, 1, '{"port":9145,"prometheus":{"enabled":true,"path":"/metrics"}}');
	`)
	if err != nil {
		t.Fatalf("failed to seed test db: %v", err)
	}

	return db
}

func TestSpecSyncRepository_GetAuthorityData_Success(t *testing.T) {
	db := setupSpecTestDB(t)
	defer db.Close()

	repo := repository.NewSpecSyncRepository(db, db)
	ctx := context.Background()

	auth, err := repo.GetAuthorityData(ctx)
	if err != nil {
		t.Fatalf("unexpected error: %v", err)
	}

	if auth == nil {
		t.Fatalf("expected authority data, got nil")
	}

	if len(auth.UpstreamRecords) == 0 {
		t.Errorf("expected seeded upstreams to be rendered, got 0")
	}

	if len(auth.RoutingRecords) == 0 {
		t.Errorf("expected seeded routes to be loaded, got 0")
	} else if auth.RoutingRecords[0].Name != "service-root" {
		t.Errorf("expected seeded route name 'service-root', got %q", auth.RoutingRecords[0].Name)
	}

	if len(auth.Extensions) == 0 {
		t.Errorf("expected seeded extensions to be loaded, got 0")
	}
}

func TestSpecSyncRepository_RecordReport(t *testing.T) {
	db := setupSpecTestDB(t)
	defer db.Close()

	repo := repository.NewSpecSyncRepository(db, db)
	ctx := context.Background()

	cmd := entity.SpecReportCommand{
		ReleaseID: 99,
		Hash:      "abcd1234",
		Status:    "in_sync",
		Message:   "Applied OK",
	}
	if err := repo.RecordReport(ctx, cmd); err != nil {
		t.Fatalf("unexpected error recording report: %v", err)
	}
}

func TestSpecSyncRepository_SpecRelease_Lifecycle(t *testing.T) {
	db := setupSpecTestDB(t)
	defer db.Close()

	repo := repository.NewSpecSyncRepository(db, db)
	ctx := context.Background()

	// 1. Initially no active spec release
	active, err := repo.GetActiveSpecRelease(ctx)
	if err != nil {
		t.Fatalf("unexpected error getting active release: %v", err)
	}
	if active != nil {
		t.Fatalf("expected nil active release initially, got %+v", active)
	}

	// 2. Publish Revision 1
	rel1, err := repo.PublishSpecRelease(ctx, entity.ClusterSpecRelease{
		Digest:        "hash-revision-1",
		SpecJSON:      "version: 1\n",
		Actor:         "admin",
		ChangeSummary: "Initial baseline",
	})
	if err != nil {
		t.Fatalf("failed to publish release 1: %v", err)
	}
	if rel1.ID != 1 || rel1.Digest != "hash-revision-1" {
		t.Errorf("unexpected release 1 result: %+v", rel1)
	}

	// 3. GetActiveSpecRelease now returns Revision 1
	active1, err := repo.GetActiveSpecRelease(ctx)
	if err != nil || active1 == nil {
		t.Fatalf("failed to get active release 1: %v", err)
	}
	if active1.ID != 1 || active1.Digest != "hash-revision-1" || active1.SpecJSON != "version: 1\n" {
		t.Errorf("unexpected active 1: %+v", active1)
	}

	// 4. Publish Revision 2
	rel2, err := repo.PublishSpecRelease(ctx, entity.ClusterSpecRelease{
		Digest:        "hash-revision-2",
		SpecJSON:      "version: 2\n",
		Actor:         "secops",
		ChangeSummary: "Update rules",
	})
	if err != nil {
		t.Fatalf("failed to publish release 2: %v", err)
	}
	if rel2.ID != 2 || rel2.Digest != "hash-revision-2" {
		t.Errorf("unexpected release 2 result: %+v", rel2)
	}

	// 5. GetActiveSpecRelease now returns Revision 2
	active2, err := repo.GetActiveSpecRelease(ctx)
	if err != nil || active2 == nil {
		t.Fatalf("failed to get active release 2: %v", err)
	}
	if active2.ID != 2 || active2.Digest != "hash-revision-2" {
		t.Errorf("unexpected active 2: %+v", active2)
	}
}

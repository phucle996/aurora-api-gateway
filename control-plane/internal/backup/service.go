package backup

import (
	"bytes"
	"context"
	"os"
	"path/filepath"

	"github.com/phucle996/aurora-api-gateway/control-plane/internal/platform/httpx"
	syncbranch "github.com/phucle996/aurora-api-gateway/control-plane/internal/sync"
)

const MaxRestoreBytes = 64 << 20

var sqliteMagic = []byte("SQLite format 3\x00")

type Reconciler interface {
	ReconcileNow(ctx context.Context) (*syncbranch.Release, error)
}

type ReleaseSummary struct {
	Generation uint64 `json:"generation"`
	Digest     string `json:"digest"`
	Summary    string `json:"summary"`
	CreatedAt  string `json:"created_at"`
}

type RestoreResponse struct {
	Restored RestoredCounts  `json:"restored"`
	Release  *ReleaseSummary `json:"release,omitempty"`
}

type Service struct {
	repo       *Repository
	reconciler Reconciler
}

func NewService(repo *Repository, reconciler Reconciler) *Service {
	return &Service{repo: repo, reconciler: reconciler}
}

func (s *Service) CreateSnapshot(ctx context.Context) (filePath string, cleanup func(), err error) {
	tmpDir, err := os.MkdirTemp("", "aurora-cp-backup-*")
	if err != nil {
		return "", nil, httpx.Internal("create backup temp dir", err)
	}
	dst := filepath.Join(tmpDir, "aurora-control-plane.db")
	if err := s.repo.SnapshotToFile(ctx, dst); err != nil {
		_ = os.RemoveAll(tmpDir)
		return "", nil, err
	}
	return dst, func() { _ = os.RemoveAll(tmpDir) }, nil
}

func (s *Service) Restore(ctx context.Context, raw []byte) (*RestoreResponse, error) {
	if len(raw) < len(sqliteMagic) || !bytes.Equal(raw[:len(sqliteMagic)], sqliteMagic) {
		return nil, httpx.Validation("invalid_sqlite", "uploaded payload is not a valid SQLite 3 database")
	}

	tmpDir, err := os.MkdirTemp("", "aurora-cp-restore-*")
	if err != nil {
		return nil, httpx.Internal("create restore temp dir", err)
	}
	defer func() { _ = os.RemoveAll(tmpDir) }()

	src := filepath.Join(tmpDir, "upload.db")
	if err := os.WriteFile(src, raw, 0o600); err != nil {
		return nil, httpx.Internal("write restore temp file", err)
	}

	counts, err := s.repo.RestoreFromFile(ctx, src)
	if err != nil {
		return nil, err
	}

	resp := &RestoreResponse{Restored: counts}
	if s.reconciler != nil {
		rel, err := s.reconciler.ReconcileNow(ctx)
		if err != nil {
			return nil, httpx.Internal("reconcile after restore", err)
		}
		if rel != nil {
			resp.Release = &ReleaseSummary{
				Generation: rel.Generation,
				Digest:     rel.Digest,
				Summary:    rel.Summary,
				CreatedAt:  rel.CreatedAt,
			}
		}
	}
	return resp, nil
}

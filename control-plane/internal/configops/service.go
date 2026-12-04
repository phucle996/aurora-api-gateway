package configops

import (
	"context"
	"strings"

	"github.com/phucle996/aurora-api-gateway/control-plane/internal/platform/httpx"
	syncbranch "github.com/phucle996/aurora-api-gateway/control-plane/internal/sync"
)

type Reconciler interface {
	ReconcileNow(ctx context.Context) (*syncbranch.Release, error)
}

type Service struct {
	repo       *Repository
	reconciler Reconciler
}

func NewService(repo *Repository, reconciler Reconciler) *Service {
	return &Service{repo: repo, reconciler: reconciler}
}

func (s *Service) Export(ctx context.Context, includeSecrets bool) (*ExportDocument, error) {
	return s.repo.Export(ctx, includeSecrets)
}

func (s *Service) Apply(ctx context.Context, req ApplyRequest) (*ApplyResponse, error) {
	mode := strings.ToLower(strings.TrimSpace(req.Mode))
	if mode == "" {
		mode = "merge"
	}
	if mode != "merge" && mode != "replace" {
		return nil, httpx.Validation("invalid_mode", "mode must be 'merge' or 'replace'")
	}

	counts, err := s.repo.Apply(ctx, mode, req)
	if err != nil {
		return nil, err
	}

	resp := &ApplyResponse{
		Mode:    mode,
		Applied: counts,
	}
	if s.reconciler != nil {
		rel, err := s.reconciler.ReconcileNow(ctx)
		if err != nil {
			return nil, httpx.Internal("reconcile after config apply", err)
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

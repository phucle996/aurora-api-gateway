package ssl

import (
	"context"
	"strings"

	"github.com/phucle996/aurora-api-gateway/control-plane/internal/platform/httpx"
	"github.com/phucle996/aurora-api-gateway/control-plane/internal/platform/notify"
)

type Service struct {
	repo       *Repository
	reconciler notify.Triggerer
}

func NewService(repo *Repository, reconciler notify.Triggerer) *Service {
	if reconciler == nil {
		reconciler = notify.Noop{}
	}
	return &Service{repo: repo, reconciler: reconciler}
}

func (s *Service) List(ctx context.Context, page httpx.PageQuery) ([]SSL, int, error) {
	return s.repo.List(ctx, page)
}

func (s *Service) GetByID(ctx context.Context, id string) (*SSL, error) {
	item, _, err := s.repo.GetByID(ctx, id)
	return item, err
}

func (s *Service) Create(ctx context.Context, req UpsertRequest) (*SSL, error) {
	id := strings.TrimSpace(req.ID)
	if id == "" {
		id = httpx.NewID("ssl")
	}
	in, err := validateUpsert(id, req, "")
	if err != nil {
		return nil, err
	}
	created, err := s.repo.Create(ctx, in)
	if err != nil {
		return nil, err
	}
	s.reconciler.Trigger()
	return created, nil
}

func (s *Service) Upsert(ctx context.Context, id string, req UpsertRequest, expectedVersion *int64) (*SSL, bool, error) {
	id = strings.TrimSpace(id)
	existingKey := ""
	if _, keyPEM, err := s.repo.GetByID(ctx, id); err == nil {
		existingKey = keyPEM
	}
	in, err := validateUpsert(id, req, existingKey)
	if err != nil {
		return nil, false, err
	}
	item, created, err := s.repo.Upsert(ctx, in, expectedVersion)
	if err != nil {
		return nil, false, err
	}
	s.reconciler.Trigger()
	return item, created, nil
}

func (s *Service) SetEnabled(ctx context.Context, id string, enabled bool, expectedVersion *int64) (*SSL, error) {
	item, err := s.repo.SetEnabled(ctx, id, enabled, expectedVersion)
	if err != nil {
		return nil, err
	}
	s.reconciler.Trigger()
	return item, nil
}

func (s *Service) Delete(ctx context.Context, id string) error {
	if err := s.repo.Delete(ctx, id); err != nil {
		return err
	}
	s.reconciler.Trigger()
	return nil
}

package listener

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

func (s *Service) List(ctx context.Context, page httpx.PageQuery, protocol string) ([]Listener, int, error) {
	p := strings.ToLower(strings.TrimSpace(protocol))
	if p != "" && p != "http" && p != "https" && p != "tcp" && p != "udp" {
		return nil, 0, httpx.Validation("invalid_protocol", "protocol filter must be http, https, tcp, or udp")
	}
	return s.repo.List(ctx, page, p)
}

func (s *Service) GetByID(ctx context.Context, id string) (*Listener, error) {
	return s.repo.GetByID(ctx, id)
}

func (s *Service) Create(ctx context.Context, req UpsertRequest) (*Listener, error) {
	id := strings.TrimSpace(req.ID)
	if id == "" {
		id = httpx.NewID("lis")
	}
	in, err := validateUpsert(id, req)
	if err != nil {
		return nil, err
	}
	item, err := s.repo.Create(ctx, in)
	if err != nil {
		return nil, err
	}
	s.reconciler.Trigger()
	return item, nil
}

func (s *Service) Upsert(ctx context.Context, id string, req UpsertRequest, expectedVersion *int64) (*Listener, bool, error) {
	in, err := validateUpsert(strings.TrimSpace(id), req)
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

func (s *Service) SetEnabled(ctx context.Context, id string, enabled bool, expectedVersion *int64) (*Listener, error) {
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

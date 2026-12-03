// SyncSpec flow:
//   SyncSpec(CurrentHash)
//     |-- GetActiveSpecRelease() == nil     --> SpecSyncResult{InSync: false}
//     |-- CurrentHash == active.Digest      --> SpecSyncResult{InSync: true} (0-byte body)
//     '-- mismatch / empty                  --> atomic.Pointer[cachedBrotliSpec]
//                                                 |-- hit  (digest == active.Digest) --> SpecBrotli
//                                                 '-- miss --> brotli.NewWriterLevel(9) --> Store(next) --> SpecBrotli
package service

import (
	"bytes"
	"context"
	"fmt"
	"io"
	"sync/atomic"

	"github.com/andybalholm/brotli"
	"github.com/phucle996/aurora-api-gateway/control-plane/internal/domain/entity"
	"github.com/phucle996/aurora-api-gateway/control-plane/internal/domain/repo"
)

type cachedBrotliSpec struct {
	digest string
	br     []byte
}

// SpecSyncService handles declarative configuration sync queries and status reports.
type SpecSyncService struct {
	repo        repo.SpecSyncRepository
	brotliCache atomic.Pointer[cachedBrotliSpec]
}

// NewSpecSyncService creates a new SpecSyncService instance.
func NewSpecSyncService(repo repo.SpecSyncRepository) *SpecSyncService {
	if repo == nil {
		panic("specSyncRepo cannot be nil")
	}
	return &SpecSyncService{
		repo: repo,
	}
}

// SyncSpec serves the cluster declarative NodeSpec snapshot in O(1) time
// by reading the pre-compiled active release and reusing a level-9 Brotli cache.
func (s *SpecSyncService) SyncSpec(ctx context.Context, q entity.SpecSyncQuery) (*entity.SpecSyncResult, error) {
	active, err := s.repo.GetActiveSpecRelease(ctx)
	if err != nil {
		return nil, fmt.Errorf("failed to get active spec release: %w", err)
	}

	if active == nil {
		return &entity.SpecSyncResult{
			InSync:    false,
			ReleaseID: 0,
			Hash:      "",
			SpecJSON:  "",
		}, nil
	}

	if q.CurrentHash != "" && q.CurrentHash == active.Digest {
		return &entity.SpecSyncResult{
			InSync:    true,
			ReleaseID: active.ID,
			Hash:      active.Digest,
			SpecJSON:  "",
		}, nil
	}

	var specBrotli []byte
	if active.SpecJSON != "" {
		snap := s.brotliCache.Load()
		if snap == nil || snap.digest != active.Digest {
			var buf bytes.Buffer
			bw := brotli.NewWriterLevel(&buf, 9)
			_, writeErr := io.WriteString(bw, active.SpecJSON)
			closeErr := bw.Close()
			if writeErr != nil {
				return nil, fmt.Errorf("compress spec brotli: %w", writeErr)
			}
			if closeErr != nil {
				return nil, fmt.Errorf("close spec brotli writer: %w", closeErr)
			}
			snap = &cachedBrotliSpec{
				digest: active.Digest,
				br:     buf.Bytes(),
			}
			s.brotliCache.Store(snap)
		}
		specBrotli = snap.br
	}

	return &entity.SpecSyncResult{
		InSync:     false,
		ReleaseID:  active.ID,
		Hash:       active.Digest,
		SpecJSON:   active.SpecJSON,
		SpecBrotli: specBrotli,
	}, nil
}

// ReportSpec records the dataplane's applied spec version and status report.
func (s *SpecSyncService) ReportSpec(ctx context.Context, cmd entity.SpecReportCommand) error {
	return s.repo.RecordReport(ctx, cmd)
}

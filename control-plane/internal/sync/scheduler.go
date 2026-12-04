package sync

import (
	"bytes"
	"context"
	"encoding/json"
	"log"
	"sync"
	"sync/atomic"
	"time"

	"github.com/andybalholm/brotli"
)

type cachedBrotli struct {
	digest string
	data   []byte
}

type Scheduler struct {
	repo        *Repository
	debounce    time.Duration
	triggerCh   chan struct{}
	stopCh      chan struct{}
	stopOnce    sync.Once
	reconcileMu sync.Mutex
	brotliCache atomic.Pointer[cachedBrotli]
}

func NewScheduler(repo *Repository, debounce time.Duration) *Scheduler {
	if debounce < 0 {
		debounce = 50 * time.Millisecond
	}
	return &Scheduler{
		repo:      repo,
		debounce:  debounce,
		triggerCh: make(chan struct{}, 1),
		stopCh:    make(chan struct{}),
	}
}

func (s *Scheduler) Start(ctx context.Context) {
	if _, err := s.ReconcileNow(ctx); err != nil {
		log.Printf("[SyncScheduler] initial reconcile error: %v", err)
	}
	go s.loop()
}

func (s *Scheduler) Stop() {
	s.stopOnce.Do(func() {
		close(s.stopCh)
	})
}

func (s *Scheduler) Trigger() {
	select {
	case s.triggerCh <- struct{}{}:
	default:
	}
}

func (s *Scheduler) loop() {
	var timer *time.Timer
	var timerCh <-chan time.Time

	for {
		select {
		case <-s.stopCh:
			if timer != nil {
				timer.Stop()
			}
			return
		case <-s.triggerCh:
			if s.debounce == 0 {
				if _, err := s.ReconcileNow(context.Background()); err != nil {
					log.Printf("[SyncScheduler] reconcile error: %v", err)
				}
				continue
			}
			if timer == nil {
				timer = time.NewTimer(s.debounce)
				timerCh = timer.C
			} else {
				timer.Reset(s.debounce)
			}
		case <-timerCh:
			timer = nil
			timerCh = nil
			if _, err := s.ReconcileNow(context.Background()); err != nil {
				log.Printf("[SyncScheduler] reconcile error: %v", err)
			}
		}
	}
}

func (s *Scheduler) ReconcileNow(ctx context.Context) (*Release, error) {
	s.reconcileMu.Lock()
	defer s.reconcileMu.Unlock()
	return s.reconcileLocked(ctx)
}

func (s *Scheduler) reconcileLocked(ctx context.Context) (*Release, error) {
	snap, err := s.repo.ReadSnapshot(ctx)
	if err != nil {
		return nil, err
	}
	draft, err := compileSnapshot(snap)
	if err != nil {
		return nil, err
	}
	snapBytes, err := json.Marshal(snap.FullState)
	if err != nil {
		return nil, err
	}

	rel, published, err := s.repo.PublishIfChanged(ctx, draft.ContentDigest, draft.SummaryText, string(snapBytes), func(gen uint64) (string, string, error) {
		return renderFinalSpec(draft.Doc, gen)
	})
	if err != nil {
		return nil, err
	}
	if published {
		log.Printf("[SyncScheduler] published spec v5 gen=%d digest=%s (%s)", rel.Generation, rel.Digest[:12], rel.Summary)
	}
	return rel, nil
}

func (s *Scheduler) RollbackToGeneration(ctx context.Context, targetGen uint64) (*Release, error) {
	s.reconcileMu.Lock()
	defer s.reconcileMu.Unlock()

	if err := s.repo.RestoreGeneration(ctx, targetGen); err != nil {
		return nil, err
	}
	return s.reconcileLocked(ctx)
}

func (s *Scheduler) ValidateDryRun(ctx context.Context) (*compiledDraft, error) {
	snap, err := s.repo.ReadSnapshot(ctx)
	if err != nil {
		return nil, err
	}
	return compileSnapshot(snap)
}

func (s *Scheduler) GetSpec(ctx context.Context, currentHash string, wantBrotli bool) (*Release, bool, []byte, error) {
	rel, err := s.repo.GetActiveRelease(ctx)
	if err != nil {
		return nil, false, nil, err
	}
	if rel == nil {
		rel, err = s.ReconcileNow(ctx)
		if err != nil {
			return nil, false, nil, err
		}
	}

	if currentHash != "" && currentHash == rel.Digest {
		return rel, true, nil, nil
	}

	if !wantBrotli {
		return rel, false, nil, nil
	}

	if cached := s.brotliCache.Load(); cached != nil && cached.digest == rel.Digest {
		return rel, false, cached.data, nil
	}

	var buf bytes.Buffer
	bw := brotli.NewWriterLevel(&buf, brotli.BestCompression)
	if _, err := bw.Write([]byte(rel.SpecJSON)); err != nil {
		return rel, false, nil, nil
	}
	if err := bw.Close(); err != nil {
		return rel, false, nil, nil
	}
	compressed := buf.Bytes()
	s.brotliCache.Store(&cachedBrotli{digest: rel.Digest, data: compressed})
	return rel, false, compressed, nil
}

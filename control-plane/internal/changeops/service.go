package changeops

import (
	"context"
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"fmt"
	"strings"

	"github.com/phucle996/aurora-api-gateway/control-plane/internal/configops"
	"github.com/phucle996/aurora-api-gateway/control-plane/internal/platform/httpx"
	syncbranch "github.com/phucle996/aurora-api-gateway/control-plane/internal/sync"
)

type Service struct {
	repo     *Repository
	cfgSvc   *configops.Service
	syncRepo *syncbranch.Repository
}

func NewService(repo *Repository, cfgSvc *configops.Service, syncRepo *syncbranch.Repository) *Service {
	return &Service{repo: repo, cfgSvc: cfgSvc, syncRepo: syncRepo}
}

func (s *Service) ListMyCommits(ctx context.Context, actor Actor) ([]Commit, error) {
	return s.repo.ListCommitsByAuthor(ctx, actor.ID)
}

func (s *Service) CreateCommit(ctx context.Context, actor Actor, req CreateCommitRequest) (*Commit, error) {
	msg := strings.TrimSpace(req.Message)
	if len(msg) < 2 || len(msg) > 200 {
		return nil, httpx.Validation("invalid_message", "commit message must be 2..200 characters")
	}

	mode := strings.ToLower(strings.TrimSpace(req.Mode))
	if mode == "" {
		mode = "merge"
	}
	if mode != "merge" && mode != "replace" {
		return nil, httpx.Validation("invalid_mode", "mode must be 'merge' or 'replace'")
	}

	if len(req.Payload) == 0 {
		return nil, httpx.Validation("missing_payload", "payload is required")
	}

	var parsed configops.ApplyRequest
	dec := json.NewDecoder(strings.NewReader(string(req.Payload)))
	dec.DisallowUnknownFields()
	if err := dec.Decode(&parsed); err != nil {
		return nil, httpx.Validation("invalid_payload", fmt.Sprintf("invalid declarative spec payload: %v", err))
	}
	parsed.Mode = mode
	canonical, err := json.Marshal(parsed)
	if err != nil {
		return nil, httpx.Internal("marshal commit payload", err)
	}

	sum := sha256.Sum256(canonical)
	summary := fmt.Sprintf("routes=%d listeners=%d upstreams=%d plugins=%d etps=%d ssls=%d",
		len(parsed.Routes), len(parsed.Listeners), len(parsed.Upstreams),
		len(parsed.Plugins), len(parsed.ETPs), len(parsed.SSLs))

	var baseGen uint64
	if rel, err := s.syncRepo.GetActiveRelease(ctx); err == nil && rel != nil {
		baseGen = rel.Generation
	}

	return s.repo.CreateCommit(ctx, Commit{
		ID:             httpx.NewID("cmt"),
		AuthorID:       actor.ID,
		AuthorName:     actor.Name,
		BaseGeneration: baseGen,
		Mode:           mode,
		Message:        msg,
		Payload:        canonical,
		PayloadHash:    hex.EncodeToString(sum[:]),
		Summary:        summary,
	})
}

func (s *Service) DeleteMyCommit(ctx context.Context, actor Actor, commitID string) error {
	return s.repo.DeleteCommitByAuthor(ctx, actor.ID, strings.TrimSpace(commitID))
}

func (s *Service) PreviewDiff(ctx context.Context, req PreviewDiffRequest) (*DiffSummary, error) {
	mode := strings.ToLower(strings.TrimSpace(req.Mode))
	if mode == "" {
		mode = "merge"
	}
	if mode != "merge" && mode != "replace" {
		return nil, httpx.Validation("invalid_mode", "mode must be 'merge' or 'replace'")
	}
	if len(req.Payload) == 0 {
		return nil, httpx.Validation("missing_payload", "payload is required")
	}
	var parsed configops.ApplyRequest
	dec := json.NewDecoder(strings.NewReader(string(req.Payload)))
	dec.DisallowUnknownFields()
	if err := dec.Decode(&parsed); err != nil {
		return nil, httpx.Validation("invalid_payload", fmt.Sprintf("invalid declarative spec payload: %v", err))
	}
	liveDoc, err := s.cfgSvc.Export(ctx, false)
	if err != nil {
		return nil, err
	}
	diff := computeDiff(mode, liveDoc, parsed)
	return &diff, nil
}

func (s *Service) GetMyCommitDiff(ctx context.Context, actor Actor, commitID string) (*DiffSummary, error) {
	c, err := s.repo.GetCommitByAuthor(ctx, actor.ID, strings.TrimSpace(commitID))
	if err != nil {
		return nil, err
	}
	var parsed configops.ApplyRequest
	_ = json.Unmarshal(c.Payload, &parsed)
	liveDoc, err := s.cfgSvc.Export(ctx, false)
	if err != nil {
		return nil, err
	}
	diff := computeDiff(c.Mode, liveDoc, parsed)
	return &diff, nil
}

func (s *Service) UpdatePRCommit(ctx context.Context, prID string, actor Actor, commitID string) (*PullRequest, error) {
	cid := strings.TrimSpace(commitID)
	if cid == "" {
		return nil, httpx.Validation("missing_commit_id", "commit_id is required")
	}
	return s.repo.UpdatePRCommit(ctx, strings.TrimSpace(prID), actor, cid)
}

func (s *Service) ListPRs(ctx context.Context, statusFilter string) ([]PullRequest, error) {
	st := strings.ToLower(strings.TrimSpace(statusFilter))
	if st != "" && st != "open" && st != "merged" && st != "closed" {
		return nil, httpx.Validation("invalid_status", "status filter must be open, merged, or closed")
	}
	return s.repo.ListPRs(ctx, st)
}

func (s *Service) CreatePR(ctx context.Context, actor Actor, req CreatePRRequest) (*PullRequest, error) {
	commitID := strings.TrimSpace(req.CommitID)
	if commitID == "" {
		return nil, httpx.Validation("missing_commit_id", "commit_id is required")
	}
	title := strings.TrimSpace(req.Title)
	if len(title) < 2 || len(title) > 160 {
		return nil, httpx.Validation("invalid_title", "title must be 2..160 characters")
	}
	desc := strings.TrimSpace(req.Description)
	if len(desc) > 2000 {
		return nil, httpx.Validation("invalid_description", "description must be <= 2000 characters")
	}
	return s.repo.CreatePRFromCommit(ctx, httpx.NewID("pr"), actor, commitID, title, desc)
}

func (s *Service) GetPRDetail(ctx context.Context, prID string) (*PullRequestDetail, error) {
	pr, comments, err := s.repo.GetPR(ctx, strings.TrimSpace(prID))
	if err != nil {
		return nil, err
	}

	var liveGen uint64
	if rel, err := s.syncRepo.GetActiveRelease(ctx); err == nil && rel != nil {
		liveGen = rel.Generation
	}

	var diff DiffSummary
	if pr.Status == "merged" && pr.AppliedDiffJSON != "" {
		if err := json.Unmarshal([]byte(pr.AppliedDiffJSON), &diff); err != nil {
			diff = DiffSummary{Items: []DiffItem{}}
		}
	} else {
		var proposed configops.ApplyRequest
		_ = json.Unmarshal(pr.Payload, &proposed)

		liveDoc, err := s.cfgSvc.Export(ctx, false)
		if err != nil {
			return nil, err
		}
		diff = computeDiff(pr.Mode, liveDoc, proposed)
	}

	return &PullRequestDetail{
		PullRequest:    *pr,
		LiveGeneration: liveGen,
		StaleBase:      pr.Status == "open" && liveGen > pr.BaseGeneration,
		Diff:           diff,
		Comments:       comments,
	}, nil
}

func (s *Service) AddComment(ctx context.Context, prID string, actor Actor, req CreateCommentRequest) (*PRComment, error) {
	body := strings.TrimSpace(req.Body)
	if len(body) < 1 || len(body) > 2000 {
		return nil, httpx.Validation("invalid_comment", "comment body must be 1..2000 characters")
	}
	return s.repo.AddComment(ctx, strings.TrimSpace(prID), actor, body)
}

func (s *Service) ClosePR(ctx context.Context, prID string, actor Actor, req ReviewActionRequest) (*PullRequest, error) {
	note := strings.TrimSpace(req.ReviewNote)
	if len(note) > 1000 {
		return nil, httpx.Validation("invalid_review_note", "review_note must be <= 1000 characters")
	}
	return s.repo.ClosePR(ctx, strings.TrimSpace(prID), actor, note)
}

func (s *Service) ApplyPR(ctx context.Context, prID string, reviewer Actor, req ReviewActionRequest) (*PullRequest, *configops.ApplyResponse, error) {
	note := strings.TrimSpace(req.ReviewNote)
	if len(note) > 1000 {
		return nil, nil, httpx.Validation("invalid_review_note", "review_note must be <= 1000 characters")
	}

	pr, _, err := s.repo.GetPR(ctx, strings.TrimSpace(prID))
	if err != nil {
		return nil, nil, err
	}
	if pr.Status != "open" {
		return nil, nil, httpx.Conflict("pr_not_open", fmt.Sprintf("pull request #%d is already %q", pr.Number, pr.Status), nil)
	}

	var applyReq configops.ApplyRequest
	if err := json.Unmarshal(pr.Payload, &applyReq); err != nil {
		return nil, nil, httpx.Internal("decode pr payload", err)
	}
	applyReq.Mode = pr.Mode

	// Snapshot the exact pre-apply diff so merged PRs retain permanent audit diffs.
	var appliedDiffJSON string
	if beforeDoc, err := s.cfgSvc.Export(ctx, false); err == nil {
		snapDiff := computeDiff(pr.Mode, beforeDoc, applyReq)
		if raw, err := json.Marshal(snapDiff); err == nil {
			appliedDiffJSON = string(raw)
		}
	}

	applyRes, err := s.cfgSvc.Apply(ctx, applyReq)
	if err != nil {
		return nil, nil, err
	}

	var appliedGen uint64
	if applyRes.Release != nil {
		appliedGen = applyRes.Release.Generation
	}

	mergedPR, err := s.repo.MarkPRMerged(ctx, pr.ID, reviewer, note, appliedGen, appliedDiffJSON)
	if err != nil {
		return nil, applyRes, err
	}
	return mergedPR, applyRes, nil
}

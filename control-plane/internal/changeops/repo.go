package changeops

import (
	"context"
	"database/sql"
	"encoding/json"
	"errors"
	"fmt"

	"github.com/phucle996/aurora-api-gateway/control-plane/internal/platform/db"
	"github.com/phucle996/aurora-api-gateway/control-plane/internal/platform/httpx"
)

type Repository struct {
	pools *db.Pools
}

func NewRepository(pools *db.Pools) *Repository {
	return &Repository{pools: pools}
}

func (r *Repository) ListCommitsByAuthor(ctx context.Context, authorID string) ([]Commit, error) {
	rows, err := r.pools.Reader.QueryContext(ctx, `
		WITH mine AS (
			SELECT id, author_id, author_name, base_generation, mode, message,
			       payload_json, payload_hash, summary, created_at
			FROM spec_commits
			WHERE author_id = ?
			ORDER BY created_at DESC, id DESC
			LIMIT 200
		)
		SELECT id, author_id, author_name, base_generation, mode, message,
		       payload_json, payload_hash, summary, created_at
		FROM mine
	`, authorID)
	if err != nil {
		return nil, httpx.Internal("list private commits", err)
	}
	defer rows.Close()

	out := make([]Commit, 0)
	for rows.Next() {
		var c Commit
		var raw string
		if err := rows.Scan(
			&c.ID, &c.AuthorID, &c.AuthorName, &c.BaseGeneration, &c.Mode, &c.Message,
			&raw, &c.PayloadHash, &c.Summary, &c.CreatedAt,
		); err != nil {
			return nil, httpx.Internal("scan private commit", err)
		}
		c.Payload = json.RawMessage(raw)
		out = append(out, c)
	}
	return out, rows.Err()
}

func (r *Repository) GetCommitByAuthor(ctx context.Context, authorID, commitID string) (*Commit, error) {
	var c Commit
	var raw string
	err := r.pools.Reader.QueryRowContext(ctx, `
		SELECT id, author_id, author_name, base_generation, mode, message,
		       payload_json, payload_hash, summary, created_at
		FROM spec_commits
		WHERE id = ? AND author_id = ?
	`, commitID, authorID).Scan(
		&c.ID, &c.AuthorID, &c.AuthorName, &c.BaseGeneration, &c.Mode, &c.Message,
		&raw, &c.PayloadHash, &c.Summary, &c.CreatedAt,
	)
	if errors.Is(err, sql.ErrNoRows) {
		return nil, httpx.NotFound("commit_not_found", fmt.Sprintf("private commit %q not found", commitID))
	}
	if err != nil {
		return nil, httpx.Internal("get private commit", err)
	}
	c.Payload = json.RawMessage(raw)
	return &c, nil
}

func (r *Repository) CreateCommit(ctx context.Context, c Commit) (*Commit, error) {
	now := db.NowUTC()
	c.CreatedAt = now
	if _, err := r.pools.Writer.ExecContext(ctx, `
		INSERT INTO spec_commits (
			id, author_id, author_name, base_generation, mode, message,
			payload_json, payload_hash, summary, created_at
		) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
	`, c.ID, c.AuthorID, c.AuthorName, c.BaseGeneration, c.Mode, c.Message,
		string(c.Payload), c.PayloadHash, c.Summary, now); err != nil {
		return nil, httpx.Internal("insert spec commit", err)
	}
	return &c, nil
}

func (r *Repository) DeleteCommitByAuthor(ctx context.Context, authorID, commitID string) error {
	tx, err := r.pools.Writer.BeginTx(ctx, nil)
	if err != nil {
		return httpx.Internal("begin delete commit tx", err)
	}
	defer tx.Rollback()

	var owned, openPRs int
	if err := tx.QueryRowContext(ctx, `
		WITH target AS (SELECT id FROM spec_commits WHERE id = ? AND author_id = ?),
		     open_pr AS (SELECT id FROM spec_prs WHERE commit_id = ? AND status = 'open')
		SELECT (SELECT COUNT(1) FROM target), (SELECT COUNT(1) FROM open_pr)
	`, commitID, authorID, commitID).Scan(&owned, &openPRs); err != nil {
		return httpx.Internal("check delete commit guards", err)
	}
	if owned == 0 {
		return httpx.NotFound("commit_not_found", fmt.Sprintf("commit %q not found", commitID))
	}
	if openPRs > 0 {
		return httpx.Conflict("commit_in_open_pr", "cannot delete a commit attached to an open pull request", nil)
	}
	if _, err := tx.ExecContext(ctx, `DELETE FROM spec_commits WHERE id = ? AND author_id = ?`, commitID, authorID); err != nil {
		return httpx.Internal("delete spec commit", err)
	}
	if err := tx.Commit(); err != nil {
		return httpx.Internal("commit delete spec commit", err)
	}
	return nil
}

func (r *Repository) ListPRs(ctx context.Context, statusFilter string) ([]PullRequest, error) {
	rows, err := r.pools.Reader.QueryContext(ctx, `
		WITH filtered AS (
			SELECT id, number, title, description, commit_id, author_id, author_name,
			       base_generation, mode, payload_hash, summary, status,
			       reviewer_id, reviewer_name, review_note, applied_generation,
			       created_at, updated_at, merged_at
			FROM spec_prs
			WHERE (? = '' OR status = ?)
			ORDER BY number DESC
			LIMIT 200
		),
		comment_counts AS (
			SELECT pr_id, COUNT(1) AS cnt FROM spec_pr_comments GROUP BY pr_id
		)
		SELECT f.id, f.number, f.title, f.description, f.commit_id, f.author_id, f.author_name,
		       f.base_generation, f.mode, f.payload_hash, f.summary, f.status,
		       f.reviewer_id, f.reviewer_name, f.review_note, f.applied_generation,
		       COALESCE(c.cnt, 0), f.created_at, f.updated_at, f.merged_at
		FROM filtered f
		LEFT JOIN comment_counts c ON c.pr_id = f.id
		ORDER BY f.number DESC
	`, statusFilter, statusFilter)
	if err != nil {
		return nil, httpx.Internal("list pull requests", err)
	}
	defer rows.Close()

	out := make([]PullRequest, 0)
	for rows.Next() {
		var pr PullRequest
		if err := rows.Scan(
			&pr.ID, &pr.Number, &pr.Title, &pr.Description, &pr.CommitID, &pr.AuthorID, &pr.AuthorName,
			&pr.BaseGeneration, &pr.Mode, &pr.PayloadHash, &pr.Summary, &pr.Status,
			&pr.ReviewerID, &pr.ReviewerName, &pr.ReviewNote, &pr.AppliedGeneration,
			&pr.CommentCount, &pr.CreatedAt, &pr.UpdatedAt, &pr.MergedAt,
		); err != nil {
			return nil, httpx.Internal("scan pull request", err)
		}
		out = append(out, pr)
	}
	return out, rows.Err()
}

func (r *Repository) GetPR(ctx context.Context, prID string) (*PullRequest, []PRComment, error) {
	var pr PullRequest
	var rawPayload string
	err := r.pools.Reader.QueryRowContext(ctx, `
		WITH target AS (
			SELECT id, number, title, description, commit_id, author_id, author_name,
			       base_generation, mode, payload_json, payload_hash, summary, status,
			       reviewer_id, reviewer_name, review_note, applied_generation,
			       applied_diff_json, created_at, updated_at, merged_at
			FROM spec_prs
			WHERE id = ?
		)
		SELECT id, number, title, description, commit_id, author_id, author_name,
		       base_generation, mode, payload_json, payload_hash, summary, status,
		       reviewer_id, reviewer_name, review_note, applied_generation,
		       applied_diff_json, created_at, updated_at, merged_at
		FROM target
	`, prID).Scan(
		&pr.ID, &pr.Number, &pr.Title, &pr.Description, &pr.CommitID, &pr.AuthorID, &pr.AuthorName,
		&pr.BaseGeneration, &pr.Mode, &rawPayload, &pr.PayloadHash, &pr.Summary, &pr.Status,
		&pr.ReviewerID, &pr.ReviewerName, &pr.ReviewNote, &pr.AppliedGeneration,
		&pr.AppliedDiffJSON, &pr.CreatedAt, &pr.UpdatedAt, &pr.MergedAt,
	)
	if errors.Is(err, sql.ErrNoRows) {
		return nil, nil, httpx.NotFound("pr_not_found", fmt.Sprintf("pull request %q not found", prID))
	}
	if err != nil {
		return nil, nil, httpx.Internal("get pull request", err)
	}
	pr.Payload = json.RawMessage(rawPayload)

	rows, err := r.pools.Reader.QueryContext(ctx, `
		SELECT id, pr_id, author_id, author_name, body, created_at
		FROM spec_pr_comments
		WHERE pr_id = ?
		ORDER BY id ASC
	`, prID)
	if err != nil {
		return nil, nil, httpx.Internal("list pr comments", err)
	}
	defer rows.Close()

	comments := make([]PRComment, 0)
	for rows.Next() {
		var cm PRComment
		if err := rows.Scan(&cm.ID, &cm.PRID, &cm.AuthorID, &cm.AuthorName, &cm.Body, &cm.CreatedAt); err != nil {
			return nil, nil, httpx.Internal("scan pr comment", err)
		}
		comments = append(comments, cm)
	}
	if err := rows.Err(); err != nil {
		return nil, nil, httpx.Internal("iterate pr comments", err)
	}
	pr.CommentCount = len(comments)
	return &pr, comments, nil
}

func (r *Repository) CreatePRFromCommit(ctx context.Context, prID string, author Actor, commitID, title, desc string) (*PullRequest, error) {
	now := db.NowUTC()
	tx, err := r.pools.Writer.BeginTx(ctx, nil)
	if err != nil {
		return nil, httpx.Internal("begin create pr tx", err)
	}
	defer tx.Rollback()

	var (
		baseGen     uint64
		mode        string
		payloadJSON string
		payloadHash string
		summary     string
		openDup     int
		nextNum     int64
	)
	err = tx.QueryRowContext(ctx, `
		WITH src AS (
			SELECT base_generation, mode, payload_json, payload_hash, summary
			FROM spec_commits
			WHERE id = ? AND author_id = ?
		),
		dup AS (
			SELECT id FROM spec_prs WHERE commit_id = ? AND status = 'open'
		),
		seq AS (
			SELECT COALESCE(MAX(number), 0) + 1 AS next_num FROM spec_prs
		)
		SELECT COALESCE((SELECT base_generation FROM src LIMIT 1), 0),
		       COALESCE((SELECT mode FROM src LIMIT 1), ''),
		       COALESCE((SELECT payload_json FROM src LIMIT 1), ''),
		       COALESCE((SELECT payload_hash FROM src LIMIT 1), ''),
		       COALESCE((SELECT summary FROM src LIMIT 1), ''),
		       (SELECT COUNT(1) FROM dup),
		       (SELECT next_num FROM seq)
	`, commitID, author.ID, commitID).Scan(&baseGen, &mode, &payloadJSON, &payloadHash, &summary, &openDup, &nextNum)
	if err != nil {
		return nil, httpx.Internal("check create pr guards", err)
	}
	if mode == "" || payloadJSON == "" {
		return nil, httpx.NotFound("commit_not_found", fmt.Sprintf("private commit %q not found", commitID))
	}
	if openDup > 0 {
		return nil, httpx.Conflict("pr_already_open", "an open pull request already exists for this commit", nil)
	}

	if _, err := tx.ExecContext(ctx, `
		INSERT INTO spec_prs (
			id, number, title, description, commit_id, author_id, author_name,
			base_generation, mode, payload_json, payload_hash, summary, status,
			created_at, updated_at
		) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, 'open', ?, ?)
	`, prID, nextNum, title, desc, commitID, author.ID, author.Name,
		baseGen, mode, payloadJSON, payloadHash, summary, now, now); err != nil {
		return nil, httpx.Internal("insert pull request", err)
	}
	if err := tx.Commit(); err != nil {
		return nil, httpx.Internal("commit create pr", err)
	}

	return &PullRequest{
		ID:             prID,
		Number:         nextNum,
		Title:          title,
		Description:    desc,
		CommitID:       commitID,
		AuthorID:       author.ID,
		AuthorName:     author.Name,
		BaseGeneration: baseGen,
		Mode:           mode,
		Payload:        json.RawMessage(payloadJSON),
		PayloadHash:    payloadHash,
		Summary:        summary,
		Status:         "open",
		CreatedAt:      now,
		UpdatedAt:      now,
	}, nil
}

func (r *Repository) AddComment(ctx context.Context, prID string, author Actor, body string) (*PRComment, error) {
	now := db.NowUTC()
	tx, err := r.pools.Writer.BeginTx(ctx, nil)
	if err != nil {
		return nil, httpx.Internal("begin add comment tx", err)
	}
	defer tx.Rollback()

	var exists int
	if err := tx.QueryRowContext(ctx, `SELECT COUNT(1) FROM spec_prs WHERE id = ?`, prID).Scan(&exists); err != nil {
		return nil, httpx.Internal("check pr exists", err)
	}
	if exists == 0 {
		return nil, httpx.NotFound("pr_not_found", fmt.Sprintf("pull request %q not found", prID))
	}

	var cm PRComment
	if err := tx.QueryRowContext(ctx, `
		INSERT INTO spec_pr_comments (pr_id, author_id, author_name, body, created_at)
		VALUES (?, ?, ?, ?, ?)
		RETURNING id, pr_id, author_id, author_name, body, created_at
	`, prID, author.ID, author.Name, body, now).Scan(
		&cm.ID, &cm.PRID, &cm.AuthorID, &cm.AuthorName, &cm.Body, &cm.CreatedAt,
	); err != nil {
		return nil, httpx.Internal("insert pr comment", err)
	}
	if err := tx.Commit(); err != nil {
		return nil, httpx.Internal("commit add comment", err)
	}
	return &cm, nil
}

func (r *Repository) ClosePR(ctx context.Context, prID string, actor Actor, note string) (*PullRequest, error) {
	now := db.NowUTC()
	tx, err := r.pools.Writer.BeginTx(ctx, nil)
	if err != nil {
		return nil, httpx.Internal("begin close pr tx", err)
	}
	defer tx.Rollback()

	var exists int
	var status, authorID string
	if err := tx.QueryRowContext(ctx, `
		WITH target AS (SELECT status, author_id FROM spec_prs WHERE id = ?)
		SELECT (SELECT COUNT(1) FROM target),
		       COALESCE((SELECT status FROM target LIMIT 1), ''),
		       COALESCE((SELECT author_id FROM target LIMIT 1), '')
	`, prID).Scan(&exists, &status, &authorID); err != nil {
		return nil, httpx.Internal("check close pr guards", err)
	}
	if exists == 0 {
		return nil, httpx.NotFound("pr_not_found", fmt.Sprintf("pull request %q not found", prID))
	}
	if !actor.CanApply && !(actor.CanWrite && actor.ID == authorID) {
		return nil, httpx.Forbidden("permission_denied", "only reviewers with spec:apply or the PR author can close this pull request")
	}
	if status != "open" {
		return nil, httpx.Conflict("pr_not_open", fmt.Sprintf("pull request is already %q", status), nil)
	}

	if _, err := tx.ExecContext(ctx, `
		UPDATE spec_prs
		SET status = 'closed', reviewer_id = ?, reviewer_name = ?, review_note = ?, updated_at = ?
		WHERE id = ?
	`, actor.ID, actor.Name, note, now, prID); err != nil {
		return nil, httpx.Internal("close pull request", err)
	}
	if err := tx.Commit(); err != nil {
		return nil, httpx.Internal("commit close pr", err)
	}

	pr, _, err := r.GetPR(ctx, prID)
	return pr, err
}

func (r *Repository) UpdatePRCommit(ctx context.Context, prID string, author Actor, commitID string) (*PullRequest, error) {
	now := db.NowUTC()
	tx, err := r.pools.Writer.BeginTx(ctx, nil)
	if err != nil {
		return nil, httpx.Internal("begin update pr commit tx", err)
	}
	defer tx.Rollback()

	var (
		prExists    int
		prStatus    string
		prAuthorID  string
		baseGen     uint64
		mode        string
		payloadJSON string
		payloadHash string
		summary     string
	)
	if err := tx.QueryRowContext(ctx, `
		WITH pr AS (SELECT status, author_id FROM spec_prs WHERE id = ?),
		     cmt AS (SELECT base_generation, mode, payload_json, payload_hash, summary FROM spec_commits WHERE id = ? AND author_id = ?)
		SELECT (SELECT COUNT(1) FROM pr),
		       COALESCE((SELECT status FROM pr LIMIT 1), ''),
		       COALESCE((SELECT author_id FROM pr LIMIT 1), ''),
		       COALESCE((SELECT base_generation FROM cmt LIMIT 1), 0),
		       COALESCE((SELECT mode FROM cmt LIMIT 1), ''),
		       COALESCE((SELECT payload_json FROM cmt LIMIT 1), ''),
		       COALESCE((SELECT payload_hash FROM cmt LIMIT 1), ''),
		       COALESCE((SELECT summary FROM cmt LIMIT 1), '')
	`, prID, commitID, author.ID).Scan(&prExists, &prStatus, &prAuthorID, &baseGen, &mode, &payloadJSON, &payloadHash, &summary); err != nil {
		return nil, httpx.Internal("check update pr commit guards", err)
	}
	if prExists == 0 {
		return nil, httpx.NotFound("pr_not_found", fmt.Sprintf("pull request %q not found", prID))
	}
	if prAuthorID != author.ID {
		return nil, httpx.Forbidden("permission_denied", "only the PR author can push a new commit to this pull request")
	}
	if prStatus != "open" {
		return nil, httpx.Conflict("pr_not_open", fmt.Sprintf("pull request is already %q", prStatus), nil)
	}
	if mode == "" || payloadJSON == "" {
		return nil, httpx.NotFound("commit_not_found", fmt.Sprintf("private commit %q not found", commitID))
	}

	if _, err := tx.ExecContext(ctx, `
		UPDATE spec_prs
		SET commit_id = ?, base_generation = ?, mode = ?, payload_json = ?,
		    payload_hash = ?, summary = ?, updated_at = ?
		WHERE id = ?
	`, commitID, baseGen, mode, payloadJSON, payloadHash, summary, now, prID); err != nil {
		return nil, httpx.Internal("update pr commit", err)
	}
	if err := tx.Commit(); err != nil {
		return nil, httpx.Internal("commit update pr commit", err)
	}
	pr, _, err := r.GetPR(ctx, prID)
	return pr, err
}

func (r *Repository) MarkPRMerged(ctx context.Context, prID string, reviewer Actor, note string, appliedGen uint64, appliedDiffJSON string) (*PullRequest, error) {
	now := db.NowUTC()
	res, err := r.pools.Writer.ExecContext(ctx, `
		UPDATE spec_prs
		SET status = 'merged', reviewer_id = ?, reviewer_name = ?, review_note = ?,
		    applied_generation = ?, applied_diff_json = ?, updated_at = ?, merged_at = ?
		WHERE id = ? AND status = 'open'
	`, reviewer.ID, reviewer.Name, note, appliedGen, appliedDiffJSON, now, now, prID)
	if err != nil {
		return nil, httpx.Internal("mark pr merged", err)
	}
	n, _ := res.RowsAffected()
	if n == 0 {
		return nil, httpx.Conflict("pr_not_open", "pull request is no longer open", nil)
	}
	pr, _, err := r.GetPR(ctx, prID)
	return pr, err
}

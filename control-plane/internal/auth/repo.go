package auth

import (
	"context"
	"database/sql"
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

func (r *Repository) BootstrapAdmin(ctx context.Context, id, username, passHash string) (*userRecord, error) {
	tx, err := r.pools.Writer.BeginTx(ctx, nil)
	if err != nil {
		return nil, httpx.Internal("begin bootstrap tx", err)
	}
	defer tx.Rollback()

	var userCount int
	if err := tx.QueryRowContext(ctx, `
		WITH existing AS (SELECT 1 FROM auth_users)
		SELECT COUNT(1) FROM existing
	`).Scan(&userCount); err != nil {
		return nil, httpx.Internal("check auth_users count", err)
	}
	if userCount > 0 {
		return nil, httpx.Conflict("already_bootstrapped", "control plane admin user is already bootstrapped", nil)
	}

	now := db.NowUTC()
	var rec userRecord
	var dis int
	if err := tx.QueryRowContext(ctx, `
		INSERT INTO auth_users (id, username, password_hash, role, disabled, created_at, updated_at)
		VALUES (?, ?, ?, 'admin', 0, ?, ?)
		RETURNING id, username, password_hash, role, disabled, created_at, updated_at
	`, id, username, passHash, now, now).Scan(
		&rec.ID, &rec.Username, &rec.PasswordHash, &rec.Role, &dis, &rec.CreatedAt, &rec.UpdatedAt,
	); err != nil {
		return nil, httpx.Internal("insert bootstrap admin", err)
	}
	rec.Disabled = dis == 1

	if err := tx.Commit(); err != nil {
		return nil, httpx.Internal("commit bootstrap admin", err)
	}
	return &rec, nil
}

func (r *Repository) GetUserByUsername(ctx context.Context, username string) (*userRecord, error) {
	row := r.pools.Reader.QueryRowContext(ctx, `
		WITH target AS (
			SELECT id, username, password_hash, role, disabled, created_at, updated_at
			FROM auth_users
			WHERE username = ?
		)
		SELECT id, username, password_hash, role, disabled, created_at, updated_at
		FROM target
	`, username)
	var rec userRecord
	var dis int
	err := row.Scan(&rec.ID, &rec.Username, &rec.PasswordHash, &rec.Role, &dis, &rec.CreatedAt, &rec.UpdatedAt)
	if errors.Is(err, sql.ErrNoRows) {
		return nil, nil
	}
	if err != nil {
		return nil, httpx.Internal("get user by username", err)
	}
	rec.Disabled = dis == 1
	return &rec, nil
}

func (r *Repository) GetUserByID(ctx context.Context, id string) (*userRecord, error) {
	row := r.pools.Reader.QueryRowContext(ctx, `
		WITH target AS (
			SELECT id, username, password_hash, role, disabled, created_at, updated_at
			FROM auth_users
			WHERE id = ?
		)
		SELECT id, username, password_hash, role, disabled, created_at, updated_at
		FROM target
	`, id)
	var rec userRecord
	var dis int
	err := row.Scan(&rec.ID, &rec.Username, &rec.PasswordHash, &rec.Role, &dis, &rec.CreatedAt, &rec.UpdatedAt)
	if errors.Is(err, sql.ErrNoRows) {
		return nil, httpx.NotFound("user_not_found", fmt.Sprintf("user %q not found", id))
	}
	if err != nil {
		return nil, httpx.Internal("get user by id", err)
	}
	rec.Disabled = dis == 1
	return &rec, nil
}

func (r *Repository) CreateSession(ctx context.Context, sessionID, userID, tokenHash, expiresAt string) error {
	now := db.NowUTC()
	tx, err := r.pools.Writer.BeginTx(ctx, nil)
	if err != nil {
		return httpx.Internal("begin create session tx", err)
	}
	defer tx.Rollback()

	if _, err := tx.ExecContext(ctx, `
		INSERT INTO auth_sessions (id, user_id, token_hash, expires_at, revoked_at, created_at)
		VALUES (?, ?, ?, ?, '', ?)
	`, sessionID, userID, tokenHash, expiresAt, now); err != nil {
		return httpx.Internal("insert session", err)
	}

	if _, err := tx.ExecContext(ctx, `
		WITH stale AS (
			SELECT id FROM auth_sessions
			WHERE user_id = ? AND (revoked_at <> '' OR expires_at <= ?)
		)
		DELETE FROM auth_sessions WHERE id IN (SELECT id FROM stale)
	`, userID, now); err != nil {
		return httpx.Internal("prune stale sessions", err)
	}

	if err := tx.Commit(); err != nil {
		return httpx.Internal("commit create session", err)
	}
	return nil
}

func (r *Repository) ResolveSession(ctx context.Context, tokenHash string) (*Principal, error) {
	now := db.NowUTC()
	var p Principal
	err := r.pools.Reader.QueryRowContext(ctx, `
		WITH active_session AS (
			SELECT s.id AS session_id, u.id AS user_id, u.username, u.role
			FROM auth_sessions s
			JOIN auth_users u ON u.id = s.user_id
			WHERE s.token_hash = ?
			  AND s.revoked_at = ''
			  AND s.expires_at > ?
			  AND u.disabled = 0
		)
		SELECT session_id, user_id, username, role
		FROM active_session
	`, tokenHash, now).Scan(&p.SessionID, &p.ID, &p.Username, &p.Scope)
	if errors.Is(err, sql.ErrNoRows) {
		return nil, nil
	}
	if err != nil {
		return nil, httpx.Internal("resolve session", err)
	}
	p.Type = "session"
	return &p, nil
}

func (r *Repository) RevokeSession(ctx context.Context, sessionID string) error {
	now := db.NowUTC()
	if _, err := r.pools.Writer.ExecContext(ctx, `
		UPDATE auth_sessions
		SET revoked_at = ?
		WHERE id = ? AND revoked_at = ''
	`, now, sessionID); err != nil {
		return httpx.Internal("revoke session", err)
	}
	return nil
}

func (r *Repository) ChangePasswordAndRevokeOtherSessions(ctx context.Context, userID, newHash, keepSessionID string) error {
	now := db.NowUTC()
	tx, err := r.pools.Writer.BeginTx(ctx, nil)
	if err != nil {
		return httpx.Internal("begin change password tx", err)
	}
	defer tx.Rollback()

	res, err := tx.ExecContext(ctx, `
		UPDATE auth_users
		SET password_hash = ?, updated_at = ?
		WHERE id = ? AND disabled = 0
	`, newHash, now, userID)
	if err != nil {
		return httpx.Internal("update password", err)
	}
	n, _ := res.RowsAffected()
	if n == 0 {
		return httpx.NotFound("user_not_found", "user not found")
	}

	if _, err := tx.ExecContext(ctx, `
		WITH victims AS (
			SELECT id FROM auth_sessions
			WHERE user_id = ? AND id <> ? AND revoked_at = ''
		)
		UPDATE auth_sessions
		SET revoked_at = ?
		WHERE id IN (SELECT id FROM victims)
	`, userID, keepSessionID, now); err != nil {
		return httpx.Internal("revoke sessions on password change", err)
	}

	if err := tx.Commit(); err != nil {
		return httpx.Internal("commit change password", err)
	}
	return nil
}

func (r *Repository) CreateToken(ctx context.Context, id, name, scope, prefix, tokenHash, expiresAt string) (*APIToken, error) {
	now := db.NowUTC()
	var tok APIToken
	err := r.pools.Writer.QueryRowContext(ctx, `
		INSERT INTO auth_tokens (
			id, name, scope, token_prefix, token_hash, expires_at, revoked_at, last_used_at, created_at
		) VALUES (?, ?, ?, ?, ?, ?, '', '', ?)
		RETURNING id, name, scope, token_prefix, expires_at, revoked_at, last_used_at, created_at
	`, id, name, scope, prefix, tokenHash, expiresAt, now).Scan(
		&tok.ID, &tok.Name, &tok.Scope, &tok.TokenPrefix,
		&tok.ExpiresAt, &tok.RevokedAt, &tok.LastUsedAt, &tok.CreatedAt,
	)
	if err != nil {
		return nil, httpx.Internal("insert api token", err)
	}
	return &tok, nil
}

func (r *Repository) ListTokens(ctx context.Context) ([]APIToken, error) {
	rows, err := r.pools.Reader.QueryContext(ctx, `
		WITH ordered AS (
			SELECT id, name, scope, token_prefix, expires_at, revoked_at, last_used_at, created_at
			FROM auth_tokens
			ORDER BY created_at DESC, id ASC
		)
		SELECT id, name, scope, token_prefix, expires_at, revoked_at, last_used_at, created_at
		FROM ordered
	`)
	if err != nil {
		return nil, httpx.Internal("list api tokens", err)
	}
	defer rows.Close()

	out := make([]APIToken, 0)
	for rows.Next() {
		var tok APIToken
		if err := rows.Scan(
			&tok.ID, &tok.Name, &tok.Scope, &tok.TokenPrefix,
			&tok.ExpiresAt, &tok.RevokedAt, &tok.LastUsedAt, &tok.CreatedAt,
		); err != nil {
			return nil, httpx.Internal("scan api token", err)
		}
		out = append(out, tok)
	}
	return out, rows.Err()
}

func (r *Repository) ResolveToken(ctx context.Context, tokenHash string) (*Principal, error) {
	now := db.NowUTC()
	var p Principal
	err := r.pools.Reader.QueryRowContext(ctx, `
		WITH active_token AS (
			SELECT id, name, scope
			FROM auth_tokens
			WHERE token_hash = ?
			  AND revoked_at = ''
			  AND (expires_at = '' OR expires_at > ?)
		)
		SELECT id, name, scope
		FROM active_token
	`, tokenHash, now).Scan(&p.ID, &p.Name, &p.Scope)
	if errors.Is(err, sql.ErrNoRows) {
		return nil, nil
	}
	if err != nil {
		return nil, httpx.Internal("resolve api token", err)
	}
	p.Type = "api_token"
	return &p, nil
}

func (r *Repository) RevokeToken(ctx context.Context, id string) error {
	now := db.NowUTC()
	tx, err := r.pools.Writer.BeginTx(ctx, nil)
	if err != nil {
		return httpx.Internal("begin revoke token tx", err)
	}
	defer tx.Rollback()

	var exists int
	if err := tx.QueryRowContext(ctx, `
		WITH target AS (SELECT id FROM auth_tokens WHERE id = ?)
		SELECT COUNT(1) FROM target
	`, id).Scan(&exists); err != nil {
		return httpx.Internal("check token exists", err)
	}
	if exists == 0 {
		return httpx.NotFound("token_not_found", fmt.Sprintf("token %q not found", id))
	}

	if _, err := tx.ExecContext(ctx, `
		UPDATE auth_tokens
		SET revoked_at = ?
		WHERE id = ? AND revoked_at = ''
	`, now, id); err != nil {
		return httpx.Internal("revoke token", err)
	}
	if err := tx.Commit(); err != nil {
		return httpx.Internal("commit revoke token", err)
	}
	return nil
}

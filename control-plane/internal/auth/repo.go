package auth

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

func (r *Repository) SeedDefaultAdmin(ctx context.Context, id, username, passHash string, mustChange bool) (bool, error) {
	tx, err := r.pools.Writer.BeginTx(ctx, nil)
	if err != nil {
		return false, httpx.Internal("begin seed tx", err)
	}
	defer tx.Rollback()

	var userCount int
	if err := tx.QueryRowContext(ctx, `
		WITH existing AS (SELECT 1 FROM auth_users)
		SELECT COUNT(1) FROM existing
	`).Scan(&userCount); err != nil {
		return false, httpx.Internal("check auth_users count", err)
	}
	if userCount > 0 {
		return false, nil
	}

	now := db.NowUTC()
	mc := 0
	if mustChange {
		mc = 1
	}
	if _, err := tx.ExecContext(ctx, `
		INSERT INTO auth_users (id, username, password_hash, role, disabled, must_change_password, created_at, updated_at)
		VALUES (?, ?, ?, 'admin', 0, ?, ?, ?)
	`, id, username, passHash, mc, now, now); err != nil {
		return false, httpx.Internal("insert default admin", err)
	}

	if err := tx.Commit(); err != nil {
		return false, httpx.Internal("commit default admin", err)
	}
	return true, nil
}

func (r *Repository) GetUserByUsername(ctx context.Context, username string) (*userRecord, error) {
	row := r.pools.Reader.QueryRowContext(ctx, `
		WITH target AS (
			SELECT id, username, password_hash, role, disabled, must_change_password, created_at, updated_at
			FROM auth_users
			WHERE username = ?
		)
		SELECT id, username, password_hash, role, disabled, must_change_password, created_at, updated_at
		FROM target
	`, username)
	var rec userRecord
	var dis, mc int
	err := row.Scan(&rec.ID, &rec.Username, &rec.PasswordHash, &rec.Role, &dis, &mc, &rec.CreatedAt, &rec.UpdatedAt)
	if errors.Is(err, sql.ErrNoRows) {
		return nil, nil
	}
	if err != nil {
		return nil, httpx.Internal("get user by username", err)
	}
	rec.Disabled = dis == 1
	rec.MustChangePassword = mc == 1
	return &rec, nil
}

func (r *Repository) GetUserByID(ctx context.Context, id string) (*userRecord, error) {
	row := r.pools.Reader.QueryRowContext(ctx, `
		WITH target AS (
			SELECT id, username, password_hash, role, disabled, must_change_password, created_at, updated_at
			FROM auth_users
			WHERE id = ?
		)
		SELECT id, username, password_hash, role, disabled, must_change_password, created_at, updated_at
		FROM target
	`, id)
	var rec userRecord
	var dis, mc int
	err := row.Scan(&rec.ID, &rec.Username, &rec.PasswordHash, &rec.Role, &dis, &mc, &rec.CreatedAt, &rec.UpdatedAt)
	if errors.Is(err, sql.ErrNoRows) {
		return nil, httpx.NotFound("user_not_found", fmt.Sprintf("user %q not found", id))
	}
	if err != nil {
		return nil, httpx.Internal("get user by id", err)
	}
	rec.Disabled = dis == 1
	rec.MustChangePassword = mc == 1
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
	var mc int
	var permsJSON string
	err := r.pools.Reader.QueryRowContext(ctx, `
		WITH active_session AS (
			SELECT s.id AS session_id, u.id AS user_id, u.username, u.role,
			       u.must_change_password, COALESCE(r.permissions_json, '[]') AS permissions_json
			FROM auth_sessions s
			JOIN auth_users u ON u.id = s.user_id
			LEFT JOIN auth_roles r ON r.id = u.role
			WHERE s.token_hash = ?
			  AND s.revoked_at = ''
			  AND s.expires_at > ?
			  AND u.disabled = 0
		)
		SELECT session_id, user_id, username, role, must_change_password, permissions_json
		FROM active_session
	`, tokenHash, now).Scan(&p.SessionID, &p.ID, &p.Username, &p.Role, &mc, &permsJSON)
	if errors.Is(err, sql.ErrNoRows) {
		return nil, nil
	}
	if err != nil {
		return nil, httpx.Internal("resolve session", err)
	}
	p.Type = "session"
	p.Scope = ScopeAdmin
	p.MustChangePassword = mc == 1
	_ = json.Unmarshal([]byte(permsJSON), &p.Permissions)
	if p.Permissions == nil {
		p.Permissions = []string{}
	}
	return &p, nil
}

func (r *Repository) GetRolePermissions(ctx context.Context, roleID string) ([]string, error) {
	var permsJSON string
	err := r.pools.Reader.QueryRowContext(ctx, `SELECT permissions_json FROM auth_roles WHERE id = ?`, roleID).Scan(&permsJSON)
	if errors.Is(err, sql.ErrNoRows) {
		return []string{}, nil
	}
	if err != nil {
		return nil, httpx.Internal("get role permissions", err)
	}
	var perms []string
	_ = json.Unmarshal([]byte(permsJSON), &perms)
	if perms == nil {
		perms = []string{}
	}
	return perms, nil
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
		SET password_hash = ?, must_change_password = 0, updated_at = ?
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
	p.Role = p.Scope
	if p.Scope == ScopeAdmin {
		p.Permissions = []string{"*"}
	} else {
		p.Permissions = []string{p.Scope}
	}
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

func (r *Repository) ListUsers(ctx context.Context) ([]User, error) {
	rows, err := r.pools.Reader.QueryContext(ctx, `
		WITH ordered AS (
			SELECT u.id, u.username, u.role, COALESCE(r.name, u.role) AS role_name,
			       u.disabled, u.must_change_password, u.created_at, u.updated_at
			FROM auth_users u
			LEFT JOIN auth_roles r ON r.id = u.role
			ORDER BY u.created_at ASC, u.username ASC
		)
		SELECT id, username, role, role_name, disabled, must_change_password, created_at, updated_at
		FROM ordered
	`)
	if err != nil {
		return nil, httpx.Internal("list users", err)
	}
	defer rows.Close()

	out := make([]User, 0)
	for rows.Next() {
		var u User
		var dis, mc int
		if err := rows.Scan(&u.ID, &u.Username, &u.Role, &u.RoleName, &dis, &mc, &u.CreatedAt, &u.UpdatedAt); err != nil {
			return nil, httpx.Internal("scan user", err)
		}
		u.Disabled = dis == 1
		u.MustChangePassword = mc == 1
		out = append(out, u)
	}
	return out, rows.Err()
}

func (r *Repository) CreateUser(ctx context.Context, id, username, passHash, roleID string, mustChange bool) (*User, error) {
	now := db.NowUTC()
	tx, err := r.pools.Writer.BeginTx(ctx, nil)
	if err != nil {
		return nil, httpx.Internal("begin create user tx", err)
	}
	defer tx.Rollback()

	var dupUser, roleExists int
	var roleName string
	if err := tx.QueryRowContext(ctx, `
		WITH dup AS (SELECT 1 FROM auth_users WHERE username = ?),
		     rl  AS (SELECT name FROM auth_roles WHERE id = ?)
		SELECT (SELECT COUNT(1) FROM dup),
		       (SELECT COUNT(1) FROM rl),
		       COALESCE((SELECT name FROM rl LIMIT 1), '')
	`, username, roleID).Scan(&dupUser, &roleExists, &roleName); err != nil {
		return nil, httpx.Internal("check create user guards", err)
	}
	if dupUser > 0 {
		return nil, httpx.Conflict("username_exists", fmt.Sprintf("username %q already exists", username), nil)
	}
	if roleExists == 0 {
		return nil, httpx.Validation("unknown_role", fmt.Sprintf("role %q does not exist", roleID))
	}

	mc := 0
	if mustChange {
		mc = 1
	}
	if _, err := tx.ExecContext(ctx, `
		INSERT INTO auth_users (id, username, password_hash, role, disabled, must_change_password, created_at, updated_at)
		VALUES (?, ?, ?, ?, 0, ?, ?, ?)
	`, id, username, passHash, roleID, mc, now, now); err != nil {
		return nil, httpx.Internal("insert user", err)
	}
	if err := tx.Commit(); err != nil {
		return nil, httpx.Internal("commit create user", err)
	}
	return &User{
		ID:                 id,
		Username:           username,
		Role:               roleID,
		RoleName:           roleName,
		Disabled:           false,
		MustChangePassword: mustChange,
		CreatedAt:          now,
		UpdatedAt:          now,
	}, nil
}

func (r *Repository) UpdateUser(ctx context.Context, actorID, userID, roleID string, disabled bool) (*User, error) {
	if actorID == userID && (disabled || roleID != "admin") {
		return nil, httpx.Validation("cannot_modify_self", "cannot disable or change your own admin role")
	}
	now := db.NowUTC()
	tx, err := r.pools.Writer.BeginTx(ctx, nil)
	if err != nil {
		return nil, httpx.Internal("begin update user tx", err)
	}
	defer tx.Rollback()

	var exists, roleExists, otherAdmins int
	var curRole, roleName string
	if err := tx.QueryRowContext(ctx, `
		WITH target AS (SELECT role FROM auth_users WHERE id = ?),
		     rl     AS (SELECT name FROM auth_roles WHERE id = ?),
		     admins AS (SELECT id FROM auth_users WHERE role = 'admin' AND disabled = 0 AND id <> ?)
		SELECT (SELECT COUNT(1) FROM target),
		       COALESCE((SELECT role FROM target LIMIT 1), ''),
		       (SELECT COUNT(1) FROM rl),
		       COALESCE((SELECT name FROM rl LIMIT 1), ''),
		       (SELECT COUNT(1) FROM admins)
	`, userID, roleID, userID).Scan(&exists, &curRole, &roleExists, &roleName, &otherAdmins); err != nil {
		return nil, httpx.Internal("check update user guards", err)
	}
	if exists == 0 {
		return nil, httpx.NotFound("user_not_found", fmt.Sprintf("user %q not found", userID))
	}
	if roleExists == 0 {
		return nil, httpx.Validation("unknown_role", fmt.Sprintf("role %q does not exist", roleID))
	}
	if curRole == "admin" && (disabled || roleID != "admin") && otherAdmins == 0 {
		return nil, httpx.Conflict("last_admin", "cannot disable or demote the last active administrator", nil)
	}

	disInt := 0
	if disabled {
		disInt = 1
	}
	var u User
	var disOut, mcOut int
	if err := tx.QueryRowContext(ctx, `
		UPDATE auth_users
		SET role = ?, disabled = ?, updated_at = ?
		WHERE id = ?
		RETURNING id, username, role, disabled, must_change_password, created_at, updated_at
	`, roleID, disInt, now, userID).Scan(
		&u.ID, &u.Username, &u.Role, &disOut, &mcOut, &u.CreatedAt, &u.UpdatedAt,
	); err != nil {
		return nil, httpx.Internal("update user", err)
	}
	if disabled {
		if _, err := tx.ExecContext(ctx, `
			UPDATE auth_sessions SET revoked_at = ? WHERE user_id = ? AND revoked_at = ''
		`, now, userID); err != nil {
			return nil, httpx.Internal("revoke disabled user sessions", err)
		}
	}
	if err := tx.Commit(); err != nil {
		return nil, httpx.Internal("commit update user", err)
	}
	u.RoleName = roleName
	u.Disabled = disOut == 1
	u.MustChangePassword = mcOut == 1
	return &u, nil
}

func (r *Repository) ResetUserPassword(ctx context.Context, userID, newHash string, mustChange bool) error {
	now := db.NowUTC()
	tx, err := r.pools.Writer.BeginTx(ctx, nil)
	if err != nil {
		return httpx.Internal("begin reset password tx", err)
	}
	defer tx.Rollback()

	mc := 0
	if mustChange {
		mc = 1
	}
	res, err := tx.ExecContext(ctx, `
		UPDATE auth_users
		SET password_hash = ?, must_change_password = ?, updated_at = ?
		WHERE id = ?
	`, newHash, mc, now, userID)
	if err != nil {
		return httpx.Internal("reset user password", err)
	}
	n, _ := res.RowsAffected()
	if n == 0 {
		return httpx.NotFound("user_not_found", fmt.Sprintf("user %q not found", userID))
	}
	if _, err := tx.ExecContext(ctx, `
		UPDATE auth_sessions SET revoked_at = ? WHERE user_id = ? AND revoked_at = ''
	`, now, userID); err != nil {
		return httpx.Internal("revoke sessions on password reset", err)
	}
	if err := tx.Commit(); err != nil {
		return httpx.Internal("commit reset password", err)
	}
	return nil
}

func (r *Repository) DeleteUser(ctx context.Context, actorID, userID string) error {
	if actorID == userID {
		return httpx.Validation("cannot_delete_self", "cannot delete your own account")
	}
	tx, err := r.pools.Writer.BeginTx(ctx, nil)
	if err != nil {
		return httpx.Internal("begin delete user tx", err)
	}
	defer tx.Rollback()

	var exists, otherAdmins int
	var curRole string
	if err := tx.QueryRowContext(ctx, `
		WITH target AS (SELECT role FROM auth_users WHERE id = ?),
		     admins AS (SELECT id FROM auth_users WHERE role = 'admin' AND disabled = 0 AND id <> ?)
		SELECT (SELECT COUNT(1) FROM target),
		       COALESCE((SELECT role FROM target LIMIT 1), ''),
		       (SELECT COUNT(1) FROM admins)
	`, userID, userID).Scan(&exists, &curRole, &otherAdmins); err != nil {
		return httpx.Internal("check delete user guards", err)
	}
	if exists == 0 {
		return httpx.NotFound("user_not_found", fmt.Sprintf("user %q not found", userID))
	}
	if curRole == "admin" && otherAdmins == 0 {
		return httpx.Conflict("last_admin", "cannot delete the last active administrator", nil)
	}
	if _, err := tx.ExecContext(ctx, `DELETE FROM auth_users WHERE id = ?`, userID); err != nil {
		return httpx.Internal("delete user", err)
	}
	if err := tx.Commit(); err != nil {
		return httpx.Internal("commit delete user", err)
	}
	return nil
}

func (r *Repository) ListRoles(ctx context.Context) ([]Role, error) {
	rows, err := r.pools.Reader.QueryContext(ctx, `
		WITH counts AS (
			SELECT role, COUNT(1) AS cnt FROM auth_users GROUP BY role
		)
		SELECT r.id, r.name, r.description, r.permissions_json, r.builtin,
		       COALESCE(c.cnt, 0), r.created_at, r.updated_at
		FROM auth_roles r
		LEFT JOIN counts c ON c.role = r.id
		ORDER BY r.builtin DESC, r.id ASC
	`)
	if err != nil {
		return nil, httpx.Internal("list roles", err)
	}
	defer rows.Close()

	out := make([]Role, 0)
	for rows.Next() {
		var rl Role
		var permsJSON string
		var bi int
		if err := rows.Scan(&rl.ID, &rl.Name, &rl.Description, &permsJSON, &bi, &rl.UserCount, &rl.CreatedAt, &rl.UpdatedAt); err != nil {
			return nil, httpx.Internal("scan role", err)
		}
		rl.Builtin = bi == 1
		_ = json.Unmarshal([]byte(permsJSON), &rl.Permissions)
		if rl.Permissions == nil {
			rl.Permissions = []string{}
		}
		out = append(out, rl)
	}
	return out, rows.Err()
}

func (r *Repository) UpsertRole(ctx context.Context, id, name, desc string, perms []string, allowUpdate bool) (*Role, bool, error) {
	permsBytes, err := json.Marshal(perms)
	if err != nil {
		return nil, false, httpx.Internal("marshal role permissions", err)
	}
	now := db.NowUTC()
	tx, err := r.pools.Writer.BeginTx(ctx, nil)
	if err != nil {
		return nil, false, httpx.Internal("begin upsert role tx", err)
	}
	defer tx.Rollback()

	var exists, builtin, nameConflict int
	if err := tx.QueryRowContext(ctx, `
		WITH existing AS (SELECT builtin FROM auth_roles WHERE id = ?),
		     dup_name AS (SELECT 1 FROM auth_roles WHERE LOWER(name) = LOWER(?) AND id <> ?)
		SELECT (SELECT COUNT(1) FROM existing),
		       COALESCE((SELECT builtin FROM existing LIMIT 1), 0),
		       (SELECT COUNT(1) FROM dup_name)
	`, id, name, id).Scan(&exists, &builtin, &nameConflict); err != nil {
		return nil, false, httpx.Internal("check role guards", err)
	}
	if !allowUpdate && exists > 0 {
		return nil, false, httpx.Conflict("role_exists", fmt.Sprintf("role %q already exists", id), nil)
	}
	if builtin == 1 {
		return nil, false, httpx.Forbidden("builtin_role_immutable", fmt.Sprintf("built-in role %q cannot be modified", id))
	}
	if nameConflict > 0 {
		return nil, false, httpx.Conflict("role_name_exists", fmt.Sprintf("role name %q is already in use", name), nil)
	}

	var rl Role
	var permsOut string
	var bi int
	if err := tx.QueryRowContext(ctx, `
		INSERT INTO auth_roles (id, name, description, permissions_json, builtin, created_at, updated_at)
		VALUES (?, ?, ?, ?, 0, ?, ?)
		ON CONFLICT(id) DO UPDATE SET
			name             = excluded.name,
			description      = excluded.description,
			permissions_json = excluded.permissions_json,
			updated_at       = excluded.updated_at
		RETURNING id, name, description, permissions_json, builtin, created_at, updated_at
	`, id, name, desc, string(permsBytes), now, now).Scan(
		&rl.ID, &rl.Name, &rl.Description, &permsOut, &bi, &rl.CreatedAt, &rl.UpdatedAt,
	); err != nil {
		return nil, false, httpx.Internal("upsert role", err)
	}
	if err := tx.Commit(); err != nil {
		return nil, false, httpx.Internal("commit upsert role", err)
	}
	rl.Builtin = bi == 1
	_ = json.Unmarshal([]byte(permsOut), &rl.Permissions)
	return &rl, exists == 0, nil
}

func (r *Repository) DeleteRole(ctx context.Context, id string) error {
	tx, err := r.pools.Writer.BeginTx(ctx, nil)
	if err != nil {
		return httpx.Internal("begin delete role tx", err)
	}
	defer tx.Rollback()

	var exists, builtin, userCount int
	if err := tx.QueryRowContext(ctx, `
		WITH target AS (SELECT builtin FROM auth_roles WHERE id = ?),
		     users  AS (SELECT id FROM auth_users WHERE role = ?)
		SELECT (SELECT COUNT(1) FROM target),
		       COALESCE((SELECT builtin FROM target LIMIT 1), 0),
		       (SELECT COUNT(1) FROM users)
	`, id, id).Scan(&exists, &builtin, &userCount); err != nil {
		return httpx.Internal("check delete role guards", err)
	}
	if exists == 0 {
		return httpx.NotFound("role_not_found", fmt.Sprintf("role %q not found", id))
	}
	if builtin == 1 {
		return httpx.Forbidden("builtin_role_immutable", fmt.Sprintf("built-in role %q cannot be deleted", id))
	}
	if userCount > 0 {
		return httpx.Conflict("role_in_use", fmt.Sprintf("role %q is still assigned to %d user(s)", id, userCount), map[string]any{"user_count": userCount})
	}
	if _, err := tx.ExecContext(ctx, `DELETE FROM auth_roles WHERE id = ?`, id); err != nil {
		return httpx.Internal("delete role", err)
	}
	if err := tx.Commit(); err != nil {
		return httpx.Internal("commit delete role", err)
	}
	return nil
}

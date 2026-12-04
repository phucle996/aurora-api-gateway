package audit

import (
	"context"

	"github.com/phucle996/aurora-api-gateway/control-plane/internal/platform/db"
	"github.com/phucle996/aurora-api-gateway/control-plane/internal/platform/httpx"
)

const maxAuditRows = 2000

type Repository struct {
	pools *db.Pools
}

func NewRepository(pools *db.Pools) *Repository {
	return &Repository{pools: pools}
}

func (r *Repository) Record(ctx context.Context, e Entry) error {
	now := e.CreatedAt
	if now == "" {
		now = db.NowUTC()
	}
	tx, err := r.pools.Writer.BeginTx(ctx, nil)
	if err != nil {
		return httpx.Internal("begin audit tx", err)
	}
	defer tx.Rollback()

	if _, err := tx.ExecContext(ctx, `
		INSERT INTO audit_logs (
			actor_type, actor_id, actor_name, method, path,
			resource, resource_id, status, client_ip, request_id, created_at
		) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
	`, e.ActorType, e.ActorID, e.ActorName, e.Method, e.Path,
		e.Resource, e.ResourceID, e.Status, e.ClientIP, e.RequestID, now); err != nil {
		return httpx.Internal("insert audit log", err)
	}

	if _, err := tx.ExecContext(ctx, `
		WITH keep AS (
			SELECT id FROM audit_logs ORDER BY id DESC LIMIT ?
		)
		DELETE FROM audit_logs
		WHERE id < COALESCE((SELECT MIN(id) FROM keep), 0)
	`, maxAuditRows); err != nil {
		return httpx.Internal("prune audit logs", err)
	}

	if err := tx.Commit(); err != nil {
		return httpx.Internal("commit audit log", err)
	}
	return nil
}

func (r *Repository) List(ctx context.Context, f ListFilter) ([]Entry, int, error) {
	rows, err := r.pools.Reader.QueryContext(ctx, `
		WITH filtered AS (
			SELECT id, actor_type, actor_id, actor_name, method, path,
			       resource, resource_id, status, client_ip, request_id, created_at
			FROM audit_logs
			WHERE (? = '' OR resource = ?)
			  AND (? = '' OR actor_name = ? OR actor_id = ?)
		),
		counted AS (
			SELECT COUNT(1) AS total FROM filtered
		)
		SELECT f.id, f.actor_type, f.actor_id, f.actor_name, f.method, f.path,
		       f.resource, f.resource_id, f.status, f.client_ip, f.request_id, f.created_at,
		       c.total
		FROM filtered f
		CROSS JOIN counted c
		ORDER BY f.id DESC
		LIMIT ? OFFSET ?
	`, f.Resource, f.Resource, f.Actor, f.Actor, f.Actor, f.Limit, f.Offset)
	if err != nil {
		return nil, 0, httpx.Internal("list audit logs", err)
	}
	defer rows.Close()

	out := make([]Entry, 0)
	total := 0
	for rows.Next() {
		var e Entry
		if err := rows.Scan(
			&e.ID, &e.ActorType, &e.ActorID, &e.ActorName, &e.Method, &e.Path,
			&e.Resource, &e.ResourceID, &e.Status, &e.ClientIP, &e.RequestID, &e.CreatedAt,
			&total,
		); err != nil {
			return nil, 0, httpx.Internal("scan audit log", err)
		}
		out = append(out, e)
	}
	if err := rows.Err(); err != nil {
		return nil, 0, httpx.Internal("iterate audit logs", err)
	}
	if total == 0 && f.Offset > 0 {
		_ = r.pools.Reader.QueryRowContext(ctx, `
			SELECT COUNT(1) FROM audit_logs
			WHERE (? = '' OR resource = ?)
			  AND (? = '' OR actor_name = ? OR actor_id = ?)
		`, f.Resource, f.Resource, f.Actor, f.Actor, f.Actor).Scan(&total)
	}
	return out, total, nil
}

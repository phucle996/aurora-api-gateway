package notify

import (
	"context"
	"database/sql"
	"time"
)

type EventCommand struct {
	Recipient string `json:"recipient"`
	Actor     string `json:"actor"`
	Kind      string `json:"kind"`
	PostID    int64  `json:"post_id,omitempty"`
	Message   string `json:"message"`
}

type NotificationProjection struct {
	ID        int64  `json:"id"`
	Recipient string `json:"recipient"`
	Actor     string `json:"actor"`
	Kind      string `json:"kind"`
	PostID    int64  `json:"post_id,omitempty"`
	Message   string `json:"message"`
	Read      bool   `json:"read"`
	CreatedAt string `json:"created_at"`
}

type InboxProjection struct {
	User        string                   `json:"user"`
	UnreadCount int64                    `json:"unread_count"`
	Items       []NotificationProjection `json:"items"`
}

type Store struct {
	db *sql.DB
}

func NewStore(db *sql.DB) (*Store, error) {
	s := &Store{db: db}
	if err := s.migrate(); err != nil {
		return nil, err
	}
	return s, nil
}

func (s *Store) migrate() error {
	const ddl = `
CREATE TABLE IF NOT EXISTS notify.notifications (
	id         BIGSERIAL   PRIMARY KEY,
	recipient  TEXT        NOT NULL,
	actor      TEXT        NOT NULL,
	kind       TEXT        NOT NULL,
	post_id    BIGINT      NOT NULL DEFAULT 0,
	message    TEXT        NOT NULL,
	is_read    BOOLEAN     NOT NULL DEFAULT FALSE,
	created_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE INDEX IF NOT EXISTS idx_notify_recipient ON notify.notifications(recipient, id DESC);
`
	_, err := s.db.Exec(ddl)
	return err
}

func (s *Store) InsertEvent(ctx context.Context, cmd EventCommand) (NotificationProjection, error) {
	now := time.Now().UTC()
	var id int64
	err := s.db.QueryRowContext(ctx,
		`INSERT INTO notify.notifications (recipient, actor, kind, post_id, message, is_read, created_at)
		 VALUES ($1, $2, $3, $4, $5, FALSE, $6)
		 RETURNING id`,
		cmd.Recipient, cmd.Actor, cmd.Kind, cmd.PostID, cmd.Message, now,
	).Scan(&id)
	if err != nil {
		return NotificationProjection{}, err
	}
	return NotificationProjection{
		ID:        id,
		Recipient: cmd.Recipient,
		Actor:     cmd.Actor,
		Kind:      cmd.Kind,
		PostID:    cmd.PostID,
		Message:   cmd.Message,
		Read:      false,
		CreatedAt: now.Format(time.RFC3339),
	}, nil
}

func (s *Store) ListInbox(ctx context.Context, user string, limit int) (InboxProjection, error) {
	if limit <= 0 || limit > 50 {
		limit = 20
	}
	const q = `
WITH unread_cte AS (
	SELECT COUNT(1) AS cnt
	FROM notify.notifications
	WHERE recipient = $1 AND is_read = FALSE
),
recent AS (
	SELECT id, recipient, actor, kind, post_id, message, is_read, created_at
	FROM notify.notifications
	WHERE recipient = $1
	ORDER BY id DESC
	LIMIT $2
)
SELECT r.id, r.recipient, r.actor, r.kind, r.post_id, r.message, r.is_read, r.created_at, u.cnt
FROM recent r
CROSS JOIN unread_cte u
ORDER BY r.id DESC
`
	rows, err := s.db.QueryContext(ctx, q, user, limit)
	if err != nil {
		return InboxProjection{}, err
	}
	defer rows.Close()

	inbox := InboxProjection{
		User:  user,
		Items: make([]NotificationProjection, 0, limit),
	}
	for rows.Next() {
		var n NotificationProjection
		var created time.Time
		if err := rows.Scan(
			&n.ID, &n.Recipient, &n.Actor, &n.Kind, &n.PostID,
			&n.Message, &n.Read, &created, &inbox.UnreadCount,
		); err != nil {
			return InboxProjection{}, err
		}
		n.CreatedAt = created.UTC().Format(time.RFC3339)
		inbox.Items = append(inbox.Items, n)
	}
	return inbox, rows.Err()
}

func (s *Store) MarkAllRead(ctx context.Context, user string) (int64, error) {
	res, err := s.db.ExecContext(ctx,
		`UPDATE notify.notifications SET is_read = TRUE WHERE recipient = $1 AND is_read = FALSE`,
		user,
	)
	if err != nil {
		return 0, err
	}
	affected, _ := res.RowsAffected()
	return affected, nil
}

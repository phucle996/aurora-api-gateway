package feed

import (
	"context"
	"database/sql"
	"errors"
	"fmt"
	"strings"
	"time"
)

var (
	ErrPostNotFound = errors.New("post not found")
	ErrForbidden    = errors.New("not post author")
)

type FeedPostProjection struct {
	ID           int64  `json:"id"`
	Author       string `json:"author"`
	Title        string `json:"title"`
	Body         string `json:"body"`
	Tags         string `json:"tags"`
	LikeCount    int64  `json:"like_count"`
	CommentCount int64  `json:"comment_count"`
	CreatedAt    string `json:"created_at"`
}

type RankedSeedPost struct {
	Post      FeedPostProjection
	CreatedAt time.Time
}

type PostCommentProjection struct {
	ID        int64  `json:"id"`
	PostID    int64  `json:"post_id"`
	Author    string `json:"author"`
	Body      string `json:"body"`
	CreatedAt string `json:"created_at"`
}

type PostDetailProjection struct {
	ID           int64                   `json:"id"`
	Author       string                  `json:"author"`
	Title        string                  `json:"title"`
	Body         string                  `json:"body"`
	Tags         string                  `json:"tags"`
	LikeCount    int64                   `json:"like_count"`
	CommentCount int64                   `json:"comment_count"`
	CreatedAt    string                  `json:"created_at"`
	Comments     []PostCommentProjection `json:"comments"`
}

type LikeToggleProjection struct {
	PostID    int64  `json:"post_id"`
	Author    string `json:"post_author"`
	Liked     bool   `json:"liked"`
	LikeCount int64  `json:"like_count"`
}

type Store struct {
	db *sql.DB
}

func NewStore(db *sql.DB) (*Store, error) {
	s := &Store{db: db}
	if err := s.migrate(); err != nil {
		return nil, err
	}
	if err := s.seed(); err != nil {
		return nil, err
	}
	return s, nil
}

func (s *Store) migrate() error {
	const ddl = `
CREATE TABLE IF NOT EXISTS feed.posts (
	id         BIGSERIAL   PRIMARY KEY,
	author     TEXT        NOT NULL,
	title      TEXT        NOT NULL,
	body       TEXT        NOT NULL,
	tags       TEXT        NOT NULL DEFAULT '',
	created_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE TABLE IF NOT EXISTS feed.post_likes (
	post_id    BIGINT      NOT NULL REFERENCES feed.posts(id) ON DELETE CASCADE,
	username   TEXT        NOT NULL,
	created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
	PRIMARY KEY (post_id, username)
);

CREATE TABLE IF NOT EXISTS feed.comments (
	id         BIGSERIAL   PRIMARY KEY,
	post_id    BIGINT      NOT NULL REFERENCES feed.posts(id) ON DELETE CASCADE,
	author     TEXT        NOT NULL,
	body       TEXT        NOT NULL,
	created_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE INDEX IF NOT EXISTS idx_feed_posts_created ON feed.posts(id DESC);
CREATE INDEX IF NOT EXISTS idx_feed_posts_author  ON feed.posts(lower(author), id DESC);
CREATE INDEX IF NOT EXISTS idx_feed_comments_post ON feed.comments(post_id, id DESC);
`
	_, err := s.db.Exec(ddl)
	return err
}

func (s *Store) seed() error {
	var count int
	if err := s.db.QueryRow(`SELECT COUNT(1) FROM feed.posts`).Scan(&count); err != nil {
		return err
	}
	if count >= 120 {
		return nil
	}

	authors := []string{
		"alice", "bob", "carol", "dave", "eve", "frank", "grace", "heidi",
		"ivan", "judy", "karl", "laura", "mallory", "niaj", "olivia", "peggy",
		"quinn", "rupert", "sybil", "trent",
	}
	topics := []struct {
		title string
		tags  string
		body  string
	}{
		{"Morning pour-over ritual before the city wakes up", "coffee,mornings,lifestyle", "Dialed in a washed Ethiopian heirloom on a flat-bottom dripper today — jasmine aroma with a super clean bergamot finish. Nothing beats twenty quiet minutes before opening the laptop."},
		{"Why small, focused software feels so rare now", "design,software,craft", "Spent the weekend revisiting tools from ten years ago and was struck by how snappy they felt. Instant keyboard navigation, predictable menus, and zero modal popups asking for a rating."},
		{"Golden hour walk through the old lantern quarter", "photography,travel,street", "Brought only a 35mm prime lens and two rolls of 400-speed film. Rain cleared twenty minutes before sunset and turned every cobblestone alley into a mirror."},
		{"First sourdough loaf that actually got a proper ear", "baking,food,weekend", "After four dense pancakes I finally dropped hydration to 72% and extended cold fermentation to 16 hours. Crust crackled for ten minutes straight coming out of the Dutch oven."},
		{"Notes from finishing a 15km ridge trail in the mist", "running,outdoors,fitness", "Started in light drizzle at 5:30 AM and broke through the cloud line right at the summit. Legs are completely cooked, already planning the loop back next month."},
		{"Three books that completely changed how I think about cities", "books,urbanism,architecture", "Reading about mixed-use blocks, tree canopy cooling, and human-scale plazas makes you notice every curb and crosswalk differently on your daily commute."},
		{"Lessons from shipping our beta to the first 500 users", "startups,product,building", "Half the features we spent weeks polishing barely got clicked, while a tiny keyboard shortcut we added in an afternoon became everyone's favorite part of the app."},
		{"Late-night jazz records that sound better on rain-soaked evenings", "music,vinyl,chill", "Put on Bill Evans at the Village Vanguard while cooking dinner and forgot to check my phone for two hours. Drop your go-to rainy night album recommendations below."},
	}

	tx, err := s.db.Begin()
	if err != nil {
		return err
	}
	defer tx.Rollback()

	base := time.Now().UTC().Add(-120 * time.Hour)
	for i := 1; i <= 120; i++ {
		t := topics[(i-1)%len(topics)]
		author := authors[(i-1)%len(authors)]
		ts := base.Add(time.Duration(i) * time.Hour)
		title := t.title
		if i > len(topics) {
			title = fmt.Sprintf("%s — part %d", t.title, (i-1)/len(topics)+1)
		}
		if _, err := tx.Exec(
			`INSERT INTO feed.posts (id, author, title, body, tags, created_at)
			 VALUES ($1, $2, $3, $4, $5, $6)
			 ON CONFLICT (id) DO NOTHING`,
			i, author, title, t.body, t.tags, ts,
		); err != nil {
			return err
		}
		if i%2 == 0 {
			liker := authors[(i+3)%len(authors)]
			if _, err := tx.Exec(
				`INSERT INTO feed.post_likes (post_id, username, created_at) VALUES ($1, $2, $3) ON CONFLICT DO NOTHING`,
				i, liker, ts,
			); err != nil {
				return err
			}
		}
		if i%3 == 0 {
			commenter := authors[(i+5)%len(authors)]
			if _, err := tx.Exec(
				`INSERT INTO feed.comments (id, post_id, author, body, created_at) VALUES ($1, $2, $3, $4, $5) ON CONFLICT (id) DO NOTHING`,
				i, i, commenter, "Love this — totally resonates with what I noticed this week too!", ts,
			); err != nil {
				return err
			}
		}
	}
	if _, err := tx.Exec(`SELECT setval(pg_get_serial_sequence('feed.posts', 'id'), COALESCE((SELECT MAX(id) FROM feed.posts), 1))`); err != nil {
		return err
	}
	if _, err := tx.Exec(`SELECT setval(pg_get_serial_sequence('feed.comments', 'id'), COALESCE((SELECT MAX(id) FROM feed.comments), 1))`); err != nil {
		return err
	}
	return tx.Commit()
}

func (s *Store) ListFeed(ctx context.Context, limit, offset int, tag, author string) ([]FeedPostProjection, int64, error) {
	if limit <= 0 || limit > 50 {
		limit = 15
	}
	if offset < 0 {
		offset = 0
	}
	tagFilter := ""
	if strings.TrimSpace(tag) != "" {
		tagFilter = "%" + strings.ToLower(strings.TrimSpace(tag)) + "%"
	}
	authorFilter := strings.ToLower(strings.TrimSpace(author))

	const q = `
WITH filtered AS (
	SELECT id, author, title, body, tags, created_at
	FROM feed.posts
	WHERE ($1 = '' OR lower(tags) LIKE $1)
	  AND ($2 = '' OR lower(author) = $2)
),
total_cte AS (
	SELECT COUNT(1) AS total FROM filtered
),
page AS (
	SELECT id, author, title, body, tags, created_at
	FROM filtered
	ORDER BY id DESC
	LIMIT $3 OFFSET $4
)
SELECT p.id, p.author, p.title, p.body, p.tags,
       COALESCE((SELECT COUNT(1) FROM feed.post_likes l WHERE l.post_id = p.id), 0) AS like_count,
       COALESCE((SELECT COUNT(1) FROM feed.comments c WHERE c.post_id = p.id), 0) AS comment_count,
       p.created_at,
       t.total
FROM page p
CROSS JOIN total_cte t
ORDER BY p.id DESC
`
	rows, err := s.db.QueryContext(ctx, q, tagFilter, authorFilter, limit, offset)
	if err != nil {
		return nil, 0, err
	}
	defer rows.Close()

	out := make([]FeedPostProjection, 0, limit)
	var total int64
	for rows.Next() {
		var item FeedPostProjection
		var created time.Time
		if err := rows.Scan(
			&item.ID, &item.Author, &item.Title, &item.Body, &item.Tags,
			&item.LikeCount, &item.CommentCount, &created, &total,
		); err != nil {
			return nil, 0, err
		}
		item.CreatedAt = created.UTC().Format(time.RFC3339)
		out = append(out, item)
	}
	return out, total, rows.Err()
}

func (s *Store) ListRecentForRanking(ctx context.Context, limit int) ([]RankedSeedPost, error) {
	if limit <= 0 || limit > 1000 {
		limit = 500
	}
	const q = `
WITH recent AS (
	SELECT id, author, title, body, tags, created_at
	FROM feed.posts
	ORDER BY id DESC
	LIMIT $1
),
likes_agg AS (
	SELECT post_id, COUNT(1) AS cnt
	FROM feed.post_likes
	WHERE post_id IN (SELECT id FROM recent)
	GROUP BY post_id
),
comments_agg AS (
	SELECT post_id, COUNT(1) AS cnt
	FROM feed.comments
	WHERE post_id IN (SELECT id FROM recent)
	GROUP BY post_id
)
SELECT r.id, r.author, r.title, r.body, r.tags,
       COALESCE(l.cnt, 0), COALESCE(c.cnt, 0), r.created_at
FROM recent r
LEFT JOIN likes_agg l ON l.post_id = r.id
LEFT JOIN comments_agg c ON c.post_id = r.id
ORDER BY r.id DESC
`
	rows, err := s.db.QueryContext(ctx, q, limit)
	if err != nil {
		return nil, err
	}
	defer rows.Close()

	out := make([]RankedSeedPost, 0, limit)
	for rows.Next() {
		var p FeedPostProjection
		var created time.Time
		if err := rows.Scan(
			&p.ID, &p.Author, &p.Title, &p.Body, &p.Tags,
			&p.LikeCount, &p.CommentCount, &created,
		); err != nil {
			return nil, err
		}
		p.CreatedAt = created.UTC().Format(time.RFC3339)
		out = append(out, RankedSeedPost{Post: p, CreatedAt: created.UTC()})
	}
	return out, rows.Err()
}

func (s *Store) HydratePostsByIDs(ctx context.Context, ids []int64) (map[int64]FeedPostProjection, error) {
	if len(ids) == 0 {
		return map[int64]FeedPostProjection{}, nil
	}
	placeholders := make([]string, len(ids))
	args := make([]any, len(ids))
	for i, id := range ids {
		placeholders[i] = fmt.Sprintf("$%d", i+1)
		args[i] = id
	}
	q := fmt.Sprintf(`
WITH target AS (
	SELECT id, author, title, body, tags, created_at
	FROM feed.posts
	WHERE id IN (%s)
)
SELECT p.id, p.author, p.title, p.body, p.tags,
       COALESCE((SELECT COUNT(1) FROM feed.post_likes l WHERE l.post_id = p.id), 0),
       COALESCE((SELECT COUNT(1) FROM feed.comments c WHERE c.post_id = p.id), 0),
       p.created_at
FROM target p
`, strings.Join(placeholders, ","))

	rows, err := s.db.QueryContext(ctx, q, args...)
	if err != nil {
		return nil, err
	}
	defer rows.Close()

	res := make(map[int64]FeedPostProjection, len(ids))
	for rows.Next() {
		var item FeedPostProjection
		var created time.Time
		if err := rows.Scan(
			&item.ID, &item.Author, &item.Title, &item.Body, &item.Tags,
			&item.LikeCount, &item.CommentCount, &created,
		); err != nil {
			return nil, err
		}
		item.CreatedAt = created.UTC().Format(time.RFC3339)
		res[item.ID] = item
	}
	return res, rows.Err()
}

func (s *Store) GetPostDetail(ctx context.Context, postID int64) (PostDetailProjection, error) {
	const q = `
WITH target AS (
	SELECT id, author, title, body, tags, created_at
	FROM feed.posts
	WHERE id = $1
)
SELECT t.id, t.author, t.title, t.body, t.tags,
       COALESCE((SELECT COUNT(1) FROM feed.post_likes l WHERE l.post_id = t.id), 0),
       COALESCE((SELECT COUNT(1) FROM feed.comments c WHERE c.post_id = t.id), 0),
       t.created_at
FROM target t
`
	var p PostDetailProjection
	var created time.Time
	err := s.db.QueryRowContext(ctx, q, postID).Scan(
		&p.ID, &p.Author, &p.Title, &p.Body, &p.Tags,
		&p.LikeCount, &p.CommentCount, &created,
	)
	if errors.Is(err, sql.ErrNoRows) {
		return PostDetailProjection{}, ErrPostNotFound
	}
	if err != nil {
		return PostDetailProjection{}, err
	}
	p.CreatedAt = created.UTC().Format(time.RFC3339)

	rows, err := s.db.QueryContext(ctx,
		`SELECT id, post_id, author, body, created_at FROM feed.comments WHERE post_id = $1 ORDER BY id DESC LIMIT 25`,
		postID,
	)
	if err != nil {
		return PostDetailProjection{}, err
	}
	defer rows.Close()

	p.Comments = make([]PostCommentProjection, 0)
	for rows.Next() {
		var c PostCommentProjection
		var cTime time.Time
		if err := rows.Scan(&c.ID, &c.PostID, &c.Author, &c.Body, &cTime); err != nil {
			return PostDetailProjection{}, err
		}
		c.CreatedAt = cTime.UTC().Format(time.RFC3339)
		p.Comments = append(p.Comments, c)
	}
	return p, rows.Err()
}

func (s *Store) CreatePost(ctx context.Context, author, title, body, tags string) (FeedPostProjection, time.Time, error) {
	now := time.Now().UTC()
	var id int64
	err := s.db.QueryRowContext(ctx,
		`INSERT INTO feed.posts (author, title, body, tags, created_at) VALUES ($1, $2, $3, $4, $5) RETURNING id`,
		author, title, body, tags, now,
	).Scan(&id)
	if err != nil {
		return FeedPostProjection{}, time.Time{}, err
	}
	return FeedPostProjection{
		ID:        id,
		Author:    author,
		Title:     title,
		Body:      body,
		Tags:      tags,
		CreatedAt: now.Format(time.RFC3339),
	}, now, nil
}

func (s *Store) ToggleLike(ctx context.Context, postID int64, username string) (LikeToggleProjection, FeedPostProjection, time.Time, error) {
	tx, err := s.db.BeginTx(ctx, nil)
	if err != nil {
		return LikeToggleProjection{}, FeedPostProjection{}, time.Time{}, err
	}
	defer tx.Rollback()

	var post FeedPostProjection
	var created time.Time
	err = tx.QueryRowContext(ctx, `SELECT id, author, title, body, tags, created_at FROM feed.posts WHERE id = $1`, postID).Scan(
		&post.ID, &post.Author, &post.Title, &post.Body, &post.Tags, &created,
	)
	if errors.Is(err, sql.ErrNoRows) {
		return LikeToggleProjection{}, FeedPostProjection{}, time.Time{}, ErrPostNotFound
	}
	if err != nil {
		return LikeToggleProjection{}, FeedPostProjection{}, time.Time{}, err
	}

	var already bool
	if err := tx.QueryRowContext(ctx,
		`SELECT EXISTS(SELECT 1 FROM feed.post_likes WHERE post_id = $1 AND username = $2)`,
		postID, username,
	).Scan(&already); err != nil {
		return LikeToggleProjection{}, FeedPostProjection{}, time.Time{}, err
	}

	liked := false
	if already {
		if _, err := tx.ExecContext(ctx,
			`DELETE FROM feed.post_likes WHERE post_id = $1 AND username = $2`,
			postID, username,
		); err != nil {
			return LikeToggleProjection{}, FeedPostProjection{}, time.Time{}, err
		}
	} else {
		if _, err := tx.ExecContext(ctx,
			`INSERT INTO feed.post_likes (post_id, username, created_at) VALUES ($1, $2, NOW())`,
			postID, username,
		); err != nil {
			return LikeToggleProjection{}, FeedPostProjection{}, time.Time{}, err
		}
		liked = true
	}

	if err := tx.QueryRowContext(ctx, `SELECT COUNT(1) FROM feed.post_likes WHERE post_id = $1`, postID).Scan(&post.LikeCount); err != nil {
		return LikeToggleProjection{}, FeedPostProjection{}, time.Time{}, err
	}
	if err := tx.QueryRowContext(ctx, `SELECT COUNT(1) FROM feed.comments WHERE post_id = $1`, postID).Scan(&post.CommentCount); err != nil {
		return LikeToggleProjection{}, FeedPostProjection{}, time.Time{}, err
	}
	if err := tx.Commit(); err != nil {
		return LikeToggleProjection{}, FeedPostProjection{}, time.Time{}, err
	}
	post.CreatedAt = created.UTC().Format(time.RFC3339)
	return LikeToggleProjection{
		PostID:    postID,
		Author:    post.Author,
		Liked:     liked,
		LikeCount: post.LikeCount,
	}, post, created.UTC(), nil
}

func (s *Store) AddComment(ctx context.Context, postID int64, author, body string) (PostCommentProjection, FeedPostProjection, time.Time, error) {
	var post FeedPostProjection
	var created time.Time
	err := s.db.QueryRowContext(ctx, `SELECT id, author, title, body, tags, created_at FROM feed.posts WHERE id = $1`, postID).Scan(
		&post.ID, &post.Author, &post.Title, &post.Body, &post.Tags, &created,
	)
	if errors.Is(err, sql.ErrNoRows) {
		return PostCommentProjection{}, FeedPostProjection{}, time.Time{}, ErrPostNotFound
	}
	if err != nil {
		return PostCommentProjection{}, FeedPostProjection{}, time.Time{}, err
	}
	now := time.Now().UTC()
	var id int64
	err = s.db.QueryRowContext(ctx,
		`INSERT INTO feed.comments (post_id, author, body, created_at) VALUES ($1, $2, $3, $4) RETURNING id`,
		postID, author, body, now,
	).Scan(&id)
	if err != nil {
		return PostCommentProjection{}, FeedPostProjection{}, time.Time{}, err
	}
	_ = s.db.QueryRowContext(ctx, `SELECT COUNT(1) FROM feed.post_likes WHERE post_id = $1`, postID).Scan(&post.LikeCount)
	_ = s.db.QueryRowContext(ctx, `SELECT COUNT(1) FROM feed.comments WHERE post_id = $1`, postID).Scan(&post.CommentCount)
	post.CreatedAt = created.UTC().Format(time.RFC3339)

	return PostCommentProjection{
		ID:        id,
		PostID:    postID,
		Author:    author,
		Body:      body,
		CreatedAt: now.Format(time.RFC3339),
	}, post, created.UTC(), nil
}

func (s *Store) DeletePost(ctx context.Context, postID int64, actor string) (string, error) {
	var author, tags string
	err := s.db.QueryRowContext(ctx, `SELECT author, tags FROM feed.posts WHERE id = $1`, postID).Scan(&author, &tags)
	if errors.Is(err, sql.ErrNoRows) {
		return "", ErrPostNotFound
	}
	if err != nil {
		return "", err
	}
	if author != actor {
		return "", ErrForbidden
	}
	_, err = s.db.ExecContext(ctx, `DELETE FROM feed.posts WHERE id = $1`, postID)
	return tags, err
}

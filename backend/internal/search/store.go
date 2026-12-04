package search

import (
	"context"
	"database/sql"
	"fmt"
	"strings"
	"time"
)

type IndexedPostCommand struct {
	PostID    int64  `json:"post_id"`
	Author    string `json:"author"`
	Title     string `json:"title"`
	Body      string `json:"body"`
	Tags      string `json:"tags"`
	CreatedAt string `json:"created_at"`
}

type SearchHitProjection struct {
	PostID    int64  `json:"post_id"`
	Author    string `json:"author"`
	Title     string `json:"title"`
	Snippet   string `json:"snippet"`
	Tags      string `json:"tags"`
	CreatedAt string `json:"created_at"`
}

type TrendingTagProjection struct {
	Tag   string `json:"tag"`
	Count int64  `json:"count"`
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
CREATE TABLE IF NOT EXISTS search.indexed_posts (
	post_id    BIGINT      PRIMARY KEY,
	author     TEXT        NOT NULL,
	title      TEXT        NOT NULL,
	body       TEXT        NOT NULL,
	tags       TEXT        NOT NULL DEFAULT '',
	created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
	search_tsv TSVECTOR GENERATED ALWAYS AS (
		setweight(to_tsvector('english', coalesce(title, '')), 'A') ||
		setweight(to_tsvector('english', coalesce(tags, '')), 'B') ||
		setweight(to_tsvector('english', coalesce(body, '')), 'C') ||
		setweight(to_tsvector('english', coalesce(author, '')), 'D')
	) STORED
);

CREATE INDEX IF NOT EXISTS idx_search_posts_tsv ON search.indexed_posts USING GIN (search_tsv);
`
	_, err := s.db.Exec(ddl)
	return err
}

func (s *Store) seed() error {
	var count int
	if err := s.db.QueryRow(`SELECT COUNT(1) FROM search.indexed_posts`).Scan(&count); err != nil {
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
		{"Morning pour-over ritual before the city wakes up", "coffee,mornings,lifestyle", "Dialed in a washed Ethiopian heirloom on a flat-bottom dripper today — jasmine aroma with a clean bergamot finish."},
		{"Why small, focused software feels so rare now", "design,software,craft", "Instant keyboard navigation, predictable menus, and zero modal popups asking for a rating."},
		{"Golden hour walk through the old lantern quarter", "photography,travel,street", "Brought only a 35mm prime lens and two rolls of 400-speed film after the rain cleared."},
		{"First sourdough loaf that actually got a proper ear", "baking,food,weekend", "Dropped hydration to 72% and extended cold fermentation to 16 hours for a crisp crust."},
		{"Notes from finishing a 15km ridge trail in the mist", "running,outdoors,fitness", "Started in light drizzle at 5:30 AM and broke through the cloud line right at the summit."},
		{"Three books that completely changed how I think about cities", "books,urbanism,architecture", "Mixed-use blocks, tree canopy cooling, and human-scale plazas change how you see every street."},
		{"Lessons from shipping our beta to the first 500 users", "startups,product,building", "A tiny keyboard shortcut added in an afternoon became everyone's favorite part of the app."},
		{"Late-night jazz records that sound better on rain-soaked evenings", "music,vinyl,chill", "Put on Bill Evans at the Village Vanguard while cooking dinner and forgot my phone for two hours."},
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
			`INSERT INTO search.indexed_posts (post_id, author, title, body, tags, created_at)
			 VALUES ($1, $2, $3, $4, $5, $6)
			 ON CONFLICT (post_id) DO NOTHING`,
			i, author, title, t.body, t.tags, ts,
		); err != nil {
			return err
		}
	}
	return tx.Commit()
}

func (s *Store) Upsert(ctx context.Context, cmd IndexedPostCommand) error {
	ts := time.Now().UTC()
	if parsed, err := time.Parse(time.RFC3339, cmd.CreatedAt); err == nil {
		ts = parsed.UTC()
	}
	_, err := s.db.ExecContext(ctx,
		`INSERT INTO search.indexed_posts (post_id, author, title, body, tags, created_at)
		 VALUES ($1, $2, $3, $4, $5, $6)
		 ON CONFLICT (post_id) DO UPDATE SET
			author = EXCLUDED.author,
			title = EXCLUDED.title,
			body = EXCLUDED.body,
			tags = EXCLUDED.tags`,
		cmd.PostID, cmd.Author, cmd.Title, cmd.Body, cmd.Tags, ts,
	)
	return err
}

func (s *Store) Delete(ctx context.Context, postID int64) error {
	_, err := s.db.ExecContext(ctx, `DELETE FROM search.indexed_posts WHERE post_id = $1`, postID)
	return err
}

func (s *Store) Search(ctx context.Context, query string, limit int) ([]SearchHitProjection, error) {
	if limit <= 0 || limit > 50 {
		limit = 20
	}
	qStr := strings.TrimSpace(query)
	if qStr == "" {
		return []SearchHitProjection{}, nil
	}

	const q = `
WITH q AS (
	SELECT websearch_to_tsquery('english', $1) AS tsq
),
matched AS (
	SELECT p.post_id, p.author, p.title, left(p.body, 180) AS snippet, p.tags, p.created_at,
	       ts_rank_cd(p.search_tsv, q.tsq) AS rank
	FROM search.indexed_posts p
	CROSS JOIN q
	WHERE p.search_tsv @@ q.tsq
	   OR lower(p.title) LIKE $2
	   OR lower(p.tags) LIKE $2
	ORDER BY rank DESC, p.post_id DESC
	LIMIT $3
)
SELECT post_id, author, title, snippet, tags, created_at
FROM matched
`
	likePattern := "%" + strings.ToLower(qStr) + "%"
	rows, err := s.db.QueryContext(ctx, q, qStr, likePattern, limit)
	if err != nil {
		return nil, err
	}
	defer rows.Close()

	hits := make([]SearchHitProjection, 0, limit)
	for rows.Next() {
		var h SearchHitProjection
		var created time.Time
		if err := rows.Scan(&h.PostID, &h.Author, &h.Title, &h.Snippet, &h.Tags, &created); err != nil {
			return nil, err
		}
		h.CreatedAt = created.UTC().Format(time.RFC3339)
		hits = append(hits, h)
	}
	return hits, rows.Err()
}

func (s *Store) TrendingTags(ctx context.Context, limit int) ([]TrendingTagProjection, error) {
	if limit <= 0 || limit > 30 {
		limit = 10
	}
	const q = `
WITH expanded AS (
	SELECT lower(btrim(tag)) AS tag
	FROM search.indexed_posts,
	     LATERAL unnest(string_to_array(tags, ',')) AS tag
	WHERE tags != ''
)
SELECT tag, COUNT(1) AS cnt
FROM expanded
WHERE tag != ''
GROUP BY tag
ORDER BY cnt DESC, tag ASC
LIMIT $1
`
	rows, err := s.db.QueryContext(ctx, q, limit)
	if err != nil {
		return nil, err
	}
	defer rows.Close()

	out := make([]TrendingTagProjection, 0, limit)
	for rows.Next() {
		var t TrendingTagProjection
		if err := rows.Scan(&t.Tag, &t.Count); err != nil {
			return nil, err
		}
		out = append(out, t)
	}
	return out, rows.Err()
}

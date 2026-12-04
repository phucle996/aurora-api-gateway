package auth

import (
	"context"
	"database/sql"
	"errors"
	"fmt"
	"strings"
	"time"

	"golang.org/x/crypto/bcrypt"
)

const (
	defaultSeedPassword = "SocialPass2026!"
	bcryptCost          = 8
)

var (
	ErrUserExists   = errors.New("username already exists")
	ErrUserNotFound = errors.New("user not found")
	ErrInvalidCreds = errors.New("invalid credentials")
	ErrSelfFollow   = errors.New("cannot follow yourself")
)

type UserAuthRecord struct {
	ID           int64
	Username     string
	PasswordHash string
	DisplayName  string
	Role         string
}

type UserProfileProjection struct {
	ID             int64  `json:"id"`
	Username       string `json:"username"`
	DisplayName    string `json:"display_name"`
	Bio            string `json:"bio"`
	Role           string `json:"role"`
	Verified       bool   `json:"verified"`
	FollowerCount  int64  `json:"follower_count"`
	FollowingCount int64  `json:"following_count"`
	IsFollowing    bool   `json:"is_following"`
	CreatedAt      string `json:"created_at"`
}

type SuggestedUserProjection struct {
	Username      string `json:"username"`
	DisplayName   string `json:"display_name"`
	Bio           string `json:"bio"`
	Verified      bool   `json:"verified"`
	FollowerCount int64  `json:"follower_count"`
	IsFollowing   bool   `json:"is_following"`
}

type FollowToggleProjection struct {
	TargetUsername string `json:"target_username"`
	Following      bool   `json:"following"`
	FollowerCount  int64  `json:"follower_count"`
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
CREATE TABLE IF NOT EXISTS auth.users (
	id            BIGSERIAL   PRIMARY KEY,
	username      TEXT        NOT NULL UNIQUE,
	password_hash TEXT        NOT NULL,
	display_name  TEXT        NOT NULL,
	bio           TEXT        NOT NULL DEFAULT '',
	role          TEXT        NOT NULL DEFAULT 'member',
	verified      BOOLEAN     NOT NULL DEFAULT FALSE,
	created_at    TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE TABLE IF NOT EXISTS auth.follows (
	follower_username TEXT        NOT NULL REFERENCES auth.users(username) ON DELETE CASCADE,
	followee_username TEXT        NOT NULL REFERENCES auth.users(username) ON DELETE CASCADE,
	created_at        TIMESTAMPTZ NOT NULL DEFAULT NOW(),
	PRIMARY KEY (follower_username, followee_username)
);

CREATE INDEX IF NOT EXISTS idx_auth_follows_followee ON auth.follows(followee_username);
`
	_, err := s.db.Exec(ddl)
	return err
}

func (s *Store) seed() error {
	var count int
	if err := s.db.QueryRow(`SELECT COUNT(1) FROM auth.users`).Scan(&count); err != nil {
		return err
	}
	if count >= 20 {
		return nil
	}

	hash, err := bcrypt.GenerateFromPassword([]byte(defaultSeedPassword), bcryptCost)
	if err != nil {
		return fmt.Errorf("hash seed password: %w", err)
	}

	type seedUser struct {
		username string
		display  string
		bio      string
		role     string
		verified bool
	}
	seeds := []seedUser{
		{"alice", "Alice Nguyen", "Systems engineer & pour-over coffee snob. Writing about software craft and weekend hikes.", "member", true},
		{"bob", "Bob Tran", "Product designer obsessed with typography, clean interfaces, and street photography.", "member", true},
		{"carol", "Carol Le", "Staff engineer & trail runner. Sharing lessons on engineering leadership and resilience.", "moderator", true},
		{"dave", "Dave Pham", "Indie maker building small calm tools. Usually cycling around the city before sunrise.", "member", false},
		{"eve", "Eve Hoang", "Security researcher by day, amateur sourdough baker by night.", "member", true},
		{"frank", "Frank Vu", "Documentary filmmaker and analog film shooter. Traveling light across Southeast Asia.", "member", false},
		{"grace", "Grace Do", "Database nerd, sci-fi reader, and proud owner of two chaotic rescue cats.", "member", true},
		{"heidi", "Heidi Bui", "Frontend craftsperson & motion design enthusiast. Always tweaking dark mode palettes.", "member", false},
		{"ivan", "Ivan Dang", "Audio engineer and vinyl collector. Deep into jazz, synthwave, and acoustic spaces.", "member", false},
		{"judy", "Judy Ngo", "Startup founder & marathoner. Documenting the messy middle of building a company.", "member", true},
		{"karl", "Karl Ly", "Open-source maintainer, mechanical keyboard builder, and late-night ramen hunter.", "member", false},
		{"laura", "Laura Dinh", "Food writer exploring hidden neighborhood kitchens and regional street markets.", "member", true},
		{"mallory", "Mallory Vo", "Urban architect fascinated by walkable neighborhoods, transit, and public parks.", "member", false},
		{"niaj", "Niaj Truong", "AI researcher trying to keep humans in the loop. Playing too much chess on weekends.", "member", true},
		{"olivia", "Olivia Cao", "Illustrator & ceramicist. Sharing studio process, sketches, and kiln surprises.", "member", false},
		{"peggy", "Peggy Mai", "Tech journalist covering hardware, indie games, and the future of creative work.", "member", true},
		{"quinn", "Quinn Huynh", "Climbing, backcountry camping, and minimal gear lists.", "member", false},
		{"rupert", "Rupert Duong", "Privacy advocate and Linux tinkerer. Keeping the open web weird.", "member", true},
		{"sybil", "Sybil Ha", "Bookworm, essayist, and newsletter editor. Always looking for your favorite non-fiction.", "member", false},
		{"trent", "Trent Phan", "Engineering manager, home espresso experimenter, and lifelong guitar learner.", "member", true},
	}

	tx, err := s.db.Begin()
	if err != nil {
		return err
	}
	defer tx.Rollback()

	now := time.Now().UTC().Add(-72 * time.Hour)
	for i, u := range seeds {
		ts := now.Add(time.Duration(i) * time.Hour)
		if _, err := tx.Exec(
			`INSERT INTO auth.users (username, password_hash, display_name, bio, role, verified, created_at)
			 VALUES ($1, $2, $3, $4, $5, $6, $7)
			 ON CONFLICT (username) DO NOTHING`,
			u.username, string(hash), u.display, u.bio, u.role, u.verified, ts,
		); err != nil {
			return err
		}
	}

	followTs := time.Now().UTC().Add(-24 * time.Hour)
	for i, u := range seeds {
		for step := 1; step <= 3; step++ {
			target := seeds[(i+step)%len(seeds)].username
			if _, err := tx.Exec(
				`INSERT INTO auth.follows (follower_username, followee_username, created_at)
				 VALUES ($1, $2, $3)
				 ON CONFLICT DO NOTHING`,
				u.username, target, followTs,
			); err != nil {
				return err
			}
		}
	}
	return tx.Commit()
}

func (s *Store) RegisterUser(ctx context.Context, username, password, displayName, bio string) (UserProfileProjection, error) {
	hash, err := bcrypt.GenerateFromPassword([]byte(password), bcryptCost)
	if err != nil {
		return UserProfileProjection{}, err
	}
	now := time.Now().UTC()
	var id int64
	err = s.db.QueryRowContext(ctx,
		`INSERT INTO auth.users (username, password_hash, display_name, bio, role, verified, created_at)
		 VALUES ($1, $2, $3, $4, 'member', FALSE, $5)
		 RETURNING id`,
		username, string(hash), displayName, bio, now,
	).Scan(&id)
	if err != nil {
		if strings.Contains(strings.ToLower(err.Error()), "duplicate") || strings.Contains(strings.ToLower(err.Error()), "unique") {
			return UserProfileProjection{}, ErrUserExists
		}
		return UserProfileProjection{}, err
	}
	return UserProfileProjection{
		ID:          id,
		Username:    username,
		DisplayName: displayName,
		Bio:         bio,
		Role:        "member",
		CreatedAt:   now.Format(time.RFC3339),
	}, nil
}

func (s *Store) GetAuthRecord(ctx context.Context, username string) (UserAuthRecord, error) {
	var rec UserAuthRecord
	err := s.db.QueryRowContext(ctx,
		`SELECT id, username, password_hash, display_name, role FROM auth.users WHERE username = $1`,
		username,
	).Scan(&rec.ID, &rec.Username, &rec.PasswordHash, &rec.DisplayName, &rec.Role)
	if errors.Is(err, sql.ErrNoRows) {
		return UserAuthRecord{}, ErrInvalidCreds
	}
	return rec, err
}

func (s *Store) GetUserProfile(ctx context.Context, username, viewer string) (UserProfileProjection, error) {
	const q = `
WITH target AS (
	SELECT id, username, display_name, bio, role, verified, created_at
	FROM auth.users
	WHERE username = $1
),
followers_cte AS (
	SELECT COUNT(1) AS cnt FROM auth.follows WHERE followee_username = $1
),
following_cte AS (
	SELECT COUNT(1) AS cnt FROM auth.follows WHERE follower_username = $1
),
is_following_cte AS (
	SELECT EXISTS(
		SELECT 1 FROM auth.follows WHERE follower_username = $2 AND followee_username = $1
	) AS flag
)
SELECT t.id, t.username, t.display_name, t.bio, t.role, t.verified,
       f1.cnt, f2.cnt, f3.flag, t.created_at
FROM target t
CROSS JOIN followers_cte f1
CROSS JOIN following_cte f2
CROSS JOIN is_following_cte f3
`
	var p UserProfileProjection
	var created time.Time
	err := s.db.QueryRowContext(ctx, q, username, viewer).Scan(
		&p.ID, &p.Username, &p.DisplayName, &p.Bio, &p.Role, &p.Verified,
		&p.FollowerCount, &p.FollowingCount, &p.IsFollowing, &created,
	)
	if errors.Is(err, sql.ErrNoRows) {
		return UserProfileProjection{}, ErrUserNotFound
	}
	p.CreatedAt = created.UTC().Format(time.RFC3339)
	return p, err
}

func (s *Store) UpdateProfile(ctx context.Context, username, displayName, bio string) (UserProfileProjection, error) {
	res, err := s.db.ExecContext(ctx,
		`UPDATE auth.users SET display_name = $1, bio = $2 WHERE username = $3`,
		displayName, bio, username,
	)
	if err != nil {
		return UserProfileProjection{}, err
	}
	if n, _ := res.RowsAffected(); n == 0 {
		return UserProfileProjection{}, ErrUserNotFound
	}
	return s.GetUserProfile(ctx, username, username)
}

func (s *Store) ListSuggestedUsers(ctx context.Context, viewer string, limit int) ([]SuggestedUserProjection, error) {
	if limit <= 0 || limit > 20 {
		limit = 5
	}
	const q = `
SELECT u.username, u.display_name, u.bio, u.verified,
       COALESCE((SELECT COUNT(1) FROM auth.follows f WHERE f.followee_username = u.username), 0) AS fc,
       EXISTS(SELECT 1 FROM auth.follows f2 WHERE f2.follower_username = $1 AND f2.followee_username = u.username) AS is_f
FROM auth.users u
WHERE u.username != $1
ORDER BY is_f ASC, u.verified DESC, fc DESC, u.id ASC
LIMIT $2
`
	rows, err := s.db.QueryContext(ctx, q, viewer, limit)
	if err != nil {
		return nil, err
	}
	defer rows.Close()

	out := make([]SuggestedUserProjection, 0, limit)
	for rows.Next() {
		var u SuggestedUserProjection
		if err := rows.Scan(&u.Username, &u.DisplayName, &u.Bio, &u.Verified, &u.FollowerCount, &u.IsFollowing); err != nil {
			return nil, err
		}
		out = append(out, u)
	}
	return out, rows.Err()
}

func (s *Store) ListFollowing(ctx context.Context, username string) ([]string, error) {
	rows, err := s.db.QueryContext(ctx,
		`SELECT followee_username FROM auth.follows WHERE follower_username = $1 ORDER BY created_at DESC LIMIT 200`,
		username,
	)
	if err != nil {
		return nil, err
	}
	defer rows.Close()

	out := make([]string, 0, 16)
	for rows.Next() {
		var target string
		if err := rows.Scan(&target); err != nil {
			return nil, err
		}
		out = append(out, target)
	}
	return out, rows.Err()
}

func (s *Store) ToggleFollow(ctx context.Context, follower, followee string) (FollowToggleProjection, error) {
	if follower == followee {
		return FollowToggleProjection{}, ErrSelfFollow
	}
	tx, err := s.db.BeginTx(ctx, nil)
	if err != nil {
		return FollowToggleProjection{}, err
	}
	defer tx.Rollback()

	var exists bool
	if err := tx.QueryRowContext(ctx, `SELECT EXISTS(SELECT 1 FROM auth.users WHERE username = $1)`, followee).Scan(&exists); err != nil {
		return FollowToggleProjection{}, err
	}
	if !exists {
		return FollowToggleProjection{}, ErrUserNotFound
	}

	var already bool
	if err := tx.QueryRowContext(ctx,
		`SELECT EXISTS(SELECT 1 FROM auth.follows WHERE follower_username = $1 AND followee_username = $2)`,
		follower, followee,
	).Scan(&already); err != nil {
		return FollowToggleProjection{}, err
	}

	following := false
	if already {
		if _, err := tx.ExecContext(ctx,
			`DELETE FROM auth.follows WHERE follower_username = $1 AND followee_username = $2`,
			follower, followee,
		); err != nil {
			return FollowToggleProjection{}, err
		}
	} else {
		if _, err := tx.ExecContext(ctx,
			`INSERT INTO auth.follows (follower_username, followee_username, created_at) VALUES ($1, $2, NOW())`,
			follower, followee,
		); err != nil {
			return FollowToggleProjection{}, err
		}
		following = true
	}

	var count int64
	if err := tx.QueryRowContext(ctx,
		`SELECT COUNT(1) FROM auth.follows WHERE followee_username = $1`,
		followee,
	).Scan(&count); err != nil {
		return FollowToggleProjection{}, err
	}
	if err := tx.Commit(); err != nil {
		return FollowToggleProjection{}, err
	}
	return FollowToggleProjection{
		TargetUsername: followee,
		Following:      following,
		FollowerCount:  count,
	}, nil
}

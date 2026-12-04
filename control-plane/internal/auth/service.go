package auth

import (
	"context"
	"errors"
	"strings"
	"time"

	"github.com/phucle996/aurora-api-gateway/control-plane/internal/platform/httpx"
)

type Options struct {
	SessionTTL   time.Duration
	CookieSecure bool
	AdminToken   StaticToken
	SyncToken    StaticToken
}

type Service struct {
	repo *Repository
	opts Options
}

func NewService(repo *Repository, opts Options) *Service {
	if opts.SessionTTL <= 0 {
		opts.SessionTTL = 24 * time.Hour
	}
	return &Service{repo: repo, opts: opts}
}

func (s *Service) CookieSecure() bool {
	return s.opts.CookieSecure
}

func (s *Service) SessionTTL() time.Duration {
	return s.opts.SessionTTL
}

func (s *Service) SeedBootstrapIfEmpty(ctx context.Context, username, password string) error {
	if strings.TrimSpace(password) == "" {
		return nil
	}
	if strings.TrimSpace(username) == "" {
		username = "admin"
	}
	_, err := s.Bootstrap(ctx, BootstrapRequest{Username: username, Password: password})
	if err == nil {
		return nil
	}
	var ae *httpx.APIError
	if errors.As(err, &ae) && ae.Code == "already_bootstrapped" {
		return nil
	}
	return err
}

func (s *Service) Bootstrap(ctx context.Context, req BootstrapRequest) (*Principal, error) {
	username, err := validateUsername(req.Username)
	if err != nil {
		return nil, err
	}
	if err := validatePassword(req.Password); err != nil {
		return nil, err
	}
	hash, err := hashPassword(req.Password)
	if err != nil {
		return nil, httpx.Internal("hash password", err)
	}
	rec, err := s.repo.BootstrapAdmin(ctx, httpx.NewID("usr"), username, hash)
	if err != nil {
		return nil, err
	}
	return &Principal{
		Type:     "user",
		ID:       rec.ID,
		Username: rec.Username,
		Scope:    rec.Role,
	}, nil
}

func (s *Service) Login(ctx context.Context, req LoginRequest) (*LoginResponse, error) {
	username := strings.ToLower(strings.TrimSpace(req.Username))
	if username == "" || req.Password == "" {
		return nil, httpx.Unauthorized("invalid_credentials", "invalid username or password")
	}

	user, err := s.repo.GetUserByUsername(ctx, username)
	if err != nil {
		return nil, err
	}
	if user == nil {
		_ = verifyPassword(req.Password, dummyHash)
		return nil, httpx.Unauthorized("invalid_credentials", "invalid username or password")
	}
	if user.Disabled || !verifyPassword(req.Password, user.PasswordHash) {
		return nil, httpx.Unauthorized("invalid_credentials", "invalid username or password")
	}

	rawTok, hashHex, _, err := generateSecretToken("aur_ses_")
	if err != nil {
		return nil, httpx.Internal("generate session token", err)
	}
	sessionID := httpx.NewID("ses")
	expiresAt := time.Now().UTC().Add(s.opts.SessionTTL).Format("2006-01-02T15:04:05.000Z")
	if err := s.repo.CreateSession(ctx, sessionID, user.ID, hashHex, expiresAt); err != nil {
		return nil, err
	}

	return &LoginResponse{
		Token:     rawTok,
		ExpiresAt: expiresAt,
		Principal: Principal{
			Type:      "session",
			ID:        user.ID,
			SessionID: sessionID,
			Username:  user.Username,
			Scope:     user.Role,
		},
	}, nil
}

func (s *Service) Logout(ctx context.Context, p Principal) error {
	if p.Type == "session" && p.SessionID != "" {
		return s.repo.RevokeSession(ctx, p.SessionID)
	}
	return nil
}

func (s *Service) ChangePassword(ctx context.Context, p Principal, req ChangePasswordRequest) error {
	if p.Type != "session" {
		return httpx.Forbidden("session_required", "password change requires an operator login session")
	}
	if err := validatePassword(req.NewPassword); err != nil {
		return err
	}
	user, err := s.repo.GetUserByID(ctx, p.ID)
	if err != nil {
		return err
	}
	if !verifyPassword(req.CurrentPassword, user.PasswordHash) {
		return httpx.Unauthorized("invalid_current_password", "current password is incorrect")
	}
	newHash, err := hashPassword(req.NewPassword)
	if err != nil {
		return httpx.Internal("hash new password", err)
	}
	return s.repo.ChangePasswordAndRevokeOtherSessions(ctx, p.ID, newHash, p.SessionID)
}

func (s *Service) CreateToken(ctx context.Context, req CreateTokenRequest) (*CreateTokenResponse, error) {
	name, scope, expiresDays, err := validateCreateToken(req)
	if err != nil {
		return nil, err
	}
	rawTok, hashHex, prefix, err := generateSecretToken("aur_tok_")
	if err != nil {
		return nil, httpx.Internal("generate api token", err)
	}
	expiresAt := ""
	if expiresDays > 0 {
		expiresAt = time.Now().UTC().Add(time.Duration(expiresDays) * 24 * time.Hour).Format("2006-01-02T15:04:05.000Z")
	}
	tok, err := s.repo.CreateToken(ctx, httpx.NewID("tok"), name, scope, prefix, hashHex, expiresAt)
	if err != nil {
		return nil, err
	}
	return &CreateTokenResponse{
		APIToken: *tok,
		Token:    rawTok,
	}, nil
}

func (s *Service) ListTokens(ctx context.Context) ([]APIToken, error) {
	return s.repo.ListTokens(ctx)
}

func (s *Service) RevokeToken(ctx context.Context, id string) error {
	return s.repo.RevokeToken(ctx, id)
}

func (s *Service) Authenticate(ctx context.Context, rawToken string) (*Principal, error) {
	rawToken = strings.TrimSpace(rawToken)
	if rawToken == "" {
		return nil, nil
	}

	if s.opts.AdminToken.Match(rawToken) {
		return &Principal{
			Type:  "static_token",
			ID:    "static_admin",
			Name:  "static-admin-token",
			Scope: ScopeAdmin,
		}, nil
	}
	if s.opts.SyncToken.Match(rawToken) {
		return &Principal{
			Type:  "static_token",
			ID:    "static_sync",
			Name:  "static-sync-token",
			Scope: ScopeSync,
		}, nil
	}

	hashHex := hashTokenHex(rawToken)
	if strings.HasPrefix(rawToken, "aur_ses_") {
		return s.repo.ResolveSession(ctx, hashHex)
	}
	if strings.HasPrefix(rawToken, "aur_tok_") {
		return s.repo.ResolveToken(ctx, hashHex)
	}
	return nil, nil
}

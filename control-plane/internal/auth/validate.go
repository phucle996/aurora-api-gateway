package auth

import (
	"fmt"
	"regexp"
	"strings"

	"github.com/phucle996/aurora-api-gateway/control-plane/internal/platform/httpx"
)

var reUsername = regexp.MustCompile(`^[a-zA-Z0-9._-]{3,64}$`)

func validateUsername(raw string) (string, error) {
	u := strings.TrimSpace(raw)
	if !reUsername.MatchString(u) {
		return "", httpx.Validation("invalid_username", "username must be 3..64 chars matching ^[a-zA-Z0-9._-]+$")
	}
	return strings.ToLower(u), nil
}

func validatePassword(raw string) error {
	if len(raw) < 12 || len(raw) > 128 {
		return httpx.Validation("invalid_password", "password must be 12..128 characters")
	}
	return nil
}

func validateCreateToken(req CreateTokenRequest) (name string, scope string, expiresDays int, err error) {
	name = strings.TrimSpace(req.Name)
	if len(name) < 2 || len(name) > 64 {
		return "", "", 0, httpx.Validation("invalid_token_name", "token name must be 2..64 characters")
	}
	scope = strings.ToLower(strings.TrimSpace(req.Scope))
	if scope != ScopeAdmin && scope != ScopeSync {
		return "", "", 0, httpx.Validation("invalid_token_scope", fmt.Sprintf("scope must be %q or %q", ScopeAdmin, ScopeSync))
	}
	if req.ExpiresInDays < 0 || req.ExpiresInDays > 3650 {
		return "", "", 0, httpx.Validation("invalid_expiry", "expires_in_days must be 0..3650")
	}
	return name, scope, req.ExpiresInDays, nil
}

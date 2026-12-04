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

func validateRoleUpsert(id string, req UpsertRoleRequest) (roleID, name, desc string, perms []string, err error) {
	roleID = strings.TrimSpace(id)
	if err := httpx.ValidateSlugID(roleID); err != nil {
		return "", "", "", nil, err
	}
	name = strings.TrimSpace(req.Name)
	if len(name) < 2 || len(name) > 64 {
		return "", "", "", nil, httpx.Validation("invalid_role_name", "role name must be 2..64 characters")
	}
	desc = strings.TrimSpace(req.Description)
	if len(desc) > 256 {
		return "", "", "", nil, httpx.Validation("invalid_role_description", "role description must be <= 256 characters")
	}
	if len(req.Permissions) == 0 {
		return "", "", "", nil, httpx.Validation("missing_permissions", "role must include at least one permission")
	}
	seen := make(map[string]struct{}, len(req.Permissions))
	perms = make([]string, 0, len(req.Permissions))
	for _, raw := range req.Permissions {
		k := strings.TrimSpace(raw)
		if _, ok := validPermissionSet[k]; !ok {
			return "", "", "", nil, httpx.Validation("unknown_permission", fmt.Sprintf("unknown permission %q", k))
		}
		if _, dup := seen[k]; !dup {
			seen[k] = struct{}{}
			perms = append(perms, k)
		}
	}
	return roleID, name, desc, perms, nil
}

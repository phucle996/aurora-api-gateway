package auth

const (
	ScopeAdmin = "admin"
	ScopeSync  = "sync"

	CookieName = "aurora_session"
)

type Principal struct {
	Type               string   `json:"type"`
	ID                 string   `json:"id"`
	SessionID          string   `json:"session_id,omitempty"`
	Username           string   `json:"username,omitempty"`
	Name               string   `json:"name,omitempty"`
	Scope              string   `json:"scope"`
	Role               string   `json:"role,omitempty"`
	Permissions        []string `json:"permissions,omitempty"`
	MustChangePassword bool     `json:"must_change_password,omitempty"`
}

type User struct {
	ID                 string `json:"id"`
	Username           string `json:"username"`
	Role               string `json:"role"`
	RoleName           string `json:"role_name"`
	Disabled           bool   `json:"disabled"`
	MustChangePassword bool   `json:"must_change_password"`
	CreatedAt          string `json:"created_at"`
	UpdatedAt          string `json:"updated_at"`
}

type CreateUserRequest struct {
	Username           string `json:"username"`
	Password           string `json:"password"`
	Role               string `json:"role"`
	MustChangePassword *bool  `json:"must_change_password,omitempty"`
}

type UpdateUserRequest struct {
	Role     string `json:"role"`
	Disabled bool   `json:"disabled"`
}

type ResetPasswordRequest struct {
	NewPassword        string `json:"new_password"`
	MustChangePassword *bool  `json:"must_change_password,omitempty"`
}

type Role struct {
	ID          string   `json:"id"`
	Name        string   `json:"name"`
	Description string   `json:"description"`
	Permissions []string `json:"permissions"`
	Builtin     bool     `json:"builtin"`
	UserCount   int      `json:"user_count"`
	CreatedAt   string   `json:"created_at"`
	UpdatedAt   string   `json:"updated_at"`
}

type UpsertRoleRequest struct {
	ID          string   `json:"id,omitempty"`
	Name        string   `json:"name"`
	Description string   `json:"description,omitempty"`
	Permissions []string `json:"permissions"`
}

type LoginRequest struct {
	Username string `json:"username"`
	Password string `json:"password"`
}

type LoginResponse struct {
	Token     string    `json:"token"`
	ExpiresAt string    `json:"expires_at"`
	Principal Principal `json:"principal"`
}

type ChangePasswordRequest struct {
	CurrentPassword string `json:"current_password"`
	NewPassword     string `json:"new_password"`
}

type CreateTokenRequest struct {
	Name          string `json:"name"`
	Scope         string `json:"scope"`
	ExpiresInDays int    `json:"expires_in_days,omitempty"`
}

type APIToken struct {
	ID          string `json:"id"`
	Name        string `json:"name"`
	Scope       string `json:"scope"`
	TokenPrefix string `json:"token_prefix"`
	ExpiresAt   string `json:"expires_at,omitempty"`
	RevokedAt   string `json:"revoked_at,omitempty"`
	LastUsedAt  string `json:"last_used_at,omitempty"`
	CreatedAt   string `json:"created_at"`
}

type CreateTokenResponse struct {
	APIToken
	Token string `json:"token"`
}

type userRecord struct {
	ID                 string
	Username           string
	PasswordHash       string
	Role               string
	Disabled           bool
	MustChangePassword bool
	CreatedAt          string
	UpdatedAt          string
}

package ssl

type UpsertRequest struct {
	ID          string   `json:"id,omitempty"`
	Name        string   `json:"name"`
	SNIs        []string `json:"snis,omitempty"`
	CertPEM     string   `json:"cert_pem"`
	KeyPEM      string   `json:"key_pem,omitempty"`
	MTLSEnabled bool     `json:"mtls_enabled"`
	ClientCAPEM string   `json:"client_ca_pem,omitempty"`
	VerifyDepth int      `json:"verify_depth,omitempty"`
	Enabled     *bool    `json:"enabled,omitempty"`
}

type ToggleRequest struct {
	Enabled bool `json:"enabled"`
}

type SSL struct {
	ID            string   `json:"id"`
	Name          string   `json:"name"`
	SNIs          []string `json:"snis"`
	CertPEM       string   `json:"cert_pem"`
	KeyConfigured bool     `json:"key_configured"`
	MTLSEnabled   bool     `json:"mtls_enabled"`
	ClientCAPEM   string   `json:"client_ca_pem,omitempty"`
	VerifyDepth   int      `json:"verify_depth"`
	Enabled       bool     `json:"enabled"`
	Version       int64    `json:"version"`
	CreatedAt     string   `json:"created_at"`
	UpdatedAt     string   `json:"updated_at"`
}

type record struct {
	ID          string
	Name        string
	SNIsJSON    string
	CertPEM     string
	KeyPEM      string
	MTLSEnabled bool
	ClientCAPEM string
	VerifyDepth int
	Enabled     bool
	Version     int64
	CreatedAt   string
	UpdatedAt   string
}

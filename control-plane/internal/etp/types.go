package etp

type PoolSettings struct {
	PoolSize         int    `json:"pool_size"`
	ConnectTimeoutMs uint64 `json:"connect_timeout_ms"`
	IdleTimeoutMs    uint64 `json:"idle_timeout_ms"`
}

type TLSConfig struct {
	CACertPEM          *string `json:"ca_cert_pem,omitempty"`
	ClientCertPEM      *string `json:"client_cert_pem,omitempty"`
	ClientKeyPEM       *string `json:"client_key_pem,omitempty"`
	ServerName         *string `json:"server_name,omitempty"`
	InsecureSkipVerify bool    `json:"insecure_skip_verify,omitempty"`
	TLSVersion         string  `json:"tls_version,omitempty"`
	PinnedCertSHA256   *string `json:"pinned_cert_sha256,omitempty"`
}

type UpsertRequest struct {
	ID       string         `json:"id,omitempty"`
	Kind     string         `json:"kind"`
	Security string         `json:"security"`
	Pool     *PoolSettings  `json:"pool,omitempty"`
	TLS      *TLSConfig     `json:"tls,omitempty"`
	Settings map[string]any `json:"settings,omitempty"`
	Enabled  *bool          `json:"enabled,omitempty"`
}

type ToggleRequest struct {
	Enabled bool `json:"enabled"`
}

type ETP struct {
	ID        string         `json:"id"`
	Kind      string         `json:"kind"`
	Security  string         `json:"security"`
	Pool      PoolSettings   `json:"pool"`
	TLS       *TLSConfig     `json:"tls,omitempty"`
	Settings  map[string]any `json:"settings"`
	Enabled   bool           `json:"enabled"`
	Version   int64          `json:"version"`
	CreatedAt string         `json:"created_at"`
	UpdatedAt string         `json:"updated_at"`
}

type record struct {
	ID           string
	Kind         string
	Security     string
	PoolJSON     string
	TLSJSON      *string
	SettingsJSON string
	Enabled      bool
	Version      int64
	CreatedAt    string
	UpdatedAt    string
}

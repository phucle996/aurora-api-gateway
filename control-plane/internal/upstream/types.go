package upstream

type Server struct {
	Addr        string `json:"addr"`
	Weight      int    `json:"weight,omitempty"`
	MaxFails    int    `json:"max_fails,omitempty"`
	FailTimeout string `json:"fail_timeout,omitempty"`
	Backup      bool   `json:"backup,omitempty"`
}

type OriginTLS struct {
	Enabled    bool   `json:"enabled"`
	VerifyCert bool   `json:"verify_cert"`
	SNIHost    string `json:"sni_host,omitempty"`
	CACert     string `json:"ca_cert,omitempty"`
	MTLS       bool   `json:"mtls"`
	ClientCert string `json:"client_cert,omitempty"`
	ClientKey  string `json:"client_key,omitempty"`
}

type UpsertRequest struct {
	ID        string     `json:"id,omitempty"`
	Name      string     `json:"name,omitempty"`
	Algorithm string     `json:"algorithm,omitempty"`
	Keepalive *int       `json:"keepalive,omitempty"`
	Servers   []Server   `json:"servers"`
	OriginTLS *OriginTLS `json:"origin_tls,omitempty"`
	Enabled   *bool      `json:"enabled,omitempty"`
}

type ToggleRequest struct {
	Enabled bool `json:"enabled"`
}

type Upstream struct {
	ID        string     `json:"id"`
	Name      string     `json:"name"`
	Algorithm string     `json:"algorithm"`
	Keepalive int        `json:"keepalive"`
	Servers   []Server   `json:"servers"`
	OriginTLS *OriginTLS `json:"origin_tls,omitempty"`
	Enabled   bool       `json:"enabled"`
	Version   int64      `json:"version"`
	CreatedAt string     `json:"created_at"`
	UpdatedAt string     `json:"updated_at"`
}

type record struct {
	ID            string
	Name          string
	Algorithm     string
	Keepalive     int
	ServersJSON   string
	OriginTLSJSON string
	Enabled       bool
	Version       int64
	CreatedAt     string
	UpdatedAt     string
}

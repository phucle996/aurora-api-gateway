package sync

const SpecSchemaVersion uint32 = 5

type SpecV5 struct {
	Version           uint32             `json:"version"`
	ReleaseID         uint64             `json:"release_id"`
	Generation        uint64             `json:"generation"`
	Listeners         []ListenerSpec     `json:"listeners,omitempty"`
	Upstreams         []UpstreamSpec     `json:"upstreams,omitempty"`
	Routing           RoutingSpec        `json:"routing"`
	Certificates      []CertificateSpec  `json:"certificates,omitempty"`
	L4                *L4Spec            `json:"l4,omitempty"`
	ETPs              []ETPEntrySpec     `json:"etps,omitempty"`
	IngressPlugins    []PluginEntrySpec  `json:"ingress_plugins,omitempty"`
	EgressPlugins     []PluginEntrySpec  `json:"egress_plugins,omitempty"`
	BackgroundPlugins []PluginEntrySpec  `json:"background_plugins,omitempty"`
	Routes            []RoutePlanSpec    `json:"routes,omitempty"`
}

type ListenerSpec struct {
	ID            string `json:"id"`
	Bind          string `json:"bind"`
	Port          uint16 `json:"port"`
	Protocol      string `json:"protocol"`
	HTTP1         bool   `json:"http1"`
	HTTP2         bool   `json:"http2"`
	HTTP3         bool   `json:"http3"`
	ProxyProtocol bool   `json:"proxy_protocol,omitempty"`
	DefaultSSLID  string `json:"default_ssl_id,omitempty"`
}

type UpstreamSpec struct {
	Name      string               `json:"name"`
	Algorithm string               `json:"algorithm,omitempty"`
	Keepalive uint32               `json:"keepalive,omitempty"`
	Servers   []UpstreamServerSpec `json:"servers"`
}

type UpstreamServerSpec struct {
	Addr        string `json:"addr"`
	Weight      uint32 `json:"weight"`
	MaxFails    uint32 `json:"max_fails,omitempty"`
	FailTimeout string `json:"fail_timeout,omitempty"`
	Backup      bool   `json:"backup,omitempty"`
}

type RoutingSpec struct {
	Domains []DomainRoutingSpec `json:"domains,omitempty"`
}

type DomainRoutingSpec struct {
	Host      string                `json:"host"`
	Locations []LocationRoutingSpec `json:"locations,omitempty"`
}

type LocationRoutingSpec struct {
	Name                 string         `json:"name"`
	Path                 string         `json:"path"`
	Upstream             string         `json:"upstream"`
	StripPath            bool           `json:"strip_path,omitempty"`
	WebSocket            bool           `json:"websocket,omitempty"`
	Priority             int32          `json:"priority,omitempty"`
	ListenerIDs          []string       `json:"listener_ids,omitempty"`
	Ingress              []string       `json:"ingress,omitempty"`
	Egress               []string       `json:"egress,omitempty"`
	MaxCompressBodyBytes uint32         `json:"max_compress_body_bytes,omitempty"`
	OriginTLS            *OriginTLSSpec `json:"origin_tls,omitempty"`
}

type OriginTLSSpec struct {
	Enabled    bool   `json:"enabled"`
	VerifyCert bool   `json:"verify_cert"`
	SNIHost    string `json:"sni_host,omitempty"`
	CACert     string `json:"ca_cert,omitempty"`
	MTLS       bool   `json:"mtls"`
	ClientCert string `json:"client_cert,omitempty"`
	ClientKey  string `json:"client_key,omitempty"`
}

type CertificateSpec struct {
	ID          string   `json:"id"`
	Name        string   `json:"name"`
	SNIs        []string `json:"snis"`
	CertPEM     string   `json:"cert_pem"`
	KeyPEM      string   `json:"key_pem"`
	MTLSEnabled bool     `json:"mtls_enabled"`
	ClientCAPEM string   `json:"client_ca_pem,omitempty"`
	VerifyDepth uint32   `json:"verify_depth,omitempty"`
}

type L4Spec struct {
	Upstreams []L4UpstreamSpec `json:"upstreams,omitempty"`
	Services  []L4ServiceSpec  `json:"services,omitempty"`
}

type L4UpstreamSpec struct {
	Name      string         `json:"name"`
	Protocol  string         `json:"protocol"`
	Algorithm string         `json:"algorithm"`
	Servers   []L4ServerSpec `json:"servers,omitempty"`
}

type L4ServerSpec struct {
	Addr        string `json:"addr"`
	Weight      uint32 `json:"weight,omitempty"`
	MaxFails    uint32 `json:"max_fails,omitempty"`
	FailTimeout string `json:"fail_timeout,omitempty"`
	Backup      bool   `json:"backup,omitempty"`
}

type L4ServiceSpec struct {
	Name                string          `json:"name"`
	Protocol            string          `json:"protocol"`
	Bind                string          `json:"bind,omitempty"`
	ListenPort          uint16          `json:"listen_port"`
	ProxyProtocol       bool            `json:"proxy_protocol,omitempty"`
	ForwardTargetType   string          `json:"forward_target_type,omitempty"`
	Upstream            string          `json:"upstream,omitempty"`
	Endpoint            string          `json:"endpoint,omitempty"`
	ACL                 []L4ACLRuleSpec `json:"acl,omitempty"`
	ProxyTimeout        string          `json:"proxy_timeout,omitempty"`
	ProxyConnectTimeout string          `json:"proxy_connect_timeout,omitempty"`
	Enabled             bool            `json:"enabled"`
}

type L4ACLRuleSpec struct {
	CIDR     string `json:"cidr"`
	Action   string `json:"action"`
	Priority uint32 `json:"priority"`
}

type ETPEntrySpec struct {
	ID       string          `json:"id"`
	Kind     string          `json:"kind"`
	Security string          `json:"security"`
	Pool     ETPPoolSpec     `json:"pool"`
	TLS      *ETPTLSSpec     `json:"tls,omitempty"`
	Settings map[string]any  `json:"settings"`
}

type ETPPoolSpec struct {
	PoolSize         int    `json:"pool_size"`
	ConnectTimeoutMs uint64 `json:"connect_timeout_ms"`
	IdleTimeoutMs    uint64 `json:"idle_timeout_ms"`
}

type ETPTLSSpec struct {
	CACertPEM          *string `json:"ca_cert_pem,omitempty"`
	ClientCertPEM      *string `json:"client_cert_pem,omitempty"`
	ClientKeyPEM       *string `json:"client_key_pem,omitempty"`
	ServerName         *string `json:"server_name,omitempty"`
	InsecureSkipVerify bool    `json:"insecure_skip_verify,omitempty"`
	TLSVersion         string  `json:"tls_version,omitempty"`
	PinnedCertSHA256   *string `json:"pinned_cert_sha256,omitempty"`
}

type PluginEntrySpec struct {
	ID     string         `json:"id"`
	Kind   string         `json:"kind"`
	Config map[string]any `json:"config"`
}

type RoutePlanSpec struct {
	Name                 string   `json:"name"`
	Host                 string   `json:"host"`
	PathPrefix           string   `json:"path_prefix"`
	Ingress              []string `json:"ingress,omitempty"`
	Egress               []string `json:"egress,omitempty"`
	Upstreams            []string `json:"upstreams,omitempty"`
	MaxCompressBodyBytes uint32   `json:"max_compress_body_bytes,omitempty"`
}

type Release struct {
	ID            int64  `json:"release_id"`
	Generation    uint64 `json:"generation"`
	ContentDigest string `json:"-"`
	Digest        string `json:"hash"`
	SpecJSON      string `json:"-"`
	Summary       string `json:"summary"`
	CreatedAt     string `json:"created_at"`
}

type ReportRequest struct {
	ReleaseID int64  `json:"release_id"`
	Hash      string `json:"hash"`
	Status    string `json:"status"`
	Message   string `json:"message"`
}

type ReportRecord struct {
	ID         int64  `json:"id"`
	ReleaseID  int64  `json:"release_id"`
	Hash       string `json:"hash"`
	Status     string `json:"status"`
	Message    string `json:"message"`
	ReportedAt string `json:"reported_at"`
}

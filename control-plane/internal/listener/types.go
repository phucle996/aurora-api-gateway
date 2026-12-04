package listener

type ACLRule struct {
	CIDR     string `json:"cidr"`
	Action   string `json:"action"`
	Priority uint32 `json:"priority"`
}

type UpsertRequest struct {
	ID                  string    `json:"id,omitempty"`
	Name                string    `json:"name,omitempty"`
	Bind                string    `json:"bind,omitempty"`
	Port                int       `json:"port"`
	Protocol            string    `json:"protocol"`
	HTTP1               *bool     `json:"http1,omitempty"`
	HTTP2               *bool     `json:"http2,omitempty"`
	HTTP3               *bool     `json:"http3,omitempty"`
	ProxyProtocol       bool      `json:"proxy_protocol,omitempty"`
	DefaultSSLID        string    `json:"default_ssl_id,omitempty"`
	ForwardTargetType   string    `json:"forward_target_type,omitempty"`
	UpstreamID          string    `json:"upstream_id,omitempty"`
	DirectEndpoint      string    `json:"direct_endpoint,omitempty"`
	ACL                 []ACLRule `json:"acl,omitempty"`
	ProxyTimeout        string    `json:"proxy_timeout,omitempty"`
	ProxyConnectTimeout string    `json:"proxy_connect_timeout,omitempty"`
	Enabled             *bool     `json:"enabled,omitempty"`
}

type ToggleRequest struct {
	Enabled bool `json:"enabled"`
}

type Listener struct {
	ID                  string    `json:"id"`
	Name                string    `json:"name"`
	Bind                string    `json:"bind"`
	Port                int       `json:"port"`
	Protocol            string    `json:"protocol"`
	HTTP1               bool      `json:"http1"`
	HTTP2               bool      `json:"http2"`
	HTTP3               bool      `json:"http3"`
	ProxyProtocol       bool      `json:"proxy_protocol"`
	DefaultSSLID        string    `json:"default_ssl_id,omitempty"`
	ForwardTargetType   string    `json:"forward_target_type,omitempty"`
	UpstreamID          string    `json:"upstream_id,omitempty"`
	DirectEndpoint      string    `json:"direct_endpoint,omitempty"`
	ACL                 []ACLRule `json:"acl,omitempty"`
	ProxyTimeout        string    `json:"proxy_timeout,omitempty"`
	ProxyConnectTimeout string    `json:"proxy_connect_timeout,omitempty"`
	Enabled             bool      `json:"enabled"`
	Version             int64     `json:"version"`
	CreatedAt           string    `json:"created_at"`
	UpdatedAt           string    `json:"updated_at"`
}

type record struct {
	ID                  string
	Name                string
	Bind                string
	Port                int
	Protocol            string
	HTTP1               bool
	HTTP2               bool
	HTTP3               bool
	ProxyProtocol       bool
	DefaultSSLID        string
	ForwardTargetType   string
	UpstreamID          string
	DirectEndpoint      string
	ACLJSON             string
	ProxyTimeout        string
	ProxyConnectTimeout string
	Enabled             bool
	Version             int64
	CreatedAt           string
	UpdatedAt           string
}

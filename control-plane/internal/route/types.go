package route

type UpsertRequest struct {
	ID                   string   `json:"id,omitempty"`
	Name                 string   `json:"name,omitempty"`
	Host                 string   `json:"host"`
	Path                 string   `json:"path"`
	Priority             int32    `json:"priority,omitempty"`
	StripPath            bool     `json:"strip_path,omitempty"`
	WebSocket            bool     `json:"websocket,omitempty"`
	MaxCompressBodyBytes uint32   `json:"max_compress_body_bytes,omitempty"`
	ListenerIDs          []string `json:"listener_ids,omitempty"`
	UpstreamID           string   `json:"upstream_id,omitempty"`
	ExtraUpstreams       []string `json:"extra_upstreams,omitempty"`
	Ingress              []string `json:"ingress,omitempty"`
	Egress               []string `json:"egress,omitempty"`
	Enabled              *bool    `json:"enabled,omitempty"`
}

type ToggleRequest struct {
	Enabled bool `json:"enabled"`
}

type Route struct {
	ID                   string   `json:"id"`
	Name                 string   `json:"name"`
	Host                 string   `json:"host"`
	Path                 string   `json:"path"`
	Priority             int32    `json:"priority"`
	StripPath            bool     `json:"strip_path"`
	WebSocket            bool     `json:"websocket"`
	MaxCompressBodyBytes uint32   `json:"max_compress_body_bytes"`
	ListenerIDs          []string `json:"listener_ids"`
	UpstreamID           string   `json:"upstream_id,omitempty"`
	ExtraUpstreams       []string `json:"extra_upstreams"`
	Ingress              []string `json:"ingress"`
	Egress               []string `json:"egress"`
	Enabled              bool     `json:"enabled"`
	Version              int64    `json:"version"`
	CreatedAt            string   `json:"created_at"`
	UpdatedAt            string   `json:"updated_at"`
}

type record struct {
	ID                   string
	Name                 string
	Host                 string
	Path                 string
	Priority             int32
	StripPath            bool
	WebSocket            bool
	MaxCompressBodyBytes uint32
	ListenerIDsJSON      string
	UpstreamID           string
	ExtraUpstreamsJSON   string
	IngressIDsJSON       string
	EgressIDsJSON        string
	Enabled              bool
	Version              int64
	CreatedAt            string
	UpdatedAt            string
}

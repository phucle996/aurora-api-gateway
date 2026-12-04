package plugin

type UpsertRequest struct {
	ID      string         `json:"id,omitempty"`
	Kind    string         `json:"kind"`
	Config  map[string]any `json:"config,omitempty"`
	Enabled *bool          `json:"enabled,omitempty"`
}

type ToggleRequest struct {
	Enabled bool `json:"enabled"`
}

type Plugin struct {
	ID        string         `json:"id"`
	Kind      string         `json:"kind"`
	Phase     string         `json:"phase"`
	Config    map[string]any `json:"config"`
	ETPIDs    []string       `json:"etp_ids,omitempty"`
	Enabled   bool           `json:"enabled"`
	Version   int64          `json:"version"`
	CreatedAt string         `json:"created_at"`
	UpdatedAt string         `json:"updated_at"`
}

type record struct {
	ID         string
	Kind       string
	Phase      string
	ConfigJSON string
	ETPIDsJSON string
	Enabled    bool
	Version    int64
	CreatedAt  string
	UpdatedAt  string
}

package configops

import (
	"github.com/phucle996/aurora-api-gateway/control-plane/internal/etp"
	"github.com/phucle996/aurora-api-gateway/control-plane/internal/listener"
	"github.com/phucle996/aurora-api-gateway/control-plane/internal/plugin"
	"github.com/phucle996/aurora-api-gateway/control-plane/internal/route"
	"github.com/phucle996/aurora-api-gateway/control-plane/internal/ssl"
	"github.com/phucle996/aurora-api-gateway/control-plane/internal/upstream"
)

const ExportFormatVersion = 1

type ExportDocument struct {
	FormatVersion int                      `json:"format_version"`
	ExportedAt    string                   `json:"exported_at"`
	SSLs          []ssl.UpsertRequest      `json:"ssls"`
	Upstreams     []upstream.UpsertRequest `json:"upstreams"`
	ETPs          []etp.UpsertRequest      `json:"etps"`
	Listeners     []listener.UpsertRequest `json:"listeners"`
	Plugins       []plugin.UpsertRequest   `json:"plugins"`
	Routes        []route.UpsertRequest    `json:"routes"`
}

type ApplyRequest struct {
	FormatVersion int                      `json:"format_version,omitempty"`
	ExportedAt    string                   `json:"exported_at,omitempty"`
	Mode          string                   `json:"mode,omitempty"`
	SSLs          []ssl.UpsertRequest      `json:"ssls,omitempty"`
	Upstreams     []upstream.UpsertRequest `json:"upstreams,omitempty"`
	ETPs          []etp.UpsertRequest      `json:"etps,omitempty"`
	Listeners     []listener.UpsertRequest `json:"listeners,omitempty"`
	Plugins       []plugin.UpsertRequest   `json:"plugins,omitempty"`
	Routes        []route.UpsertRequest    `json:"routes,omitempty"`
}

type AppliedCounts struct {
	SSLs      int `json:"ssls"`
	Upstreams int `json:"upstreams"`
	ETPs      int `json:"etps"`
	Listeners int `json:"listeners"`
	Plugins   int `json:"plugins"`
	Routes    int `json:"routes"`
}

type ReleaseSummary struct {
	Generation uint64 `json:"generation"`
	Digest     string `json:"digest"`
	Summary    string `json:"summary"`
	CreatedAt  string `json:"created_at"`
}

type ApplyResponse struct {
	Mode    string          `json:"mode"`
	Applied AppliedCounts   `json:"applied"`
	Release *ReleaseSummary `json:"release,omitempty"`
}

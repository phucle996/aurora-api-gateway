package route

import (
	"fmt"
	"strings"

	"github.com/phucle996/aurora-api-gateway/control-plane/internal/platform/httpx"
)

const maxPluginsPerRoute = 32

type validatedInput struct {
	ID                   string
	Name                 string
	Host                 string
	Path                 string
	Priority             int32
	StripPath            bool
	WebSocket            bool
	MaxCompressBodyBytes uint32
	ListenerIDs          []string
	UpstreamID           string
	ExtraUpstreams       []string
	Ingress              []string
	Egress               []string
	Enabled              bool
}

func validateUpsert(id string, req UpsertRequest) (validatedInput, error) {
	if err := httpx.ValidateSlugID(id); err != nil {
		return validatedInput{}, err
	}

	host := strings.ToLower(strings.TrimSpace(req.Host))
	if host == "" {
		return validatedInput{}, httpx.Validation("missing_host", "host is required")
	}
	if host != "*" && strings.ContainsAny(host, " \t\r\n;{}'\"/\\") {
		return validatedInput{}, httpx.Validation("invalid_host", fmt.Sprintf("host %q contains disallowed characters", host))
	}

	path := strings.TrimSpace(req.Path)
	if path == "" {
		path = "/"
	}
	if !strings.HasPrefix(path, "/") {
		return validatedInput{}, httpx.Validation("invalid_path", "path must start with '/'")
	}
	for i := 0; i < len(path); i++ {
		b := path[i]
		if b <= 0x20 || b == 0x7f || b == ';' || b == '{' || b == '}' || b == '"' || b == '\'' || b == '\\' {
			return validatedInput{}, httpx.Validation("invalid_path", fmt.Sprintf("path %q contains disallowed character", path))
		}
	}

	listenerIDs, err := dedupOrderedIDs("listener_ids", req.ListenerIDs, 64)
	if err != nil {
		return validatedInput{}, err
	}

	upstreamID := strings.TrimSpace(req.UpstreamID)
	if upstreamID != "" {
		if err := httpx.ValidateSlugID(upstreamID); err != nil {
			return validatedInput{}, err
		}
	}

	extraUpstreams, err := dedupOrderedIDs("extra_upstreams", req.ExtraUpstreams, 32)
	if err != nil {
		return validatedInput{}, err
	}

	ingress, err := dedupOrderedIDs("ingress", req.Ingress, maxPluginsPerRoute)
	if err != nil {
		return validatedInput{}, err
	}

	egress, err := dedupOrderedIDs("egress", req.Egress, maxPluginsPerRoute)
	if err != nil {
		return validatedInput{}, err
	}

	name := strings.TrimSpace(req.Name)
	if name == "" {
		name = id
	}

	enabled := true
	if req.Enabled != nil {
		enabled = *req.Enabled
	}

	return validatedInput{
		ID:                   id,
		Name:                 name,
		Host:                 host,
		Path:                 path,
		Priority:             req.Priority,
		StripPath:            req.StripPath,
		WebSocket:            req.WebSocket,
		MaxCompressBodyBytes: req.MaxCompressBodyBytes,
		ListenerIDs:          listenerIDs,
		UpstreamID:           upstreamID,
		ExtraUpstreams:       extraUpstreams,
		Ingress:              ingress,
		Egress:               egress,
		Enabled:              enabled,
	}, nil
}

func dedupOrderedIDs(field string, raw []string, limit int) ([]string, error) {
	if len(raw) == 0 {
		return []string{}, nil
	}
	if len(raw) > limit {
		return nil, httpx.Validation("too_many_items", fmt.Sprintf("%s exceeds maximum of %d items", field, limit))
	}
	seen := make(map[string]struct{}, len(raw))
	out := make([]string, 0, len(raw))
	for _, s := range raw {
		id := strings.TrimSpace(s)
		if err := httpx.ValidateSlugID(id); err != nil {
			return nil, httpx.Validation("invalid_ref_id", fmt.Sprintf("%s contains invalid id %q", field, s))
		}
		if _, dup := seen[id]; dup {
			return nil, httpx.Validation("duplicate_ref_id", fmt.Sprintf("%s contains duplicate id %q", field, id))
		}
		seen[id] = struct{}{}
		out = append(out, id)
	}
	return out, nil
}

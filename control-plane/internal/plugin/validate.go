package plugin

import (
	"fmt"
	"sort"
	"strings"

	"github.com/phucle996/aurora-api-gateway/control-plane/internal/platform/httpx"
)

type validatedInput struct {
	ID              string
	Kind            string
	Phase           string
	Config          map[string]any
	ETPIDs          []string
	AllowedETPKinds []string
	Enabled         bool
}

func validateUpsert(id string, req UpsertRequest) (validatedInput, error) {
	if err := httpx.ValidateSlugID(id); err != nil {
		return validatedInput{}, err
	}

	kind := strings.TrimSpace(req.Kind)
	spec, ok := LookupKind(kind)
	if !ok {
		return validatedInput{}, httpx.Validation("unknown_plugin_kind", fmt.Sprintf("unknown plugin kind %q", kind))
	}

	cfg := req.Config
	if cfg == nil {
		cfg = map[string]any{}
	}

	if err := validateKindConfig(kind, cfg); err != nil {
		return validatedInput{}, err
	}

	etpIDs, err := extractETPIDs(spec, cfg)
	if err != nil {
		return validatedInput{}, err
	}

	enabled := true
	if req.Enabled != nil {
		enabled = *req.Enabled
	}

	return validatedInput{
		ID:              id,
		Kind:            kind,
		Phase:           spec.Phase,
		Config:          cfg,
		ETPIDs:          etpIDs,
		AllowedETPKinds: spec.AllowedETPKinds,
		Enabled:         enabled,
	}, nil
}

func extractETPIDs(spec KindSpec, cfg map[string]any) ([]string, error) {
	switch spec.ETPMode {
	case ETPNone:
		if raw, exists := cfg["etp_id"]; exists && raw != nil {
			return nil, httpx.Validation("unexpected_etp_id", fmt.Sprintf("plugin kind %q does not accept etp_id", spec.Kind))
		}
		return []string{}, nil

	case ETPRequired:
		raw, exists := cfg["etp_id"]
		if !exists || raw == nil {
			return nil, httpx.Validation("missing_etp_id", fmt.Sprintf("plugin kind %q requires config.etp_id", spec.Kind))
		}
		etpID, ok := raw.(string)
		if !ok || strings.TrimSpace(etpID) == "" {
			return nil, httpx.Validation("invalid_etp_id", fmt.Sprintf("plugin kind %q config.etp_id must be a non-empty string", spec.Kind))
		}
		etpID = strings.TrimSpace(etpID)
		if err := httpx.ValidateSlugID(etpID); err != nil {
			return nil, err
		}
		return []string{etpID}, nil

	case ETPTopLevel:
		raw, exists := cfg["etp_id"]
		if !exists || raw == nil {
			return []string{}, nil
		}
		etpID, ok := raw.(string)
		if !ok || strings.TrimSpace(etpID) == "" {
			return nil, httpx.Validation("invalid_etp_id", "config.etp_id must be a non-empty string or omitted")
		}
		etpID = strings.TrimSpace(etpID)
		if err := httpx.ValidateSlugID(etpID); err != nil {
			return nil, err
		}
		return []string{etpID}, nil

	case ETPTargets:
		rawTargets, exists := cfg["targets"]
		if !exists || rawTargets == nil {
			return []string{}, nil
		}
		arr, ok := rawTargets.([]any)
		if !ok {
			return nil, httpx.Validation("invalid_targets", "config.targets must be an array")
		}
		seen := make(map[string]struct{}, len(arr))
		out := make([]string, 0, len(arr))
		for i, item := range arr {
			obj, ok := item.(map[string]any)
			if !ok {
				return nil, httpx.Validation("invalid_target", fmt.Sprintf("config.targets[%d] must be an object", i))
			}
			rawID, has := obj["etp_id"]
			if !has || rawID == nil {
				continue
			}
			etpID, ok := rawID.(string)
			if !ok || strings.TrimSpace(etpID) == "" {
				return nil, httpx.Validation("invalid_etp_id", fmt.Sprintf("config.targets[%d].etp_id must be a non-empty string", i))
			}
			etpID = strings.TrimSpace(etpID)
			if err := httpx.ValidateSlugID(etpID); err != nil {
				return nil, err
			}
			if _, dup := seen[etpID]; !dup {
				seen[etpID] = struct{}{}
				out = append(out, etpID)
			}
		}
		sort.Strings(out)
		return out, nil

	default:
		return []string{}, nil
	}
}

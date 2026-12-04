package changeops

import (
	"bytes"
	"encoding/json"
	"sort"

	"github.com/phucle996/aurora-api-gateway/control-plane/internal/configops"
)

func computeDiff(mode string, live *configops.ExportDocument, proposed configops.ApplyRequest) DiffSummary {
	summary := DiffSummary{Items: make([]DiffItem, 0)}
	if live == nil {
		return summary
	}

	diffSection(&summary, "ssls", mode,
		indexByID(live.SSLs, func(x any) (string, any) {
			m := toMap(x)
			delete(m, "key_pem")
			return strField(m, "id"), m
		}),
		indexByID(proposed.SSLs, func(x any) (string, any) {
			m := toMap(x)
			if strField(m, "key_pem") == "" {
				delete(m, "key_pem")
			}
			return strField(m, "id"), m
		}),
	)

	diffSection(&summary, "upstreams", mode, indexSimple(live.Upstreams), indexSimple(proposed.Upstreams))
	diffSection(&summary, "etps", mode, indexSimple(live.ETPs), indexSimple(proposed.ETPs))
	diffSection(&summary, "listeners", mode, indexSimple(live.Listeners), indexSimple(proposed.Listeners))
	diffSection(&summary, "plugins", mode, indexSimple(live.Plugins), indexSimple(proposed.Plugins))
	diffSection(&summary, "routes", mode, indexSimple(live.Routes), indexSimple(proposed.Routes))

	return summary
}

func indexSimple[T any](items []T) map[string]json.RawMessage {
	return indexByID(items, func(x any) (string, any) {
		m := toMap(x)
		return strField(m, "id"), m
	})
}

func indexByID[T any](items []T, normalize func(any) (string, any)) map[string]json.RawMessage {
	out := make(map[string]json.RawMessage, len(items))
	for _, it := range items {
		id, val := normalize(it)
		if id == "" {
			continue
		}
		b, err := json.Marshal(val)
		if err != nil {
			continue
		}
		out[id] = b
	}
	return out
}

func diffSection(sum *DiffSummary, resource, mode string, liveMap, propMap map[string]json.RawMessage) {
	allIDs := make([]string, 0, len(liveMap)+len(propMap))
	seen := make(map[string]struct{}, len(liveMap)+len(propMap))
	for id := range liveMap {
		seen[id] = struct{}{}
		allIDs = append(allIDs, id)
	}
	for id := range propMap {
		if _, ok := seen[id]; !ok {
			allIDs = append(allIDs, id)
		}
	}
	sort.Strings(allIDs)

	for _, id := range allIDs {
		before, inLive := liveMap[id]
		after, inProp := propMap[id]
		switch {
		case !inLive && inProp:
			sum.Added++
			sum.Items = append(sum.Items, DiffItem{Resource: resource, ID: id, Action: "added", After: after})
		case inLive && inProp:
			if !bytes.Equal(before, after) {
				sum.Modified++
				sum.Items = append(sum.Items, DiffItem{Resource: resource, ID: id, Action: "modified", Before: before, After: after})
			}
		case inLive && !inProp && mode == "replace":
			sum.Removed++
			sum.Items = append(sum.Items, DiffItem{Resource: resource, ID: id, Action: "removed", Before: before})
		}
	}
}

func toMap(v any) map[string]any {
	b, _ := json.Marshal(v)
	m := map[string]any{}
	_ = json.Unmarshal(b, &m)
	return m
}

func strField(m map[string]any, k string) string {
	v, _ := m[k].(string)
	return v
}

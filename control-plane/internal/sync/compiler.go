package sync

import (
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"fmt"
	"sort"
	"strings"
)

type CompileSummary struct {
	Listeners         int      `json:"listeners"`
	Certificates      int      `json:"certificates"`
	Upstreams         int      `json:"upstreams"`
	ETPs              int      `json:"etps"`
	IngressPlugins    int      `json:"ingress_plugins"`
	EgressPlugins     int      `json:"egress_plugins"`
	BackgroundPlugins int      `json:"background_plugins"`
	Routes            int      `json:"routes"`
	L4Services        int      `json:"l4_services"`
	Warnings          []string `json:"warnings,omitempty"`
}

type compiledDraft struct {
	Doc           SpecV5
	ContentDigest string
	SummaryText   string
	Summary       CompileSummary
}

func compileSnapshot(snap *snapshot) (*compiledDraft, error) {
	doc := SpecV5{
		Version: SpecSchemaVersion,
	}
	var warnings []string

	// 1. Certificates
	activeSSLs := make(map[string]struct{}, len(snap.SSLs))
	for _, s := range snap.SSLs {
		activeSSLs[s.ID] = struct{}{}
		snis := make([]string, 0)
		_ = json.Unmarshal([]byte(s.SNIsJSON), &snis)
		if snis == nil {
			snis = []string{}
		}
		depth := s.VerifyDepth
		if depth == 0 {
			depth = 1
		}
		doc.Certificates = append(doc.Certificates, CertificateSpec{
			ID:          s.ID,
			Name:        s.Name,
			SNIs:        snis,
			CertPEM:     s.CertPEM,
			KeyPEM:      s.KeyPEM,
			MTLSEnabled: s.MTLSEnabled,
			ClientCAPEM: s.ClientCAPEM,
			VerifyDepth: depth,
		})
	}

	// 2. Upstreams (indexed for both L7 and L4)
	type parsedUpstream struct {
		row       upstreamRow
		servers   []UpstreamServerSpec
		originTLS *OriginTLSSpec
	}
	activeUpstreams := make(map[string]parsedUpstream, len(snap.Upstreams))
	for _, u := range snap.Upstreams {
		var servers []UpstreamServerSpec
		if err := json.Unmarshal([]byte(u.ServersJSON), &servers); err != nil {
			return nil, fmt.Errorf("decode servers for upstream %q: %w", u.ID, err)
		}
		if len(servers) == 0 {
			warnings = append(warnings, fmt.Sprintf("upstream %q skipped: no servers", u.ID))
			continue
		}
		var otls *OriginTLSSpec
		if u.OriginTLSJSON != "" && u.OriginTLSJSON != "{}" {
			var parsed OriginTLSSpec
			if err := json.Unmarshal([]byte(u.OriginTLSJSON), &parsed); err == nil && parsed.Enabled {
				otls = &parsed
			}
		}
		activeUpstreams[u.ID] = parsedUpstream{row: u, servers: servers, originTLS: otls}
		doc.Upstreams = append(doc.Upstreams, UpstreamSpec{
			Name:      u.ID,
			Algorithm: u.Algorithm,
			Keepalive: u.Keepalive,
			Servers:   servers,
		})
	}

	// 3. ETPs
	activeETPs := make(map[string]struct{}, len(snap.ETPs))
	for _, e := range snap.ETPs {
		var pool ETPPoolSpec
		if err := json.Unmarshal([]byte(e.PoolJSON), &pool); err != nil {
			return nil, fmt.Errorf("decode pool for etp %q: %w", e.ID, err)
		}
		var tlsCfg *ETPTLSSpec
		if e.TLSJSON != nil && *e.TLSJSON != "" {
			var parsed ETPTLSSpec
			if err := json.Unmarshal([]byte(*e.TLSJSON), &parsed); err != nil {
				return nil, fmt.Errorf("decode tls for etp %q: %w", e.ID, err)
			}
			tlsCfg = &parsed
		}
		settings := map[string]any{}
		if err := json.Unmarshal([]byte(e.SettingsJSON), &settings); err != nil {
			return nil, fmt.Errorf("decode settings for etp %q: %w", e.ID, err)
		}
		if settings == nil {
			settings = map[string]any{}
		}
		activeETPs[e.ID] = struct{}{}
		doc.ETPs = append(doc.ETPs, ETPEntrySpec{
			ID:       e.ID,
			Kind:     e.Kind,
			Security: e.Security,
			Pool:     pool,
			TLS:      tlsCfg,
			Settings: settings,
		})
	}

	// 4. Plugins (partitioned by phase; skip plugins referencing disabled ETPs)
	activeIngress := make(map[string]struct{})
	activeEgress := make(map[string]struct{})
	for _, p := range snap.Plugins {
		var etpIDs []string
		_ = json.Unmarshal([]byte(p.ETPIDsJSON), &etpIDs)
		missingETP := ""
		for _, eid := range etpIDs {
			if _, ok := activeETPs[eid]; !ok {
				missingETP = eid
				break
			}
		}
		if missingETP != "" {
			warnings = append(warnings, fmt.Sprintf("plugin %q skipped: referenced etp %q is disabled", p.ID, missingETP))
			continue
		}
		cfg := map[string]any{}
		if err := json.Unmarshal([]byte(p.ConfigJSON), &cfg); err != nil {
			return nil, fmt.Errorf("decode config for plugin %q: %w", p.ID, err)
		}
		if cfg == nil {
			cfg = map[string]any{}
		}
		entry := PluginEntrySpec{
			ID:     p.ID,
			Kind:   p.Kind,
			Config: cfg,
		}
		switch p.Phase {
		case "ingress":
			activeIngress[p.ID] = struct{}{}
			doc.IngressPlugins = append(doc.IngressPlugins, entry)
		case "egress":
			activeEgress[p.ID] = struct{}{}
			doc.EgressPlugins = append(doc.EgressPlugins, entry)
		case "background":
			doc.BackgroundPlugins = append(doc.BackgroundPlugins, entry)
		}
	}

	// 5. Listeners (L7 -> spec.Listeners; L4 -> spec.L4)
	activeL7Listeners := make(map[string]struct{})
	var l4Services []L4ServiceSpec
	l4UpstreamProto := make(map[string]string)

	for _, l := range snap.Listeners {
		if l.Protocol == "http" || l.Protocol == "https" {
			defaultSSL := l.DefaultSSLID
			if defaultSSL != "" {
				if _, ok := activeSSLs[defaultSSL]; !ok {
					warnings = append(warnings, fmt.Sprintf("listener %q: default_ssl_id %q is disabled, clearing", l.ID, defaultSSL))
					defaultSSL = ""
				}
			}
			activeL7Listeners[l.ID] = struct{}{}
			doc.Listeners = append(doc.Listeners, ListenerSpec{
				ID:            l.ID,
				Bind:          l.Bind,
				Port:          l.Port,
				Protocol:      l.Protocol,
				HTTP1:         l.HTTP1,
				HTTP2:         l.HTTP2,
				HTTP3:         l.HTTP3,
				ProxyProtocol: l.ProxyProtocol,
				DefaultSSLID:  defaultSSL,
			})
			continue
		}

		// L4 listener (tcp | udp)
		var acls []L4ACLRuleSpec
		if l.ACLJSON != "" && l.ACLJSON != "[]" {
			if err := json.Unmarshal([]byte(l.ACLJSON), &acls); err != nil {
				return nil, fmt.Errorf("decode acl for listener %q: %w", l.ID, err)
			}
		}
		sort.Slice(acls, func(i, j int) bool {
			return acls[i].Priority > acls[j].Priority
		})

		if l.ForwardTargetType == "upstream" {
			if _, ok := activeUpstreams[l.UpstreamID]; !ok {
				warnings = append(warnings, fmt.Sprintf("l4 listener %q skipped: upstream %q is disabled", l.ID, l.UpstreamID))
				continue
			}
			l4UpstreamProto[l.UpstreamID] = l.Protocol
		}

		l4Services = append(l4Services, L4ServiceSpec{
			Name:                l.ID,
			Protocol:            l.Protocol,
			Bind:                l.Bind,
			ListenPort:          l.Port,
			ProxyProtocol:       l.ProxyProtocol && l.Protocol == "tcp",
			ForwardTargetType:   l.ForwardTargetType,
			Upstream:            l.UpstreamID,
			Endpoint:            l.DirectEndpoint,
			ACL:                 acls,
			ProxyTimeout:        l.ProxyTimeout,
			ProxyConnectTimeout: l.ProxyConnectTimeout,
			Enabled:             true,
		})
	}

	if len(l4Services) > 0 {
		l4UpIDs := make([]string, 0, len(l4UpstreamProto))
		for id := range l4UpstreamProto {
			l4UpIDs = append(l4UpIDs, id)
		}
		sort.Strings(l4UpIDs)

		l4Upstreams := make([]L4UpstreamSpec, 0, len(l4UpIDs))
		for _, id := range l4UpIDs {
			pu := activeUpstreams[id]
			srvs := make([]L4ServerSpec, 0, len(pu.servers))
			for _, s := range pu.servers {
				srvs = append(srvs, L4ServerSpec{
					Addr:        s.Addr,
					Weight:      s.Weight,
					MaxFails:    s.MaxFails,
					FailTimeout: s.FailTimeout,
					Backup:      s.Backup,
				})
			}
			l4Upstreams = append(l4Upstreams, L4UpstreamSpec{
				Name:      id,
				Protocol:  l4UpstreamProto[id],
				Algorithm: pu.row.Algorithm,
				Servers:   srvs,
			})
		}
		doc.L4 = &L4Spec{
			Upstreams: l4Upstreams,
			Services:  l4Services,
		}
	}

	// 6. Routes -> both spec.Routing.Domains (NGINX materialize) and spec.Routes (SHM bundle)
	domainMap := make(map[string][]LocationRoutingSpec)
	domainOrder := make([]string, 0)

	for _, rt := range snap.Routes {
		host := strings.ToLower(strings.TrimSpace(rt.Host))
		if host == "" {
			continue
		}

		var rawListeners, rawExtras, rawIngress, rawEgress []string
		_ = json.Unmarshal([]byte(rt.ListenerIDsJSON), &rawListeners)
		_ = json.Unmarshal([]byte(rt.ExtraUpstreamsJSON), &rawExtras)
		_ = json.Unmarshal([]byte(rt.IngressIDsJSON), &rawIngress)
		_ = json.Unmarshal([]byte(rt.EgressIDsJSON), &rawEgress)

		listenerIDs := make([]string, 0, len(rawListeners))
		for _, lid := range rawListeners {
			if _, ok := activeL7Listeners[lid]; ok {
				listenerIDs = append(listenerIDs, lid)
			} else {
				warnings = append(warnings, fmt.Sprintf("route %q: listener %q is disabled, omitted", rt.ID, lid))
			}
		}

		primaryUpstream := ""
		var originTLS *OriginTLSSpec
		if rt.UpstreamID != "" {
			if pu, ok := activeUpstreams[rt.UpstreamID]; ok {
				primaryUpstream = rt.UpstreamID
				originTLS = pu.originTLS
			} else {
				warnings = append(warnings, fmt.Sprintf("route %q: upstream %q is disabled", rt.ID, rt.UpstreamID))
			}
		}

		routeUpstreams := make([]string, 0, 1+len(rawExtras))
		seenUp := make(map[string]struct{}, 1+len(rawExtras))
		if primaryUpstream != "" {
			routeUpstreams = append(routeUpstreams, primaryUpstream)
			seenUp[primaryUpstream] = struct{}{}
		}
		for _, uid := range rawExtras {
			if _, ok := activeUpstreams[uid]; !ok {
				warnings = append(warnings, fmt.Sprintf("route %q: extra_upstream %q is disabled, omitted", rt.ID, uid))
				continue
			}
			if _, dup := seenUp[uid]; !dup {
				seenUp[uid] = struct{}{}
				routeUpstreams = append(routeUpstreams, uid)
			}
		}

		ingressIDs := make([]string, 0, len(rawIngress))
		for _, pid := range rawIngress {
			if _, ok := activeIngress[pid]; ok {
				ingressIDs = append(ingressIDs, pid)
			} else {
				warnings = append(warnings, fmt.Sprintf("route %q: ingress plugin %q is disabled, omitted", rt.ID, pid))
			}
		}

		egressIDs := make([]string, 0, len(rawEgress))
		for _, pid := range rawEgress {
			if _, ok := activeEgress[pid]; ok {
				egressIDs = append(egressIDs, pid)
			} else {
				warnings = append(warnings, fmt.Sprintf("route %q: egress plugin %q is disabled, omitted", rt.ID, pid))
			}
		}

		if _, exists := domainMap[host]; !exists {
			domainOrder = append(domainOrder, host)
		}
		domainMap[host] = append(domainMap[host], LocationRoutingSpec{
			Name:                 rt.ID,
			Path:                 rt.Path,
			Upstream:             primaryUpstream,
			StripPath:            rt.StripPath,
			WebSocket:            rt.WebSocket,
			Priority:             rt.Priority,
			ListenerIDs:          listenerIDs,
			Ingress:              ingressIDs,
			Egress:               egressIDs,
			MaxCompressBodyBytes: rt.MaxCompressBodyBytes,
			OriginTLS:            originTLS,
		})

		doc.Routes = append(doc.Routes, RoutePlanSpec{
			Name:                 rt.ID,
			Host:                 host,
			PathPrefix:           rt.Path,
			Ingress:              ingressIDs,
			Egress:               egressIDs,
			Upstreams:            routeUpstreams,
			MaxCompressBodyBytes: rt.MaxCompressBodyBytes,
		})
	}

	sort.Strings(domainOrder)
	for _, host := range domainOrder {
		doc.Routing.Domains = append(doc.Routing.Domains, DomainRoutingSpec{
			Host:      host,
			Locations: domainMap[host],
		})
	}

	// Content digest excludes release_id / generation so idempotent reconciles never churn releases.
	canonicalBytes, err := json.Marshal(doc)
	if err != nil {
		return nil, fmt.Errorf("marshal canonical draft: %w", err)
	}
	sum := sha256.Sum256(canonicalBytes)
	contentDigest := hex.EncodeToString(sum[:])

	summary := CompileSummary{
		Listeners:         len(doc.Listeners),
		Certificates:      len(doc.Certificates),
		Upstreams:         len(doc.Upstreams),
		ETPs:              len(doc.ETPs),
		IngressPlugins:    len(doc.IngressPlugins),
		EgressPlugins:     len(doc.EgressPlugins),
		BackgroundPlugins: len(doc.BackgroundPlugins),
		Routes:            len(doc.Routes),
		L4Services:        len(l4Services),
		Warnings:          warnings,
	}
	summaryText := fmt.Sprintf(
		"listeners=%d ssls=%d upstreams=%d etps=%d plugins=%d/%d/%d routes=%d l4=%d",
		summary.Listeners, summary.Certificates, summary.Upstreams, summary.ETPs,
		summary.IngressPlugins, summary.EgressPlugins, summary.BackgroundPlugins,
		summary.Routes, summary.L4Services,
	)

	return &compiledDraft{
		Doc:           doc,
		ContentDigest: contentDigest,
		SummaryText:   summaryText,
		Summary:       summary,
	}, nil
}

func renderFinalSpec(doc SpecV5, generation uint64) (string, string, error) {
	doc.ReleaseID = generation
	doc.Generation = generation
	raw, err := json.MarshalIndent(doc, "", "  ")
	if err != nil {
		return "", "", fmt.Errorf("marshal final spec v5: %w", err)
	}
	sum := sha256.Sum256(raw)
	return string(raw), hex.EncodeToString(sum[:]), nil
}

package listener

import (
	"fmt"
	"net"
	"net/netip"
	"regexp"
	"sort"
	"strconv"
	"strings"

	"github.com/phucle996/aurora-api-gateway/control-plane/internal/platform/httpx"
)

var reDuration = regexp.MustCompile(`^[0-9]+(ms|s|m|h)$`)

type validatedInput struct {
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
	ACL                 []ACLRule
	ProxyTimeout        string
	ProxyConnectTimeout string
	Enabled             bool
}

func validateUpsert(id string, req UpsertRequest) (validatedInput, error) {
	if err := httpx.ValidateSlugID(id); err != nil {
		return validatedInput{}, err
	}

	bind := strings.TrimSpace(req.Bind)
	if bind == "" {
		bind = "0.0.0.0"
	}
	if net.ParseIP(bind) == nil {
		return validatedInput{}, httpx.Validation("invalid_bind", fmt.Sprintf("bind %q must be a valid IPv4 or IPv6 address", bind))
	}

	if req.Port < 1 || req.Port > 65535 {
		return validatedInput{}, httpx.Validation("invalid_port", "port must be between 1 and 65535")
	}

	proto := strings.ToLower(strings.TrimSpace(req.Protocol))
	switch proto {
	case "http", "https", "tcp", "udp":
	default:
		return validatedInput{}, httpx.Validation("invalid_protocol", "protocol must be http, https, tcp, or udp")
	}

	name := strings.TrimSpace(req.Name)
	if name == "" {
		name = id
	}

	enabled := true
	if req.Enabled != nil {
		enabled = *req.Enabled
	}

	out := validatedInput{
		ID:            id,
		Name:          name,
		Bind:          bind,
		Port:          req.Port,
		Protocol:      proto,
		ProxyProtocol: req.ProxyProtocol,
		ACL:           []ACLRule{},
		Enabled:       enabled,
	}

	if proto == "http" || proto == "https" {
		if req.ForwardTargetType != "" || req.UpstreamID != "" || req.DirectEndpoint != "" || len(req.ACL) > 0 {
			return validatedInput{}, httpx.Validation("invalid_l7_fields", "L7 http/https listener cannot configure L4 forward_target_type, upstream_id, direct_endpoint, or acl")
		}
		if proto == "http" {
			if req.HTTP3 != nil && *req.HTTP3 {
				return validatedInput{}, httpx.Validation("invalid_http3", "http3 requires protocol='https'")
			}
			if strings.TrimSpace(req.DefaultSSLID) != "" {
				return validatedInput{}, httpx.Validation("invalid_default_ssl", "default_ssl_id is only allowed when protocol='https'")
			}
			out.HTTP1 = true
			if req.HTTP1 != nil {
				out.HTTP1 = *req.HTTP1
			}
			out.HTTP2 = req.HTTP2 != nil && *req.HTTP2
			if !out.HTTP1 && !out.HTTP2 {
				return validatedInput{}, httpx.Validation("missing_http_version", "L7 http listener must enable at least one of http1 or http2")
			}
		} else {
			out.HTTP1 = true
			if req.HTTP1 != nil {
				out.HTTP1 = *req.HTTP1
			}
			out.HTTP2 = true
			if req.HTTP2 != nil {
				out.HTTP2 = *req.HTTP2
			}
			out.HTTP3 = req.HTTP3 != nil && *req.HTTP3
			if !out.HTTP1 && !out.HTTP2 && !out.HTTP3 {
				return validatedInput{}, httpx.Validation("missing_http_version", "L7 https listener must enable at least one of http1, http2, or http3")
			}
			out.DefaultSSLID = strings.TrimSpace(req.DefaultSSLID)
			if out.DefaultSSLID != "" {
				if err := httpx.ValidateSlugID(out.DefaultSSLID); err != nil {
					return validatedInput{}, err
				}
			}
		}
		return out, nil
	}

	if (req.HTTP1 != nil && *req.HTTP1) || (req.HTTP2 != nil && *req.HTTP2) || (req.HTTP3 != nil && *req.HTTP3) || strings.TrimSpace(req.DefaultSSLID) != "" {
		return validatedInput{}, httpx.Validation("invalid_l4_fields", "L4 tcp/udp listener cannot configure http1, http2, http3, or default_ssl_id")
	}
	if proto == "udp" && req.ProxyProtocol {
		return validatedInput{}, httpx.Validation("invalid_proxy_protocol", "proxy_protocol is not supported on UDP listeners")
	}

	ft := strings.ToLower(strings.TrimSpace(req.ForwardTargetType))
	upID := strings.TrimSpace(req.UpstreamID)
	ep := strings.TrimSpace(req.DirectEndpoint)
	if ft == "" {
		if ep != "" && upID == "" {
			ft = "endpoint"
		} else {
			ft = "upstream"
		}
	}
	switch ft {
	case "upstream":
		if upID == "" {
			return validatedInput{}, httpx.Validation("missing_upstream_id", "L4 listener with forward_target_type='upstream' requires upstream_id")
		}
		if err := httpx.ValidateSlugID(upID); err != nil {
			return validatedInput{}, err
		}
		ep = ""
	case "endpoint":
		if err := validateEndpoint(ep); err != nil {
			return validatedInput{}, httpx.Validation("invalid_direct_endpoint", err.Error())
		}
		upID = ""
	default:
		return validatedInput{}, httpx.Validation("invalid_forward_target_type", "forward_target_type must be upstream or endpoint")
	}

	acls, err := validateACL(req.ACL)
	if err != nil {
		return validatedInput{}, err
	}

	pt := strings.TrimSpace(req.ProxyTimeout)
	if pt != "" && !reDuration.MatchString(pt) {
		return validatedInput{}, httpx.Validation("invalid_proxy_timeout", "proxy_timeout must match ^[0-9]+(ms|s|m|h)$")
	}
	pct := strings.TrimSpace(req.ProxyConnectTimeout)
	if pct != "" && !reDuration.MatchString(pct) {
		return validatedInput{}, httpx.Validation("invalid_proxy_connect_timeout", "proxy_connect_timeout must match ^[0-9]+(ms|s|m|h)$")
	}

	out.ForwardTargetType = ft
	out.UpstreamID = upID
	out.DirectEndpoint = ep
	out.ACL = acls
	out.ProxyTimeout = pt
	out.ProxyConnectTimeout = pct
	return out, nil
}

func validateEndpoint(ep string) error {
	if ep == "" || strings.ContainsAny(ep, " \t\r\n;{}'\"/\\") {
		return fmt.Errorf("invalid direct_endpoint %q", ep)
	}
	host, portStr, err := net.SplitHostPort(ep)
	if err != nil || host == "" {
		return fmt.Errorf("direct_endpoint %q must be host:port", ep)
	}
	port, err := strconv.Atoi(portStr)
	if err != nil || port < 1 || port > 65535 {
		return fmt.Errorf("direct_endpoint port %q must be 1..65535", portStr)
	}
	return nil
}

func validateACL(rules []ACLRule) ([]ACLRule, error) {
	if len(rules) == 0 {
		return []ACLRule{}, nil
	}
	out := make([]ACLRule, 0, len(rules))
	seenPrio := make(map[uint32]struct{}, len(rules))
	for i, r := range rules {
		action := strings.ToLower(strings.TrimSpace(r.Action))
		if action != "allow" && action != "deny" {
			return nil, httpx.Validation("invalid_acl_action", fmt.Sprintf("acl[%d].action must be allow or deny", i))
		}
		if r.Priority < 1 || r.Priority > 1_000_000 {
			return nil, httpx.Validation("invalid_acl_priority", fmt.Sprintf("acl[%d].priority must be 1..1000000", i))
		}
		if _, dup := seenPrio[r.Priority]; dup {
			return nil, httpx.Validation("duplicate_acl_priority", fmt.Sprintf("duplicate acl priority %d", r.Priority))
		}
		seenPrio[r.Priority] = struct{}{}

		rawCIDR := strings.TrimSpace(r.CIDR)
		var normalized string
		if pfx, err := netip.ParsePrefix(rawCIDR); err == nil {
			normalized = pfx.Masked().String()
		} else if addr, err := netip.ParseAddr(rawCIDR); err == nil {
			normalized = netip.PrefixFrom(addr, addr.BitLen()).String()
		} else {
			return nil, httpx.Validation("invalid_acl_cidr", fmt.Sprintf("acl[%d].cidr %q must be a valid IP or CIDR", i, r.CIDR))
		}

		out = append(out, ACLRule{
			CIDR:     normalized,
			Action:   action,
			Priority: r.Priority,
		})
	}
	sort.Slice(out, func(i, j int) bool {
		return out[i].Priority > out[j].Priority
	})
	return out, nil
}

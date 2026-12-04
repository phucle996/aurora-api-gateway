package upstream

import (
	"crypto/tls"
	"crypto/x509"
	"encoding/pem"
	"fmt"
	"net"
	"regexp"
	"strconv"
	"strings"

	"github.com/phucle996/aurora-api-gateway/control-plane/internal/platform/httpx"
)

var (
	reUpstreamID = regexp.MustCompile(`^[a-z0-9][a-z0-9_-]{0,63}$`)
	reDuration   = regexp.MustCompile(`^[0-9]+(ms|s|m|h)$`)
)

type validatedInput struct {
	ID        string
	Name      string
	Algorithm string
	Keepalive int
	Servers   []Server
	OriginTLS *OriginTLS
	Enabled   bool
}

func validateUpsert(id string, req UpsertRequest) (validatedInput, error) {
	if !reUpstreamID.MatchString(id) {
		return validatedInput{}, httpx.Validation("invalid_id", "upstream id must match ^[a-z0-9][a-z0-9_-]{0,63}$")
	}

	algo := strings.TrimSpace(req.Algorithm)
	if algo == "" {
		algo = "round_robin"
	}
	switch algo {
	case "round_robin", "least_conn", "ip_hash":
	default:
		return validatedInput{}, httpx.Validation("invalid_algorithm", "algorithm must be round_robin, least_conn, or ip_hash")
	}

	keepalive := 32
	if req.Keepalive != nil {
		if *req.Keepalive < 0 || *req.Keepalive > 65535 {
			return validatedInput{}, httpx.Validation("invalid_keepalive", "keepalive must be between 0 and 65535")
		}
		keepalive = *req.Keepalive
	}

	if len(req.Servers) == 0 {
		return validatedInput{}, httpx.Validation("missing_servers", "at least one upstream server is required")
	}

	servers := make([]Server, 0, len(req.Servers))
	seen := make(map[string]struct{}, len(req.Servers))
	for i, s := range req.Servers {
		addr := strings.TrimSpace(s.Addr)
		if err := validateHostPort(addr); err != nil {
			return validatedInput{}, httpx.Validation("invalid_server_addr", fmt.Sprintf("servers[%d].addr: %v", i, err))
		}
		if _, dup := seen[addr]; dup {
			return validatedInput{}, httpx.Validation("duplicate_server", fmt.Sprintf("duplicate server address %q", addr))
		}
		seen[addr] = struct{}{}

		weight := s.Weight
		if weight == 0 {
			weight = 1
		}
		if weight < 1 || weight > 10000 {
			return validatedInput{}, httpx.Validation("invalid_weight", fmt.Sprintf("servers[%d].weight must be 1..10000", i))
		}
		if s.MaxFails < 0 || s.MaxFails > 10000 {
			return validatedInput{}, httpx.Validation("invalid_max_fails", fmt.Sprintf("servers[%d].max_fails must be 0..10000", i))
		}
		ft := strings.TrimSpace(s.FailTimeout)
		if ft != "" && !reDuration.MatchString(ft) {
			return validatedInput{}, httpx.Validation("invalid_fail_timeout", fmt.Sprintf("servers[%d].fail_timeout %q must match ^[0-9]+(ms|s|m|h)$", i, ft))
		}

		servers = append(servers, Server{
			Addr:        addr,
			Weight:      weight,
			MaxFails:    s.MaxFails,
			FailTimeout: ft,
			Backup:      s.Backup,
		})
	}

	var otls *OriginTLS
	if req.OriginTLS != nil && req.OriginTLS.Enabled {
		cleaned, err := validateOriginTLS(*req.OriginTLS)
		if err != nil {
			return validatedInput{}, err
		}
		otls = &cleaned
	}

	enabled := true
	if req.Enabled != nil {
		enabled = *req.Enabled
	}

	name := strings.TrimSpace(req.Name)
	if name == "" {
		name = id
	}

	return validatedInput{
		ID:        id,
		Name:      name,
		Algorithm: algo,
		Keepalive: keepalive,
		Servers:   servers,
		OriginTLS: otls,
		Enabled:   enabled,
	}, nil
}

func validateHostPort(addr string) error {
	if addr == "" || strings.ContainsAny(addr, " \t\r\n;{}'\"/\\") {
		return fmt.Errorf("invalid address %q", addr)
	}
	host, portStr, err := net.SplitHostPort(addr)
	if err != nil {
		return fmt.Errorf("must be host:port (%v)", err)
	}
	if host == "" {
		return fmt.Errorf("host cannot be empty")
	}
	port, err := strconv.Atoi(portStr)
	if err != nil || port < 1 || port > 65535 {
		return fmt.Errorf("port %q must be 1..65535", portStr)
	}
	return nil
}

func validateOriginTLS(in OriginTLS) (OriginTLS, error) {
	out := OriginTLS{
		Enabled:    true,
		VerifyCert: in.VerifyCert,
		SNIHost:    strings.TrimSpace(in.SNIHost),
		CACert:     strings.TrimSpace(in.CACert),
		MTLS:       in.MTLS,
		ClientCert: strings.TrimSpace(in.ClientCert),
		ClientKey:  strings.TrimSpace(in.ClientKey),
	}
	if out.SNIHost != "" {
		if err := httpx.ValidateNginxToken("origin_tls.sni_host", out.SNIHost); err != nil {
			return OriginTLS{}, err
		}
	}
	if out.CACert != "" {
		blk, _ := pem.Decode([]byte(out.CACert))
		if blk == nil || blk.Type != "CERTIFICATE" {
			return OriginTLS{}, httpx.Validation("invalid_ca_cert", "origin_tls.ca_cert must be a PEM certificate")
		}
		if _, err := x509.ParseCertificate(blk.Bytes); err != nil {
			return OriginTLS{}, httpx.Validation("invalid_ca_cert", fmt.Sprintf("invalid origin_tls.ca_cert: %v", err))
		}
	}
	if out.MTLS {
		if out.ClientCert == "" || out.ClientKey == "" {
			return OriginTLS{}, httpx.Validation("missing_origin_mtls", "origin_tls.client_cert and client_key are required when mtls is true")
		}
		if _, err := tls.X509KeyPair([]byte(out.ClientCert), []byte(out.ClientKey)); err != nil {
			return OriginTLS{}, httpx.Validation("invalid_origin_mtls", fmt.Sprintf("origin_tls client keypair invalid: %v", err))
		}
	}
	return out, nil
}

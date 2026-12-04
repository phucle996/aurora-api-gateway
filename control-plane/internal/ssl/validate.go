package ssl

import (
	"crypto/tls"
	"crypto/x509"
	"encoding/pem"
	"fmt"
	"sort"
	"strings"

	"github.com/phucle996/aurora-api-gateway/control-plane/internal/platform/httpx"
)

type validatedInput struct {
	ID          string
	Name        string
	SNIs        []string
	CertPEM     string
	KeyPEM      string
	MTLSEnabled bool
	ClientCAPEM string
	VerifyDepth int
	Enabled     bool
}

func validateUpsert(id string, req UpsertRequest, existingKeyPEM string) (validatedInput, error) {
	if err := httpx.ValidateSlugID(id); err != nil {
		return validatedInput{}, err
	}

	certPEM := strings.TrimSpace(req.CertPEM)
	if certPEM == "" {
		return validatedInput{}, httpx.Validation("missing_cert_pem", "cert_pem is required")
	}

	keyPEM := strings.TrimSpace(req.KeyPEM)
	if keyPEM == "" {
		keyPEM = strings.TrimSpace(existingKeyPEM)
	}
	if keyPEM == "" {
		return validatedInput{}, httpx.Validation("missing_key_pem", "key_pem is required")
	}

	pair, err := tls.X509KeyPair([]byte(certPEM), []byte(keyPEM))
	if err != nil {
		return validatedInput{}, httpx.Validation("invalid_key_pair", fmt.Sprintf("cert_pem/key_pem pair invalid: %v", err))
	}

	leaf, err := x509.ParseCertificate(pair.Certificate[0])
	if err != nil {
		return validatedInput{}, httpx.Validation("invalid_cert_pem", fmt.Sprintf("parse leaf certificate: %v", err))
	}

	snis, err := normalizeSNIs(req.SNIs, leaf.DNSNames)
	if err != nil {
		return validatedInput{}, err
	}

	clientCAPEM := strings.TrimSpace(req.ClientCAPEM)
	verifyDepth := req.VerifyDepth
	if verifyDepth == 0 {
		verifyDepth = 1
	}
	if verifyDepth < 1 || verifyDepth > 10 {
		return validatedInput{}, httpx.Validation("invalid_verify_depth", "verify_depth must be between 1 and 10")
	}
	if req.MTLSEnabled {
		if clientCAPEM == "" {
			return validatedInput{}, httpx.Validation("missing_client_ca_pem", "client_ca_pem is required when mtls_enabled is true")
		}
		if err := validatePEMCertBundle("client_ca_pem", clientCAPEM); err != nil {
			return validatedInput{}, err
		}
	} else if clientCAPEM != "" {
		if err := validatePEMCertBundle("client_ca_pem", clientCAPEM); err != nil {
			return validatedInput{}, err
		}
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
		ID:          id,
		Name:        name,
		SNIs:        snis,
		CertPEM:     certPEM,
		KeyPEM:      keyPEM,
		MTLSEnabled: req.MTLSEnabled,
		ClientCAPEM: clientCAPEM,
		VerifyDepth: verifyDepth,
		Enabled:     enabled,
	}, nil
}

func normalizeSNIs(explicit []string, certDNSNames []string) ([]string, error) {
	seen := make(map[string]struct{}, len(explicit)+len(certDNSNames))
	out := make([]string, 0, len(explicit)+len(certDNSNames))

	source := explicit
	if len(source) == 0 {
		source = certDNSNames
	}
	for _, raw := range source {
		s := strings.ToLower(strings.TrimSpace(raw))
		if s == "" {
			return nil, httpx.Validation("invalid_sni", "sni entry cannot be empty")
		}
		if strings.ContainsAny(s, " \t\r\n;{}'\"/\\") {
			return nil, httpx.Validation("invalid_sni", fmt.Sprintf("sni %q contains disallowed characters", s))
		}
		if _, ok := seen[s]; !ok {
			seen[s] = struct{}{}
			out = append(out, s)
		}
	}
	sort.Strings(out)
	return out, nil
}

func validatePEMCertBundle(field, pemText string) error {
	rest := []byte(pemText)
	count := 0
	for {
		var blk *pem.Block
		blk, rest = pem.Decode(rest)
		if blk == nil {
			break
		}
		if blk.Type != "CERTIFICATE" {
			return httpx.Validation("invalid_pem", fmt.Sprintf("%s contains non-CERTIFICATE PEM block %q", field, blk.Type))
		}
		if _, err := x509.ParseCertificate(blk.Bytes); err != nil {
			return httpx.Validation("invalid_pem", fmt.Sprintf("%s has invalid X.509 certificate: %v", field, err))
		}
		count++
	}
	if count == 0 {
		return httpx.Validation("invalid_pem", fmt.Sprintf("%s does not contain any valid PEM certificate", field))
	}
	return nil
}

package plugin

import (
	"bytes"
	"encoding/json"
	"fmt"
	"net/netip"
	"net/url"
	"strconv"
	"strings"

	"github.com/phucle996/aurora-api-gateway/control-plane/internal/platform/httpx"
)

func validateKindConfig(kind string, cfg map[string]any) error {
	raw, err := json.Marshal(cfg)
	if err != nil {
		return httpx.Validation("invalid_plugin_config", fmt.Sprintf("marshal config for %q: %v", kind, err))
	}
	if err := validateIngressKindConfig(kind, raw, cfg); err != errUnhandledKind {
		return err
	}
	if err := validateEgressBackgroundKindConfig(kind, raw, cfg); err != errUnhandledKind {
		return err
	}
	return httpx.Validation("unknown_plugin_kind", fmt.Sprintf("unknown plugin kind %q", kind))
}

var errUnhandledKind = fmt.Errorf("unhandled kind")

func decodeStrict(kind string, raw []byte, dst any) error {
	dec := json.NewDecoder(bytes.NewReader(raw))
	dec.DisallowUnknownFields()
	if err := dec.Decode(dst); err != nil {
		return httpx.Validation("invalid_plugin_config", fmt.Sprintf("plugin kind %q invalid config: %v", kind, err))
	}
	return nil
}

func decodeRelaxed(kind string, raw []byte, dst any) error {
	if err := json.Unmarshal(raw, dst); err != nil {
		return httpx.Validation("invalid_plugin_config", fmt.Sprintf("plugin kind %q invalid config: %v", kind, err))
	}
	return nil
}

func requireKeys(kind string, obj map[string]any, keys ...string) error {
	for _, k := range keys {
		if _, ok := obj[k]; !ok {
			return httpx.Validation("missing_config_key", fmt.Sprintf("plugin kind %q missing required key %q", kind, k))
		}
	}
	return nil
}

func isValidTchar(b byte) bool {
	if (b >= 'a' && b <= 'z') || (b >= 'A' && b <= 'Z') || (b >= '0' && b <= '9') {
		return true
	}
	switch b {
	case '!', '#', '$', '%', '&', '\'', '*', '+', '-', '.', '^', '_', '`', '|', '~':
		return true
	}
	return false
}

func isValidHeaderName(s string) bool {
	if len(s) == 0 || len(s) > 255 {
		return false
	}
	for i := 0; i < len(s); i++ {
		if !isValidTchar(s[i]) {
			return false
		}
	}
	return true
}

func isValidHeaderValue(s string) bool {
	if len(s) > 8192 {
		return false
	}
	for i := 0; i < len(s); i++ {
		b := s[i]
		if b != '\t' && (b < 0x20 || b > 0x7E) {
			return false
		}
	}
	return true
}

func isHopByHopHeader(lower string) bool {
	switch lower {
	case "host", "content-length", "transfer-encoding", "connection",
		"keep-alive", "te", "trailer", "upgrade",
		"proxy-connection", "proxy-authenticate", "proxy-authorization":
		return true
	}
	return false
}

func isStandardHTTPMethod(s string) bool {
	switch strings.ToUpper(strings.TrimSpace(s)) {
	case "GET", "POST", "PUT", "DELETE", "PATCH", "HEAD", "OPTIONS", "CONNECT", "TRACE":
		return true
	}
	return false
}

func isValidIPOrCIDR(raw string) bool {
	s := strings.TrimSpace(raw)
	if s == "" {
		return false
	}
	if strings.Contains(s, "/") {
		parts := strings.SplitN(s, "/", 2)
		if len(parts[1]) > 1 && strings.HasPrefix(parts[1], "0") {
			return false
		}
		_, err := netip.ParsePrefix(s)
		return err == nil
	}
	_, err := netip.ParseAddr(s)
	return err == nil
}

func isValidOrigin(raw string, allowWildcard, allowNull bool) bool {
	s := strings.TrimSpace(raw)
	if s == "*" {
		return allowWildcard
	}
	if strings.EqualFold(s, "null") {
		return allowNull
	}
	if !strings.HasPrefix(s, "http://") && !strings.HasPrefix(s, "https://") {
		return false
	}
	u, err := url.Parse(s)
	if err != nil || u.Host == "" || u.User != nil || u.Path != "" || u.RawQuery != "" || u.Fragment != "" {
		return false
	}
	if portStr := u.Port(); portStr != "" {
		if strings.HasPrefix(portStr, "0") {
			return false
		}
		p, err := strconv.Atoi(portStr)
		if err != nil || p < 1 || p > 65535 {
			return false
		}
	}
	return true
}

func isValidJA4(raw string) bool {
	s := strings.TrimSpace(raw)
	if strings.HasPrefix(s, "0x") || strings.HasPrefix(s, "0X") {
		hexPart := s[2:]
		if len(hexPart) == 0 || len(hexPart) > 16 {
			return false
		}
		v, err := strconv.ParseUint(hexPart, 16, 64)
		return err == nil && v != 0
	}
	if len(s) != 36 || s[10] != '_' || s[23] != '_' {
		return false
	}
	if s[0] != 't' && s[0] != 'T' && s[0] != 'q' && s[0] != 'Q' {
		return false
	}
	for i := 1; i < 10; i++ {
		b := s[i]
		if !((b >= 'a' && b <= 'z') || (b >= 'A' && b <= 'Z') || (b >= '0' && b <= '9')) {
			return false
		}
	}
	for _, seg := range []string{s[11:23], s[24:36]} {
		for i := 0; i < len(seg); i++ {
			b := seg[i]
			if !((b >= '0' && b <= '9') || (b >= 'a' && b <= 'f') || (b >= 'A' && b <= 'F')) {
				return false
			}
		}
	}
	return true
}

func isValidClaimPath(s string) bool {
	s = strings.TrimSpace(s)
	if s == "" {
		return false
	}
	for _, seg := range strings.Split(s, ".") {
		if strings.TrimSpace(seg) == "" {
			return false
		}
	}
	return true
}

func isValidZoneName(s string) bool {
	if s == "" {
		return false
	}
	for i := 0; i < len(s); i++ {
		b := s[i]
		if !((b >= 'a' && b <= 'z') || (b >= 'A' && b <= 'Z') || (b >= '0' && b <= '9') || b == '_' || b == '-') {
			return false
		}
	}
	return true
}

func hasControlChar(s string) bool {
	for i := 0; i < len(s); i++ {
		if s[i] < 0x20 || s[i] == 0x7f {
			return true
		}
	}
	return false
}

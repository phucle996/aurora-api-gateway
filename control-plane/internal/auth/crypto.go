package auth

import (
	"crypto/rand"
	"crypto/sha256"
	"crypto/subtle"
	"encoding/base64"
	"encoding/hex"
	"fmt"
	"os"
	"strconv"
	"strings"

	"golang.org/x/crypto/argon2"
)

const (
	argonTime    uint32 = 2
	argonMemory  uint32 = 64 * 1024
	argonThreads uint8  = 1
	argonKeyLen  uint32 = 32
	argonSaltLen        = 16
)

// dummyHash ensures constant-ish latency when login username does not exist.
var dummyHash = func() string {
	h, _ := hashPassword("aurora-dummy-timing-password-0000")
	return h
}()

func hashPassword(password string) (string, error) {
	salt := make([]byte, argonSaltLen)
	if _, err := rand.Read(salt); err != nil {
		return "", fmt.Errorf("generate salt: %w", err)
	}
	key := argon2.IDKey([]byte(password), salt, argonTime, argonMemory, argonThreads, argonKeyLen)
	return fmt.Sprintf("$argon2id$v=%d$m=%d,t=%d,p=%d$%s$%s",
		argon2.Version, argonMemory, argonTime, argonThreads,
		base64.RawStdEncoding.EncodeToString(salt),
		base64.RawStdEncoding.EncodeToString(key),
	), nil
}

func verifyPassword(password, encoded string) bool {
	parts := strings.Split(encoded, "$")
	if len(parts) != 6 || parts[1] != "argon2id" {
		return false
	}
	var mem, iter uint32
	var par uint8
	if _, err := fmt.Sscanf(parts[3], "m=%d,t=%d,p=%d", &mem, &iter, &par); err != nil {
		return false
	}
	if mem == 0 || iter == 0 || par == 0 {
		return false
	}
	salt, err := base64.RawStdEncoding.DecodeString(parts[4])
	if err != nil {
		return false
	}
	expected, err := base64.RawStdEncoding.DecodeString(parts[5])
	if err != nil || len(expected) == 0 {
		return false
	}
	actual := argon2.IDKey([]byte(password), salt, iter, mem, par, uint32(len(expected)))
	return subtle.ConstantTimeCompare(actual, expected) == 1
}

func generateSecretToken(prefix string) (raw string, hashHex string, displayPrefix string, err error) {
	var buf [32]byte
	if _, err := rand.Read(buf[:]); err != nil {
		return "", "", "", fmt.Errorf("generate random token: %w", err)
	}
	body := hex.EncodeToString(buf[:])
	raw = prefix + body
	return raw, hashTokenHex(raw), raw[:len(prefix)+8], nil
}

func hashTokenHex(raw string) string {
	sum := sha256.Sum256([]byte(raw))
	return hex.EncodeToString(sum[:])
}

func hashTokenBytes(raw string) [32]byte {
	return sha256.Sum256([]byte(raw))
}

type StaticToken struct {
	Digest [32]byte
	Set    bool
}

func (st StaticToken) Match(raw string) bool {
	if !st.Set || raw == "" {
		return false
	}
	got := hashTokenBytes(raw)
	return subtle.ConstantTimeCompare(got[:], st.Digest[:]) == 1
}

func LoadStaticTokenFile(path string) (StaticToken, error) {
	path = strings.TrimSpace(path)
	if path == "" {
		return StaticToken{}, nil
	}
	info, err := os.Stat(path)
	if err != nil {
		return StaticToken{}, fmt.Errorf("stat token file %q: %w", path, err)
	}
	if info.Mode().Perm()&0o077 != 0 {
		return StaticToken{}, fmt.Errorf("token file %q must have mode 0600 (got %04o)", path, info.Mode().Perm())
	}
	raw, err := os.ReadFile(path)
	if err != nil {
		return StaticToken{}, fmt.Errorf("read token file %q: %w", path, err)
	}
	token := strings.TrimSpace(string(raw))
	if len(token) < 32 || len(token) > 128 {
		return StaticToken{}, fmt.Errorf("token file %q must contain 32..128 bytes (got %s)", path, strconv.Itoa(len(token)))
	}
	return StaticToken{Digest: hashTokenBytes(token), Set: true}, nil
}

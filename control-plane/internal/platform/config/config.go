package config

import (
	"os"
	"strconv"
	"strings"
	"time"
)

type Config struct {
	ListenAddr        string
	DBPath            string
	SyncDebounce      time.Duration
	GinMode           string
	AdminTokenFile    string
	SyncTokenFile     string
	BootstrapUser     string
	BootstrapPassword string
	SessionTTL        time.Duration
	CookieSecure      bool
	TLSCertFile       string
	TLSKeyFile        string
	TLSClientCAFile   string
}

func Load() Config {
	addr := strings.TrimSpace(os.Getenv("AURORA_CP_ADDR"))
	if addr == "" {
		addr = ":8080"
	}

	dbPath := strings.TrimSpace(os.Getenv("AURORA_CP_DB_PATH"))
	if dbPath == "" {
		dbPath = "./data/control-plane.db"
	}

	debounceMs := 50
	if raw := strings.TrimSpace(os.Getenv("AURORA_CP_SYNC_DEBOUNCE_MS")); raw != "" {
		if n, err := strconv.Atoi(raw); err == nil && n >= 0 && n <= 10_000 {
			debounceMs = n
		}
	}

	ginMode := strings.TrimSpace(os.Getenv("GIN_MODE"))
	if ginMode == "" {
		ginMode = "release"
	}

	sessionHours := 24
	if raw := strings.TrimSpace(os.Getenv("AURORA_CP_SESSION_TTL_HOURS")); raw != "" {
		if n, err := strconv.Atoi(raw); err == nil && n >= 1 && n <= 720 {
			sessionHours = n
		}
	}

	tlsCert := strings.TrimSpace(os.Getenv("AURORA_CP_TLS_CERT_FILE"))
	tlsKey := strings.TrimSpace(os.Getenv("AURORA_CP_TLS_KEY_FILE"))
	tlsClientCA := strings.TrimSpace(os.Getenv("AURORA_CP_TLS_CLIENT_CA_FILE"))

	cookieSecureRaw := strings.TrimSpace(os.Getenv("AURORA_CP_COOKIE_SECURE"))
	cookieSecure := strings.EqualFold(cookieSecureRaw, "true") || (cookieSecureRaw == "" && tlsCert != "")

	return Config{
		ListenAddr:        addr,
		DBPath:            dbPath,
		SyncDebounce:      time.Duration(debounceMs) * time.Millisecond,
		GinMode:           ginMode,
		AdminTokenFile:    strings.TrimSpace(os.Getenv("AURORA_ADMIN_TOKEN_FILE")),
		SyncTokenFile:     strings.TrimSpace(os.Getenv("AURORA_SYNC_TOKEN_FILE")),
		BootstrapUser:     strings.TrimSpace(os.Getenv("AURORA_ADMIN_USER")),
		BootstrapPassword: os.Getenv("AURORA_ADMIN_PASSWORD"),
		SessionTTL:        time.Duration(sessionHours) * time.Hour,
		CookieSecure:      cookieSecure,
		TLSCertFile:       tlsCert,
		TLSKeyFile:        tlsKey,
		TLSClientCAFile:   tlsClientCA,
	}
}

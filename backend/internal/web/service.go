package web

import (
	"embed"
	"io/fs"
	"mime"
	"net/http"
	"path"
	"path/filepath"
	"strings"

	"aurora-backend/internal/platform/httpx"
	"aurora-backend/internal/platform/telemetry"
)

//go:embed all:static
var staticFS embed.FS

type Config struct {
	Instance string
	Tracer   *telemetry.Tracer
}

type Service struct {
	instance string
	tracer   *telemetry.Tracer
	assets   fs.FS
}

func NewService(cfg Config) (*Service, error) {
	sub, err := fs.Sub(staticFS, "static")
	if err != nil {
		return nil, err
	}
	return &Service{
		instance: cfg.Instance,
		tracer:   cfg.Tracer,
		assets:   sub,
	}, nil
}

func (s *Service) RegisterRoutes(mux *http.ServeMux) {
	mux.HandleFunc("GET /healthz", httpx.HealthHandler("social-web", s.instance))
	mux.HandleFunc("GET /", s.handleSPA)
}

func (s *Service) handleSPA(w http.ResponseWriter, r *http.Request) {
	_, finish := s.tracer.StartServerSpan(w, r, "GET "+r.URL.Path)
	status := http.StatusOK
	defer func() { finish(status) }()

	clean := strings.TrimPrefix(path.Clean(r.URL.Path), "/")
	if clean == "" || clean == "." {
		clean = "index.html"
	}

	data, err := fs.ReadFile(s.assets, clean)
	if err != nil {
		if !strings.Contains(path.Base(clean), ".") {
			clean = "index.html"
			data, err = fs.ReadFile(s.assets, clean)
		}
		if err != nil {
			status = http.StatusNotFound
			httpx.WriteError(w, status, "asset not found")
			return
		}
	}

	if ct := mime.TypeByExtension(filepath.Ext(clean)); ct != "" {
		w.Header().Set("Content-Type", ct)
	}
	if strings.HasPrefix(clean, "_next/static/") {
		w.Header().Set("Cache-Control", "public, max-age=31536000, immutable")
	} else if strings.HasSuffix(clean, ".html") {
		w.Header().Set("Cache-Control", "no-cache")
	} else {
		w.Header().Set("Cache-Control", "public, max-age=300")
	}
	w.WriteHeader(status)
	_, _ = w.Write(data)
}

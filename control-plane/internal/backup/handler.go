package backup

import (
	"fmt"
	"io"
	"net/http"
	"os"
	"time"

	"github.com/gin-gonic/gin"
	"github.com/phucle996/aurora-api-gateway/control-plane/internal/platform/httpx"
)

type handler struct {
	svc *Service
}

func newHandler(svc *Service) *handler {
	return &handler{svc: svc}
}

func (h *handler) download(c *gin.Context) {
	path, cleanup, err := h.svc.CreateSnapshot(c.Request.Context())
	if err != nil {
		httpx.WriteError(c, err)
		return
	}
	defer cleanup()

	f, err := os.Open(path)
	if err != nil {
		httpx.WriteError(c, httpx.Internal("open backup snapshot", err))
		return
	}
	defer f.Close()

	st, err := f.Stat()
	if err != nil {
		httpx.WriteError(c, httpx.Internal("stat backup snapshot", err))
		return
	}

	filename := fmt.Sprintf("aurora-control-plane-%s.db", time.Now().UTC().Format("20060102-150405"))
	c.Header("Content-Disposition", fmt.Sprintf(`attachment; filename="%s"`, filename))
	c.Header("Cache-Control", "no-store")
	c.DataFromReader(http.StatusOK, st.Size(), "application/vnd.sqlite3", f, nil)
}

func (h *handler) restore(c *gin.Context) {
	limited := io.LimitReader(c.Request.Body, MaxRestoreBytes+1)
	raw, err := io.ReadAll(limited)
	if err != nil {
		httpx.WriteError(c, httpx.Validation("invalid_body", "failed to read backup payload"))
		return
	}
	if len(raw) == 0 {
		httpx.WriteError(c, httpx.Validation("empty_body", "backup payload cannot be empty"))
		return
	}
	if len(raw) > MaxRestoreBytes {
		httpx.WriteError(c, httpx.Validation("backup_too_large", "backup payload exceeds 64 MiB limit"))
		return
	}

	resp, err := h.svc.Restore(c.Request.Context(), raw)
	if err != nil {
		httpx.WriteError(c, err)
		return
	}
	c.JSON(http.StatusOK, resp)
}

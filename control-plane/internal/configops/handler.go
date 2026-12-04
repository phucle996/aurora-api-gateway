package configops

import (
	"net/http"
	"strings"

	"github.com/gin-gonic/gin"
	"github.com/phucle996/aurora-api-gateway/control-plane/internal/platform/httpx"
)

type handler struct {
	svc *Service
}

func newHandler(svc *Service) *handler {
	return &handler{svc: svc}
}

func (h *handler) exportConfig(c *gin.Context) {
	raw := strings.ToLower(strings.TrimSpace(c.Query("include_secrets")))
	includeSecrets := raw == "true" || raw == "1"

	doc, err := h.svc.Export(c.Request.Context(), includeSecrets)
	if err != nil {
		httpx.WriteError(c, err)
		return
	}
	c.JSON(http.StatusOK, doc)
}

func (h *handler) applyConfig(c *gin.Context) {
	var req ApplyRequest
	if err := httpx.BindJSON(c, &req); err != nil {
		httpx.WriteError(c, err)
		return
	}
	resp, err := h.svc.Apply(c.Request.Context(), req)
	if err != nil {
		httpx.WriteError(c, err)
		return
	}
	c.JSON(http.StatusOK, resp)
}

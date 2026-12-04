package audit

import (
	"net/http"
	"strings"

	"github.com/gin-gonic/gin"
	"github.com/phucle996/aurora-api-gateway/control-plane/internal/platform/httpx"
)

type handler struct {
	repo *Repository
}

func newHandler(repo *Repository) *handler {
	return &handler{repo: repo}
}

func (h *handler) list(c *gin.Context) {
	page, err := httpx.ParsePageQuery(c)
	if err != nil {
		httpx.WriteError(c, err)
		return
	}
	filter := ListFilter{
		Limit:    page.Limit,
		Offset:   page.Offset,
		Resource: strings.TrimSpace(c.Query("resource")),
		Actor:    strings.TrimSpace(c.Query("actor")),
	}
	items, total, err := h.repo.List(c.Request.Context(), filter)
	if err != nil {
		httpx.WriteError(c, err)
		return
	}
	c.JSON(http.StatusOK, gin.H{
		"items":  items,
		"total":  total,
		"limit":  filter.Limit,
		"offset": filter.Offset,
	})
}

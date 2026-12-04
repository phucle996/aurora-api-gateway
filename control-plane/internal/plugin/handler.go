package plugin

import (
	"net/http"

	"github.com/gin-gonic/gin"
	"github.com/phucle996/aurora-api-gateway/control-plane/internal/platform/httpx"
)

type handler struct {
	svc *Service
}

func newHandler(svc *Service) *handler {
	return &handler{svc: svc}
}

func (h *handler) catalog(c *gin.Context) {
	items := Catalog()
	c.JSON(http.StatusOK, gin.H{"items": items, "total": len(items)})
}

func (h *handler) list(c *gin.Context) {
	page, err := httpx.ParsePageQuery(c)
	if err != nil {
		httpx.WriteError(c, err)
		return
	}
	items, total, err := h.svc.List(c.Request.Context(), page, c.Query("phase"), c.Query("kind"))
	if err != nil {
		httpx.WriteError(c, err)
		return
	}
	c.JSON(http.StatusOK, gin.H{"items": items, "total": total, "limit": page.Limit, "offset": page.Offset})
}

func (h *handler) create(c *gin.Context) {
	var req UpsertRequest
	if err := httpx.BindJSON(c, &req); err != nil {
		httpx.WriteError(c, err)
		return
	}
	item, err := h.svc.Create(c.Request.Context(), req)
	if err != nil {
		httpx.WriteError(c, err)
		return
	}
	httpx.SetVersionETag(c, item.Version)
	c.JSON(http.StatusCreated, item)
}

func (h *handler) getByID(c *gin.Context) {
	item, err := h.svc.GetByID(c.Request.Context(), c.Param("id"))
	if err != nil {
		httpx.WriteError(c, err)
		return
	}
	httpx.SetVersionETag(c, item.Version)
	c.JSON(http.StatusOK, item)
}

func (h *handler) upsert(c *gin.Context) {
	expectedVer, err := httpx.ParseIfMatchVersion(c)
	if err != nil {
		httpx.WriteError(c, err)
		return
	}
	var req UpsertRequest
	if err := httpx.BindJSON(c, &req); err != nil {
		httpx.WriteError(c, err)
		return
	}
	item, created, err := h.svc.Upsert(c.Request.Context(), c.Param("id"), req, expectedVer)
	if err != nil {
		httpx.WriteError(c, err)
		return
	}
	status := http.StatusOK
	if created {
		status = http.StatusCreated
	}
	httpx.SetVersionETag(c, item.Version)
	c.JSON(status, item)
}

func (h *handler) setEnabled(c *gin.Context) {
	expectedVer, err := httpx.ParseIfMatchVersion(c)
	if err != nil {
		httpx.WriteError(c, err)
		return
	}
	var req ToggleRequest
	if err := httpx.BindJSON(c, &req); err != nil {
		httpx.WriteError(c, err)
		return
	}
	item, err := h.svc.SetEnabled(c.Request.Context(), c.Param("id"), req.Enabled, expectedVer)
	if err != nil {
		httpx.WriteError(c, err)
		return
	}
	httpx.SetVersionETag(c, item.Version)
	c.JSON(http.StatusOK, item)
}

func (h *handler) delete(c *gin.Context) {
	if err := h.svc.Delete(c.Request.Context(), c.Param("id")); err != nil {
		httpx.WriteError(c, err)
		return
	}
	c.Status(http.StatusNoContent)
}

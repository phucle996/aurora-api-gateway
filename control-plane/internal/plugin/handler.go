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
	items, err := h.svc.List(c.Request.Context(), c.Query("phase"))
	if err != nil {
		httpx.WriteError(c, err)
		return
	}
	c.JSON(http.StatusOK, gin.H{"items": items, "total": len(items)})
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
	c.JSON(http.StatusCreated, item)
}

func (h *handler) getByID(c *gin.Context) {
	item, err := h.svc.GetByID(c.Request.Context(), c.Param("id"))
	if err != nil {
		httpx.WriteError(c, err)
		return
	}
	c.JSON(http.StatusOK, item)
}

func (h *handler) upsert(c *gin.Context) {
	var req UpsertRequest
	if err := httpx.BindJSON(c, &req); err != nil {
		httpx.WriteError(c, err)
		return
	}
	item, created, err := h.svc.Upsert(c.Request.Context(), c.Param("id"), req)
	if err != nil {
		httpx.WriteError(c, err)
		return
	}
	status := http.StatusOK
	if created {
		status = http.StatusCreated
	}
	c.JSON(status, item)
}

func (h *handler) setEnabled(c *gin.Context) {
	var req ToggleRequest
	if err := httpx.BindJSON(c, &req); err != nil {
		httpx.WriteError(c, err)
		return
	}
	item, err := h.svc.SetEnabled(c.Request.Context(), c.Param("id"), req.Enabled)
	if err != nil {
		httpx.WriteError(c, err)
		return
	}
	c.JSON(http.StatusOK, item)
}

func (h *handler) delete(c *gin.Context) {
	if err := h.svc.Delete(c.Request.Context(), c.Param("id")); err != nil {
		httpx.WriteError(c, err)
		return
	}
	c.Status(http.StatusNoContent)
}

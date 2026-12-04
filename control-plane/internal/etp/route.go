package etp

import (
	"github.com/gin-gonic/gin"
	"github.com/phucle996/aurora-api-gateway/control-plane/internal/platform/middleware"
)

func RegisterRoutes(r gin.IRoutes, svc *Service, mw *middleware.Set) {
	h := newHandler(svc)

	r.GET("/api/v1/etps/catalog", mw.Admin, mw.Perm("etps:read"), h.catalog)
	r.GET("/api/v1/etps", mw.Admin, mw.Perm("etps:read"), h.list)
	r.POST("/api/v1/etps", mw.Admin, mw.Perm("etps:write"), mw.Audit, h.create)
	r.GET("/api/v1/etps/:id", mw.Admin, mw.Perm("etps:read"), h.getByID)
	r.PUT("/api/v1/etps/:id", mw.Admin, mw.Perm("etps:write"), mw.Audit, h.upsert)
	r.PATCH("/api/v1/etps/:id/enabled", mw.Admin, mw.Perm("etps:write"), mw.Audit, h.setEnabled)
	r.DELETE("/api/v1/etps/:id", mw.Admin, mw.Perm("etps:write"), mw.Audit, h.delete)
}

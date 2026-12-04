package plugin

import (
	"github.com/gin-gonic/gin"
	"github.com/phucle996/aurora-api-gateway/control-plane/internal/platform/middleware"
)

func RegisterRoutes(r gin.IRoutes, svc *Service, mw *middleware.Set) {
	h := newHandler(svc)

	r.GET("/api/v1/plugins/catalog", mw.Admin, mw.Perm("plugins:read"), h.catalog)
	r.GET("/api/v1/plugins", mw.Admin, mw.Perm("plugins:read"), h.list)
	r.POST("/api/v1/plugins", mw.Admin, mw.Perm("plugins:write"), mw.Audit, h.create)
	r.GET("/api/v1/plugins/:id", mw.Admin, mw.Perm("plugins:read"), h.getByID)
	r.PUT("/api/v1/plugins/:id", mw.Admin, mw.Perm("plugins:write"), mw.Audit, h.upsert)
	r.PATCH("/api/v1/plugins/:id/enabled", mw.Admin, mw.Perm("plugins:write"), mw.Audit, h.setEnabled)
	r.DELETE("/api/v1/plugins/:id", mw.Admin, mw.Perm("plugins:write"), mw.Audit, h.delete)
}

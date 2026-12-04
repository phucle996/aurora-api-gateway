package configops

import (
	"github.com/gin-gonic/gin"
	"github.com/phucle996/aurora-api-gateway/control-plane/internal/platform/middleware"
)

func RegisterRoutes(r gin.IRoutes, svc *Service, mw *middleware.Set) {
	h := newHandler(svc)

	r.GET("/api/v1/config/export", mw.Admin, mw.Perm("config:read"), h.exportConfig)
	r.POST("/api/v1/config/apply", mw.Admin, mw.Perm("config:write"), mw.Audit, h.applyConfig)
}

package backup

import (
	"github.com/gin-gonic/gin"
	"github.com/phucle996/aurora-api-gateway/control-plane/internal/platform/middleware"
)

func RegisterRoutes(r gin.IRoutes, svc *Service, mw *middleware.Set) {
	h := newHandler(svc)

	r.GET("/api/v1/backup/download", mw.Admin, mw.Perm("backup:read"), h.download)
	r.POST("/api/v1/backup/restore", mw.Admin, mw.Perm("backup:write"), mw.Audit, h.restore)
}

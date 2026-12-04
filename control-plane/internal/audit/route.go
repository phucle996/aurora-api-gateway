package audit

import (
	"github.com/gin-gonic/gin"
	"github.com/phucle996/aurora-api-gateway/control-plane/internal/platform/middleware"
)

func RegisterRoutes(r gin.IRoutes, repo *Repository, mw *middleware.Set) {
	h := newHandler(repo)

	r.GET("/api/v1/audit/logs", mw.Admin, mw.Perm("audit:read"), h.list)
}

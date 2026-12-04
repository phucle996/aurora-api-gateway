package sync

import (
	"github.com/gin-gonic/gin"
	"github.com/phucle996/aurora-api-gateway/control-plane/internal/platform/middleware"
)

func RegisterRoutes(r gin.IRoutes, sched *Scheduler, repo *Repository, mw *middleware.Set) {
	h := newHandler(sched, repo)

	r.GET("/api/v1/sync/spec", mw.Sync, h.getSpec)
	r.POST("/api/v1/sync/spec/report", mw.Sync, h.reportSpec)

	r.GET("/api/v1/sync/status", mw.Admin, mw.Perm("releases:read"), h.status)
	r.POST("/api/v1/sync/validate", mw.Admin, mw.Perm("releases:read"), mw.Audit, h.validate)
	r.GET("/api/v1/sync/releases", mw.Admin, mw.Perm("releases:read"), h.listReleases)
	r.GET("/api/v1/sync/releases/:generation", mw.Admin, mw.Perm("releases:read"), h.getRelease)
	r.POST("/api/v1/sync/releases/:generation/rollback", mw.Admin, mw.Perm("releases:rollback"), mw.Audit, h.rollbackRelease)
}

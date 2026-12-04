package sync

import "github.com/gin-gonic/gin"

func RegisterSyncRoutes(rg *gin.RouterGroup, sched *Scheduler, repo *Repository) {
	h := newHandler(sched, repo)
	g := rg.Group("/sync")
	g.GET("/spec", h.getSpec)
	g.POST("/spec/report", h.reportSpec)
}

func RegisterAdminRoutes(rg *gin.RouterGroup, sched *Scheduler, repo *Repository) {
	h := newHandler(sched, repo)
	g := rg.Group("/sync")
	g.GET("/status", h.status)
	g.POST("/validate", h.validate)
	g.GET("/releases", h.listReleases)
	g.GET("/releases/:generation", h.getRelease)
	g.POST("/releases/:generation/rollback", h.rollbackRelease)
}

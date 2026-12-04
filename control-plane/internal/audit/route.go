package audit

import "github.com/gin-gonic/gin"

func RegisterRoutes(g *gin.RouterGroup, repo *Repository) {
	h := newHandler(repo)

	auditGroup := g.Group("/audit")
	auditGroup.GET("/logs", h.list)
}

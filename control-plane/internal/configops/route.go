package configops

import "github.com/gin-gonic/gin"

func RegisterRoutes(g *gin.RouterGroup, svc *Service) {
	h := newHandler(svc)

	cfg := g.Group("/config")
	cfg.GET("/export", h.exportConfig)
	cfg.POST("/apply", h.applyConfig)
}

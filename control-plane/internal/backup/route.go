package backup

import "github.com/gin-gonic/gin"

func RegisterRoutes(g *gin.RouterGroup, svc *Service) {
	h := newHandler(svc)

	bk := g.Group("/backup")
	bk.GET("/download", h.download)
	bk.POST("/restore", h.restore)
}

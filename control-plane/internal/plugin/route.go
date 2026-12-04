package plugin

import "github.com/gin-gonic/gin"

func RegisterRoutes(rg *gin.RouterGroup, svc *Service) {
	h := newHandler(svc)
	g := rg.Group("/plugins")
	g.GET("/catalog", h.catalog)
	g.GET("", h.list)
	g.POST("", h.create)
	g.GET("/:id", h.getByID)
	g.PUT("/:id", h.upsert)
	g.PATCH("/:id/enabled", h.setEnabled)
	g.DELETE("/:id", h.delete)
}

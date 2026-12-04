package auth

import "github.com/gin-gonic/gin"

func RegisterPublicRoutes(rg *gin.RouterGroup, svc *Service, limiter *LoginRateLimiter) {
	h := newHandler(svc)
	g := rg.Group("/auth")
	g.POST("/bootstrap", h.bootstrap)
	if limiter != nil {
		g.POST("/login", limiter.Handler(), h.login)
	} else {
		g.POST("/login", h.login)
	}
}

func RegisterProtectedRoutes(rg *gin.RouterGroup, svc *Service) {
	h := newHandler(svc)
	g := rg.Group("/auth")
	g.GET("/me", h.me)
	g.POST("/logout", h.logout)
	g.POST("/password", h.changePassword)
	g.GET("/tokens", h.listTokens)
	g.POST("/tokens", h.createToken)
	g.DELETE("/tokens/:id", h.revokeToken)
}

package auth

import (
	"github.com/gin-gonic/gin"
	"github.com/phucle996/aurora-api-gateway/control-plane/internal/platform/middleware"
)

func RegisterRoutes(r gin.IRoutes, svc *Service, mw *middleware.Set) {
	h := newHandler(svc)

	r.POST("/api/v1/auth/login", mw.LoginRateLimit, h.login)
	r.GET("/api/v1/auth/me", mw.Admin, h.me)
	r.POST("/api/v1/auth/logout", mw.Admin, mw.Audit, h.logout)
	r.POST("/api/v1/auth/password", mw.Admin, mw.Audit, h.changePassword)
	r.GET("/api/v1/auth/permissions", mw.Admin, h.listPermissions)

	r.GET("/api/v1/auth/tokens", mw.Admin, mw.Perm("tokens:read"), h.listTokens)
	r.POST("/api/v1/auth/tokens", mw.Admin, mw.Perm("tokens:write"), mw.Audit, h.createToken)
	r.DELETE("/api/v1/auth/tokens/:id", mw.Admin, mw.Perm("tokens:write"), mw.Audit, h.revokeToken)

	r.GET("/api/v1/auth/users", mw.Admin, mw.Perm("users:read"), h.listUsers)
	r.POST("/api/v1/auth/users", mw.Admin, mw.Perm("users:write"), mw.Audit, h.createUser)
	r.PUT("/api/v1/auth/users/:id", mw.Admin, mw.Perm("users:write"), mw.Audit, h.updateUser)
	r.POST("/api/v1/auth/users/:id/reset-password", mw.Admin, mw.Perm("users:write"), mw.Audit, h.resetUserPassword)
	r.DELETE("/api/v1/auth/users/:id", mw.Admin, mw.Perm("users:write"), mw.Audit, h.deleteUser)

	r.GET("/api/v1/auth/roles", mw.Admin, mw.Perm("roles:read"), h.listRoles)
	r.POST("/api/v1/auth/roles", mw.Admin, mw.Perm("roles:write"), mw.Audit, h.createRole)
	r.PUT("/api/v1/auth/roles/:id", mw.Admin, mw.Perm("roles:write"), mw.Audit, h.upsertRole)
	r.DELETE("/api/v1/auth/roles/:id", mw.Admin, mw.Perm("roles:write"), mw.Audit, h.deleteRole)
}

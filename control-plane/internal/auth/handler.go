package auth

import (
	"net/http"

	"github.com/gin-gonic/gin"
	"github.com/phucle996/aurora-api-gateway/control-plane/internal/platform/httpx"
)

type handler struct {
	svc *Service
}

func newHandler(svc *Service) *handler {
	return &handler{svc: svc}
}

func (h *handler) login(c *gin.Context) {
	var req LoginRequest
	if err := httpx.BindJSON(c, &req); err != nil {
		httpx.WriteError(c, err)
		return
	}
	res, err := h.svc.Login(c.Request.Context(), req)
	if err != nil {
		httpx.WriteError(c, err)
		return
	}
	c.SetSameSite(http.SameSiteStrictMode)
	c.SetCookie(CookieName, res.Token, int(h.svc.SessionTTL().Seconds()), "/", "", h.svc.CookieSecure(), true)
	c.JSON(http.StatusOK, res)
}

func (h *handler) me(c *gin.Context) {
	p, _ := PrincipalFromContext(c)
	c.JSON(http.StatusOK, p)
}

func (h *handler) logout(c *gin.Context) {
	p, _ := PrincipalFromContext(c)
	if err := h.svc.Logout(c.Request.Context(), p); err != nil {
		httpx.WriteError(c, err)
		return
	}
	c.SetSameSite(http.SameSiteStrictMode)
	c.SetCookie(CookieName, "", -1, "/", "", h.svc.CookieSecure(), true)
	c.Status(http.StatusNoContent)
}

func (h *handler) changePassword(c *gin.Context) {
	var req ChangePasswordRequest
	if err := httpx.BindJSON(c, &req); err != nil {
		httpx.WriteError(c, err)
		return
	}
	p, _ := PrincipalFromContext(c)
	if err := h.svc.ChangePassword(c.Request.Context(), p, req); err != nil {
		httpx.WriteError(c, err)
		return
	}
	c.Status(http.StatusNoContent)
}

func (h *handler) listTokens(c *gin.Context) {
	items, err := h.svc.ListTokens(c.Request.Context())
	if err != nil {
		httpx.WriteError(c, err)
		return
	}
	c.JSON(http.StatusOK, gin.H{"items": items, "total": len(items)})
}

func (h *handler) createToken(c *gin.Context) {
	var req CreateTokenRequest
	if err := httpx.BindJSON(c, &req); err != nil {
		httpx.WriteError(c, err)
		return
	}
	res, err := h.svc.CreateToken(c.Request.Context(), req)
	if err != nil {
		httpx.WriteError(c, err)
		return
	}
	c.JSON(http.StatusCreated, res)
}

func (h *handler) revokeToken(c *gin.Context) {
	if err := h.svc.RevokeToken(c.Request.Context(), c.Param("id")); err != nil {
		httpx.WriteError(c, err)
		return
	}
	c.Status(http.StatusNoContent)
}

func (h *handler) listPermissions(c *gin.Context) {
	items := PermissionCatalog()
	c.JSON(http.StatusOK, gin.H{"items": items, "total": len(items)})
}

func (h *handler) listUsers(c *gin.Context) {
	items, err := h.svc.ListUsers(c.Request.Context())
	if err != nil {
		httpx.WriteError(c, err)
		return
	}
	c.JSON(http.StatusOK, gin.H{"items": items, "total": len(items)})
}

func (h *handler) createUser(c *gin.Context) {
	var req CreateUserRequest
	if err := httpx.BindJSON(c, &req); err != nil {
		httpx.WriteError(c, err)
		return
	}
	u, err := h.svc.CreateUser(c.Request.Context(), req)
	if err != nil {
		httpx.WriteError(c, err)
		return
	}
	c.JSON(http.StatusCreated, u)
}

func (h *handler) updateUser(c *gin.Context) {
	var req UpdateUserRequest
	if err := httpx.BindJSON(c, &req); err != nil {
		httpx.WriteError(c, err)
		return
	}
	actor, _ := PrincipalFromContext(c)
	u, err := h.svc.UpdateUser(c.Request.Context(), actor, c.Param("id"), req)
	if err != nil {
		httpx.WriteError(c, err)
		return
	}
	c.JSON(http.StatusOK, u)
}

func (h *handler) resetUserPassword(c *gin.Context) {
	var req ResetPasswordRequest
	if err := httpx.BindJSON(c, &req); err != nil {
		httpx.WriteError(c, err)
		return
	}
	if err := h.svc.ResetUserPassword(c.Request.Context(), c.Param("id"), req); err != nil {
		httpx.WriteError(c, err)
		return
	}
	c.Status(http.StatusNoContent)
}

func (h *handler) deleteUser(c *gin.Context) {
	actor, _ := PrincipalFromContext(c)
	if err := h.svc.DeleteUser(c.Request.Context(), actor, c.Param("id")); err != nil {
		httpx.WriteError(c, err)
		return
	}
	c.Status(http.StatusNoContent)
}

func (h *handler) listRoles(c *gin.Context) {
	items, err := h.svc.ListRoles(c.Request.Context())
	if err != nil {
		httpx.WriteError(c, err)
		return
	}
	c.JSON(http.StatusOK, gin.H{"items": items, "total": len(items)})
}

func (h *handler) createRole(c *gin.Context) {
	var req UpsertRoleRequest
	if err := httpx.BindJSON(c, &req); err != nil {
		httpx.WriteError(c, err)
		return
	}
	rl, err := h.svc.CreateRole(c.Request.Context(), req)
	if err != nil {
		httpx.WriteError(c, err)
		return
	}
	c.JSON(http.StatusCreated, rl)
}

func (h *handler) upsertRole(c *gin.Context) {
	var req UpsertRoleRequest
	if err := httpx.BindJSON(c, &req); err != nil {
		httpx.WriteError(c, err)
		return
	}
	rl, created, err := h.svc.UpsertRole(c.Request.Context(), c.Param("id"), req)
	if err != nil {
		httpx.WriteError(c, err)
		return
	}
	status := http.StatusOK
	if created {
		status = http.StatusCreated
	}
	c.JSON(status, rl)
}

func (h *handler) deleteRole(c *gin.Context) {
	if err := h.svc.DeleteRole(c.Request.Context(), c.Param("id")); err != nil {
		httpx.WriteError(c, err)
		return
	}
	c.Status(http.StatusNoContent)
}

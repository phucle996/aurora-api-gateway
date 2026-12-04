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

func (h *handler) bootstrap(c *gin.Context) {
	var req BootstrapRequest
	if err := httpx.BindJSON(c, &req); err != nil {
		httpx.WriteError(c, err)
		return
	}
	p, err := h.svc.Bootstrap(c.Request.Context(), req)
	if err != nil {
		httpx.WriteError(c, err)
		return
	}
	c.JSON(http.StatusCreated, p)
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

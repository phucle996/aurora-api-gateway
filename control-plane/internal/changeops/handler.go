package changeops

import (
	"io"
	"net/http"

	"github.com/gin-gonic/gin"
	"github.com/phucle996/aurora-api-gateway/control-plane/internal/platform/httpx"
)

type ActorExtractor func(c *gin.Context) Actor

type handler struct {
	svc     *Service
	extract ActorExtractor
}

func newHandler(svc *Service, extract ActorExtractor) *handler {
	return &handler{svc: svc, extract: extract}
}

func (h *handler) actor(c *gin.Context) Actor {
	if h.extract == nil {
		return Actor{ID: "unknown", Name: "unknown"}
	}
	a := h.extract(c)
	if a.Name == "" {
		a.Name = a.ID
	}
	return a
}

func (h *handler) listMyCommits(c *gin.Context) {
	items, err := h.svc.ListMyCommits(c.Request.Context(), h.actor(c))
	if err != nil {
		httpx.WriteError(c, err)
		return
	}
	c.JSON(http.StatusOK, gin.H{"items": items, "total": len(items)})
}

func (h *handler) createCommit(c *gin.Context) {
	var req CreateCommitRequest
	if err := httpx.BindJSON(c, &req); err != nil {
		httpx.WriteError(c, err)
		return
	}
	item, err := h.svc.CreateCommit(c.Request.Context(), h.actor(c), req)
	if err != nil {
		httpx.WriteError(c, err)
		return
	}
	c.JSON(http.StatusCreated, item)
}

func (h *handler) deleteCommit(c *gin.Context) {
	if err := h.svc.DeleteMyCommit(c.Request.Context(), h.actor(c), c.Param("id")); err != nil {
		httpx.WriteError(c, err)
		return
	}
	c.Status(http.StatusNoContent)
}

func (h *handler) previewDiff(c *gin.Context) {
	var req PreviewDiffRequest
	if err := httpx.BindJSON(c, &req); err != nil {
		httpx.WriteError(c, err)
		return
	}
	diff, err := h.svc.PreviewDiff(c.Request.Context(), req)
	if err != nil {
		httpx.WriteError(c, err)
		return
	}
	c.JSON(http.StatusOK, diff)
}

func (h *handler) getMyCommitDiff(c *gin.Context) {
	diff, err := h.svc.GetMyCommitDiff(c.Request.Context(), h.actor(c), c.Param("id"))
	if err != nil {
		httpx.WriteError(c, err)
		return
	}
	c.JSON(http.StatusOK, diff)
}

func (h *handler) updatePRCommit(c *gin.Context) {
	var req UpdatePRCommitRequest
	if err := httpx.BindJSON(c, &req); err != nil {
		httpx.WriteError(c, err)
		return
	}
	pr, err := h.svc.UpdatePRCommit(c.Request.Context(), c.Param("id"), h.actor(c), req.CommitID)
	if err != nil {
		httpx.WriteError(c, err)
		return
	}
	c.JSON(http.StatusOK, pr)
}

func (h *handler) listPRs(c *gin.Context) {
	items, err := h.svc.ListPRs(c.Request.Context(), c.Query("status"))
	if err != nil {
		httpx.WriteError(c, err)
		return
	}
	c.JSON(http.StatusOK, gin.H{"items": items, "total": len(items)})
}

func (h *handler) createPR(c *gin.Context) {
	var req CreatePRRequest
	if err := httpx.BindJSON(c, &req); err != nil {
		httpx.WriteError(c, err)
		return
	}
	pr, err := h.svc.CreatePR(c.Request.Context(), h.actor(c), req)
	if err != nil {
		httpx.WriteError(c, err)
		return
	}
	c.JSON(http.StatusCreated, pr)
}

func (h *handler) getPR(c *gin.Context) {
	detail, err := h.svc.GetPRDetail(c.Request.Context(), c.Param("id"))
	if err != nil {
		httpx.WriteError(c, err)
		return
	}
	c.JSON(http.StatusOK, detail)
}

func (h *handler) addComment(c *gin.Context) {
	var req CreateCommentRequest
	if err := httpx.BindJSON(c, &req); err != nil {
		httpx.WriteError(c, err)
		return
	}
	cm, err := h.svc.AddComment(c.Request.Context(), c.Param("id"), h.actor(c), req)
	if err != nil {
		httpx.WriteError(c, err)
		return
	}
	c.JSON(http.StatusCreated, cm)
}

func (h *handler) closePR(c *gin.Context) {
	var req ReviewActionRequest
	if c.Request.ContentLength > 0 {
		if err := httpx.BindJSON(c, &req); err != nil && err != io.EOF {
			httpx.WriteError(c, err)
			return
		}
	}
	pr, err := h.svc.ClosePR(c.Request.Context(), c.Param("id"), h.actor(c), req)
	if err != nil {
		httpx.WriteError(c, err)
		return
	}
	c.JSON(http.StatusOK, pr)
}

func (h *handler) applyPR(c *gin.Context) {
	var req ReviewActionRequest
	if c.Request.ContentLength > 0 {
		if err := httpx.BindJSON(c, &req); err != nil && err != io.EOF {
			httpx.WriteError(c, err)
			return
		}
	}
	pr, applyRes, err := h.svc.ApplyPR(c.Request.Context(), c.Param("id"), h.actor(c), req)
	if err != nil {
		httpx.WriteError(c, err)
		return
	}
	c.JSON(http.StatusOK, gin.H{
		"pull_request": pr,
		"apply":        applyRes,
	})
}

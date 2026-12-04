package changeops

import (
	"github.com/gin-gonic/gin"
	"github.com/phucle996/aurora-api-gateway/control-plane/internal/platform/middleware"
)

func RegisterRoutes(r gin.IRoutes, svc *Service, extract ActorExtractor, mw *middleware.Set) {
	h := newHandler(svc, extract)

	r.GET("/api/v1/changes/commits", mw.Admin, mw.Perm("spec:write"), h.listMyCommits)
	r.POST("/api/v1/changes/commits", mw.Admin, mw.Perm("spec:write"), mw.Audit, h.createCommit)
	r.GET("/api/v1/changes/commits/:id/diff", mw.Admin, mw.Perm("spec:write"), h.getMyCommitDiff)
	r.DELETE("/api/v1/changes/commits/:id", mw.Admin, mw.Perm("spec:write"), mw.Audit, h.deleteCommit)
	r.POST("/api/v1/changes/diff", mw.Admin, mw.Perm("spec:write"), h.previewDiff)

	r.GET("/api/v1/changes/prs", mw.Admin, mw.Perm("pr:read"), h.listPRs)
	r.POST("/api/v1/changes/prs", mw.Admin, mw.Perm("spec:write"), mw.Audit, h.createPR)
	r.GET("/api/v1/changes/prs/:id", mw.Admin, mw.Perm("pr:read"), h.getPR)
	r.POST("/api/v1/changes/prs/:id/commit", mw.Admin, mw.Perm("spec:write"), mw.Audit, h.updatePRCommit)
	r.POST("/api/v1/changes/prs/:id/comments", mw.Admin, mw.Perm("pr:read"), mw.Audit, h.addComment)
	r.POST("/api/v1/changes/prs/:id/close", mw.Admin, mw.Perm("spec:write", "spec:apply"), mw.Audit, h.closePR)
	r.POST("/api/v1/changes/prs/:id/apply", mw.Admin, mw.Perm("spec:apply"), mw.Audit, h.applyPR)
}

package sync

import (
	"encoding/json"
	"net/http"
	"strconv"
	"strings"

	"github.com/gin-gonic/gin"
	"github.com/phucle996/aurora-api-gateway/control-plane/internal/platform/httpx"
)

type handler struct {
	sched *Scheduler
	repo  *Repository
}

func newHandler(sched *Scheduler, repo *Repository) *handler {
	return &handler{sched: sched, repo: repo}
}

func (h *handler) getSpec(c *gin.Context) {
	currentHash := parseIfNoneMatch(c.GetHeader("If-None-Match"))
	wantBrotli := acceptsBrotli(c.GetHeader("Accept-Encoding"))

	rel, inSync, brPayload, err := h.sched.GetSpec(c.Request.Context(), currentHash, wantBrotli)
	if err != nil {
		httpx.WriteError(c, err)
		return
	}

	c.Header("ETag", `"`+rel.Digest+`"`)
	c.Header("X-Aurora-Spec-Hash", rel.Digest)
	c.Header("X-Aurora-Release-ID", strconv.FormatInt(rel.ID, 10))
	c.Header("Vary", "Accept-Encoding")
	c.Header("Cache-Control", "no-store")

	if inSync {
		c.Status(http.StatusNotModified)
		return
	}

	if len(brPayload) > 0 {
		c.Header("Content-Encoding", "br")
		c.Data(http.StatusOK, "application/json", brPayload)
		return
	}
	c.Data(http.StatusOK, "application/json", []byte(rel.SpecJSON))
}

func (h *handler) reportSpec(c *gin.Context) {
	var req ReportRequest
	if err := httpx.BindJSON(c, &req); err != nil {
		httpx.WriteError(c, err)
		return
	}
	req.Hash = strings.TrimSpace(req.Hash)
	req.Status = strings.ToLower(strings.TrimSpace(req.Status))
	if req.Hash == "" || req.Status == "" {
		httpx.WriteError(c, httpx.Validation("invalid_report", "hash and status are required"))
		return
	}
	if req.Status != "applied" && req.Status != "failed" {
		httpx.WriteError(c, httpx.Validation("invalid_report_status", "status must be applied or failed"))
		return
	}
	if err := h.repo.RecordReport(c.Request.Context(), req); err != nil {
		httpx.WriteError(c, err)
		return
	}
	c.Status(http.StatusNoContent)
}

func (h *handler) status(c *gin.Context) {
	rel, err := h.repo.GetActiveRelease(c.Request.Context())
	if err != nil {
		httpx.WriteError(c, err)
		return
	}
	if rel == nil {
		rel, err = h.sched.ReconcileNow(c.Request.Context())
		if err != nil {
			httpx.WriteError(c, err)
			return
		}
	}
	reports, err := h.repo.ListRecentReports(c.Request.Context(), 20)
	if err != nil {
		httpx.WriteError(c, err)
		return
	}
	c.JSON(http.StatusOK, gin.H{
		"active_release": rel,
		"recent_reports": reports,
	})
}

func (h *handler) validate(c *gin.Context) {
	draft, err := h.sched.ValidateDryRun(c.Request.Context())
	if err != nil {
		httpx.WriteError(c, err)
		return
	}
	c.JSON(http.StatusOK, gin.H{
		"valid":          true,
		"content_digest": draft.ContentDigest,
		"summary":        draft.Summary,
	})
}

func (h *handler) listReleases(c *gin.Context) {
	limit := 20
	if raw := strings.TrimSpace(c.Query("limit")); raw != "" {
		if n, err := strconv.Atoi(raw); err == nil {
			limit = n
		}
	}
	items, err := h.repo.ListReleases(c.Request.Context(), limit)
	if err != nil {
		httpx.WriteError(c, err)
		return
	}
	c.JSON(http.StatusOK, gin.H{"items": items, "total": len(items)})
}

func (h *handler) getRelease(c *gin.Context) {
	gen, err := strconv.ParseUint(strings.TrimSpace(c.Param("generation")), 10, 64)
	if err != nil || gen == 0 {
		httpx.WriteError(c, httpx.Validation("invalid_generation", "generation must be a positive integer"))
		return
	}
	rel, err := h.repo.GetReleaseByGeneration(c.Request.Context(), gen)
	if err != nil {
		httpx.WriteError(c, err)
		return
	}
	c.JSON(http.StatusOK, gin.H{
		"release": rel,
		"spec":    json.RawMessage(rel.SpecJSON),
	})
}

func (h *handler) rollbackRelease(c *gin.Context) {
	gen, err := strconv.ParseUint(strings.TrimSpace(c.Param("generation")), 10, 64)
	if err != nil || gen == 0 {
		httpx.WriteError(c, httpx.Validation("invalid_generation", "generation must be a positive integer"))
		return
	}
	rel, err := h.sched.RollbackToGeneration(c.Request.Context(), gen)
	if err != nil {
		httpx.WriteError(c, err)
		return
	}
	c.JSON(http.StatusOK, gin.H{
		"rolled_back_to": gen,
		"active_release": rel,
	})
}

func parseIfNoneMatch(header string) string {
	v := strings.TrimSpace(header)
	v = strings.TrimPrefix(v, "W/")
	v = strings.TrimPrefix(v, "w/")
	return strings.Trim(strings.TrimSpace(v), `"`)
}

func acceptsBrotli(header string) bool {
	for _, part := range strings.Split(header, ",") {
		part = strings.TrimSpace(part)
		if part == "" {
			continue
		}
		segs := strings.Split(part, ";")
		if !strings.EqualFold(strings.TrimSpace(segs[0]), "br") {
			continue
		}
		q := 1.0
		for _, param := range segs[1:] {
			kv := strings.SplitN(strings.TrimSpace(param), "=", 2)
			if len(kv) == 2 && strings.EqualFold(strings.TrimSpace(kv[0]), "q") {
				if parsed, err := strconv.ParseFloat(strings.TrimSpace(kv[1]), 64); err == nil {
					q = parsed
				}
			}
		}
		if q > 0 {
			return true
		}
	}
	return false
}

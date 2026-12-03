// HTTP Spec Sync Handler:
//   GET  /api/v1/sync/spec
//     |-- If-None-Match (strip W/ & quotes) --> SpecSyncService.SyncSpec
//     |-- InSync == true  --> ETag: "<hash>", 304 Not Modified (0 body)
//     '-- InSync == false --> ETag, X-Aurora-Spec-Hash, X-Aurora-Release-ID, Vary: Accept-Encoding
//                               |-- Accept-Encoding token "br" && len(SpecBrotli)>0 --> Content-Encoding: br, 200
//                               '-- else                                             --> raw SpecJSON, 200
//   POST /api/v1/sync/spec/report
//     '-- JSON {release_id, hash, status, message} --> validate hash & status --> ReportSpec --> 204
package handler

import (
	"context"
	"fmt"
	"net/http"
	"strconv"
	"strings"
	"time"

	"github.com/gin-gonic/gin"
	"github.com/phucle996/aurora-api-gateway/control-plane/internal/domain/entity"
	port "github.com/phucle996/aurora-api-gateway/control-plane/internal/domain/service"
)

type SpecHandler struct {
	specService port.SpecSyncService
}

func NewSpecHandler(specService port.SpecSyncService) *SpecHandler {
	return &SpecHandler{
		specService: specService,
	}
}

type reportSpecRequest struct {
	ReleaseID int64  `json:"release_id"`
	Hash      string `json:"hash"`
	Status    string `json:"status"`
	Message   string `json:"message"`
}

func (h *SpecHandler) GetSpec(c *gin.Context) {
	currentHash := parseIfNoneMatch(c.GetHeader("If-None-Match"))

	ctx, cancel := context.WithTimeout(c.Request.Context(), 10*time.Second)
	defer cancel()

	res, err := h.specService.SyncSpec(ctx, entity.SpecSyncQuery{
		CurrentHash: currentHash,
	})
	if err != nil {
		c.JSON(http.StatusInternalServerError, gin.H{"message": fmt.Sprintf("failed to sync spec: %v", err)})
		return
	}

	if res.Hash != "" {
		c.Header("ETag", fmt.Sprintf("%q", res.Hash))
	}

	if res.InSync {
		c.Status(http.StatusNotModified)
		return
	}

	c.Header("Content-Type", "application/json")
	c.Header("X-Aurora-Spec-Hash", res.Hash)
	c.Header("X-Aurora-Release-ID", strconv.FormatInt(res.ReleaseID, 10))
	c.Header("Vary", "Accept-Encoding")

	if acceptsBrotli(c.GetHeader("Accept-Encoding")) && len(res.SpecBrotli) > 0 {
		c.Header("Content-Encoding", "br")
		c.Data(http.StatusOK, "application/json", res.SpecBrotli)
		return
	}

	c.String(http.StatusOK, res.SpecJSON)
}

func (h *SpecHandler) ReportSpec(c *gin.Context) {
	var req reportSpecRequest
	if err := c.ShouldBindJSON(&req); err != nil {
		c.JSON(http.StatusBadRequest, gin.H{"message": fmt.Sprintf("invalid report payload: %v", err)})
		return
	}

	if strings.TrimSpace(req.Hash) == "" || strings.TrimSpace(req.Status) == "" {
		c.JSON(http.StatusBadRequest, gin.H{"message": "hash and status are required"})
		return
	}

	ctx, cancel := context.WithTimeout(c.Request.Context(), 10*time.Second)
	defer cancel()

	err := h.specService.ReportSpec(ctx, entity.SpecReportCommand{
		ReleaseID: req.ReleaseID,
		Hash:      req.Hash,
		Status:    req.Status,
		Message:   req.Message,
	})
	if err != nil {
		c.JSON(http.StatusInternalServerError, gin.H{"message": fmt.Sprintf("failed to report spec: %v", err)})
		return
	}

	c.Status(http.StatusNoContent)
}

func parseIfNoneMatch(header string) string {
	val := strings.TrimSpace(header)
	if val == "" {
		return ""
	}
	val = strings.TrimPrefix(val, "W/")
	val = strings.TrimSpace(val)
	if len(val) >= 2 && val[0] == '"' && val[len(val)-1] == '"' {
		val = val[1 : len(val)-1]
	}
	return strings.TrimSpace(val)
}

func acceptsBrotli(header string) bool {
	if header == "" {
		return false
	}
	for _, part := range strings.Split(header, ",") {
		part = strings.TrimSpace(part)
		if part == "" {
			continue
		}
		encoding := part
		qAllowed := true
		if idx := strings.IndexByte(part, ';'); idx >= 0 {
			encoding = strings.TrimSpace(part[:idx])
			params := strings.TrimSpace(part[idx+1:])
			for _, p := range strings.Split(params, ";") {
				kv := strings.SplitN(strings.TrimSpace(p), "=", 2)
				if len(kv) == 2 && strings.EqualFold(strings.TrimSpace(kv[0]), "q") {
					if qv, err := strconv.ParseFloat(strings.TrimSpace(kv[1]), 64); err == nil && qv <= 0 {
						qAllowed = false
					}
				}
			}
		}
		if qAllowed && strings.EqualFold(encoding, "br") {
			return true
		}
	}
	return false
}

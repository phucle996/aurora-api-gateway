package obs

import (
	"github.com/gin-gonic/gin"
	"github.com/phucle996/aurora-api-gateway/control-plane/internal/platform/middleware"
)

func RegisterRoutes(r gin.IRoutes, svc *Service, mw *middleware.Set) {
	h := newHandler(svc)

	r.GET("/api/v1/obs/connections", mw.Admin, mw.Perm("obs:connections:read", "obs:metrics:read", "obs:logs:read", "obs:traces:read"), h.listConnections)
	r.POST("/api/v1/obs/connections", mw.Admin, mw.Perm("obs:connections:write"), mw.Audit, h.createConnection)
	r.PUT("/api/v1/obs/connections/:id", mw.Admin, mw.Perm("obs:connections:write"), mw.Audit, h.upsertConnection)
	r.DELETE("/api/v1/obs/connections/:id", mw.Admin, mw.Perm("obs:connections:write"), mw.Audit, h.deleteConnection)
	r.POST("/api/v1/obs/connections/:id/test", mw.Admin, mw.Perm("obs:connections:write"), h.testConnection)
	r.POST("/api/v1/obs/connections/test-draft", mw.Admin, mw.Perm("obs:connections:write"), h.testDraftConnection)

	r.POST("/api/v1/obs/metrics/query", mw.Admin, mw.Perm("obs:metrics:read"), h.queryMetrics)
	r.GET("/api/v1/obs/metrics/names", mw.Admin, mw.Perm("obs:metrics:read"), h.listMetricNames)

	r.POST("/api/v1/obs/logs/query", mw.Admin, mw.Perm("obs:logs:read"), h.queryLogs)

	r.POST("/api/v1/obs/traces/search", mw.Admin, mw.Perm("obs:traces:read"), h.searchTraces)
	r.GET("/api/v1/obs/traces/:traceId", mw.Admin, mw.Perm("obs:traces:read"), h.getTrace)
}

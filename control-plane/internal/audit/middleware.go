package audit

import (
	"context"
	"log"
	"net/http"
	"strings"
	"time"

	"github.com/gin-gonic/gin"
	"github.com/phucle996/aurora-api-gateway/control-plane/internal/platform/db"
)

type ActorExtractor func(c *gin.Context) Actor

func Middleware(repo *Repository, extract ActorExtractor) gin.HandlerFunc {
	return func(c *gin.Context) {
		method := c.Request.Method
		if method != http.MethodPost && method != http.MethodPut &&
			method != http.MethodPatch && method != http.MethodDelete {
			c.Next()
			return
		}

		c.Next()

		actor := Actor{Type: "unknown", ID: "unknown", Name: "unknown"}
		if extract != nil {
			if got := extract(c); got.ID != "" || got.Name != "" {
				actor = got
			}
		}
		if actor.Name == "" {
			actor.Name = actor.ID
		}

		path := c.Request.URL.Path
		resource, resourceID := parseResourcePath(path)
		reqID, _ := c.Get("request_id")
		reqIDStr, _ := reqID.(string)

		ctx, cancel := context.WithTimeout(context.Background(), 2*time.Second)
		defer cancel()

		err := repo.Record(ctx, Entry{
			ActorType:  actor.Type,
			ActorID:    actor.ID,
			ActorName:  actor.Name,
			Method:     method,
			Path:       path,
			Resource:   resource,
			ResourceID: resourceID,
			Status:     c.Writer.Status(),
			ClientIP:   c.ClientIP(),
			RequestID:  reqIDStr,
			CreatedAt:  db.NowUTC(),
		})
		if err != nil {
			log.Printf("[Audit] failed to record %s %s: %v", method, path, err)
		}
	}
}

func parseResourcePath(path string) (resource, resourceID string) {
	trimmed := strings.TrimPrefix(path, "/api/v1/")
	trimmed = strings.Trim(trimmed, "/")
	if trimmed == "" {
		return "root", ""
	}
	parts := strings.Split(trimmed, "/")
	resource = parts[0]
	if len(parts) >= 2 {
		if resource == "sync" && len(parts) >= 3 && parts[1] == "releases" {
			return "sync", parts[2]
		}
		if resource == "auth" && len(parts) >= 3 && parts[1] == "tokens" {
			return "auth_tokens", parts[2]
		}
		return resource, parts[1]
	}
	return resource, ""
}

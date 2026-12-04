package auth

import (
	"strings"

	"github.com/gin-gonic/gin"
	"github.com/phucle996/aurora-api-gateway/control-plane/internal/platform/httpx"
)

type PermissionSpec struct {
	Key         string `json:"key"`
	Group       string `json:"group"`
	Description string `json:"description"`
}

var permissionCatalog = []PermissionSpec{
	{Key: "routes:read", Group: "Gateway", Description: "View L7 routes"},
	{Key: "routes:write", Group: "Gateway", Description: "Create, update, toggle, and delete L7 routes"},
	{Key: "listeners:read", Group: "Gateway", Description: "View L7/L4 listeners"},
	{Key: "listeners:write", Group: "Gateway", Description: "Create, update, toggle, and delete listeners"},
	{Key: "upstreams:read", Group: "Gateway", Description: "View backend upstream pools"},
	{Key: "upstreams:write", Group: "Gateway", Description: "Create, update, toggle, and delete upstreams"},
	{Key: "plugins:read", Group: "Gateway", Description: "View plugin catalog and instances"},
	{Key: "plugins:write", Group: "Gateway", Description: "Create, update, toggle, and delete plugins"},
	{Key: "etps:read", Group: "Gateway", Description: "View External Transport Providers"},
	{Key: "etps:write", Group: "Gateway", Description: "Create, update, toggle, and delete ETPs"},
	{Key: "ssls:read", Group: "Gateway", Description: "View SSL/mTLS certificates"},
	{Key: "ssls:write", Group: "Gateway", Description: "Upload, update, toggle, and delete SSL/mTLS certificates"},
	{Key: "obs:metrics:read", Group: "Observability", Description: "View Aurora Metrics dashboards and run PromQL queries"},
	{Key: "obs:logs:read", Group: "Observability", Description: "Query and inspect live gateway access logs"},
	{Key: "obs:traces:read", Group: "Observability", Description: "Search distributed traces and inspect span timelines"},
	{Key: "obs:connections:read", Group: "Observability", Description: "View configured Observability datasource connections"},
	{Key: "obs:connections:write", Group: "Observability", Description: "Create, edit, test, and delete Observability datasource connections"},
	{Key: "releases:read", Group: "Operations", Description: "View sync status, Spec v5 release history, and dry-run validate"},
	{Key: "releases:rollback", Group: "Operations", Description: "Rollback gateway state to a prior Spec v5 generation"},
	{Key: "config:read", Group: "Operations", Description: "Export declarative configuration"},
	{Key: "config:write", Group: "Operations", Description: "Apply declarative configuration directly"},
	{Key: "spec:write", Group: "Change Workflow", Description: "Draft private spec commits and open Pull Requests"},
	{Key: "pr:read", Group: "Change Workflow", Description: "Review Pull Requests, inspect diffs, and post comments"},
	{Key: "spec:apply", Group: "Change Workflow", Description: "Approve, merge/apply, or reject Pull Requests to live Spec v5"},
	{Key: "backup:read", Group: "Operations", Description: "Download SQLite database backup snapshot"},
	{Key: "backup:write", Group: "Operations", Description: "Restore SQLite database snapshot"},
	{Key: "audit:read", Group: "Operations", Description: "View admin mutation audit logs"},
	{Key: "tokens:read", Group: "Access", Description: "View issued API tokens"},
	{Key: "tokens:write", Group: "Access", Description: "Issue and revoke API tokens"},
	{Key: "users:read", Group: "Access", Description: "View Control Plane operator accounts"},
	{Key: "users:write", Group: "Access", Description: "Create, update, disable, reset password, and delete users"},
	{Key: "roles:read", Group: "Access", Description: "View RBAC roles and permission matrices"},
	{Key: "roles:write", Group: "Access", Description: "Create, edit, and delete custom RBAC roles"},
}

var validPermissionSet = func() map[string]struct{} {
	m := make(map[string]struct{}, len(permissionCatalog)+1)
	m["*"] = struct{}{}
	for _, p := range permissionCatalog {
		m[p.Key] = struct{}{}
	}
	return m
}()

func PermissionCatalog() []PermissionSpec {
	out := make([]PermissionSpec, len(permissionCatalog))
	copy(out, permissionCatalog)
	return out
}

func (p Principal) HasPermission(perm string) bool {
	if perm == "" {
		return true
	}
	for _, have := range p.Permissions {
		if have == "*" || have == perm {
			return true
		}
	}
	return false
}

func RequirePerm(perms ...string) gin.HandlerFunc {
	return func(c *gin.Context) {
		p, ok := PrincipalFromContext(c)
		if !ok {
			httpx.WriteError(c, httpx.Unauthorized("missing_credentials", "authentication required"))
			c.Abort()
			return
		}
		for _, perm := range perms {
			if p.HasPermission(perm) {
				c.Next()
				return
			}
		}
		httpx.WriteError(c, httpx.Forbidden("permission_denied", "missing required permission: "+strings.Join(perms, " or ")))
		c.Abort()
	}
}

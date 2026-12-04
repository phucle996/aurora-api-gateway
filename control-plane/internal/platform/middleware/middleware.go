package middleware

import "github.com/gin-gonic/gin"

type Set struct {
	Admin          gin.HandlerFunc
	Sync           gin.HandlerFunc
	Audit          gin.HandlerFunc
	LoginRateLimit gin.HandlerFunc
	Perm           func(permissions ...string) gin.HandlerFunc
}

func Noop(c *gin.Context) {
	c.Next()
}

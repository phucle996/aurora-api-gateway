package main

import (
	"context"
	"errors"
	"log"
	"net/http"
	"os/signal"
	"syscall"
	"time"

	"github.com/gin-gonic/gin"
	"github.com/phucle996/aurora-api-gateway/control-plane/internal/audit"
	"github.com/phucle996/aurora-api-gateway/control-plane/internal/auth"
	"github.com/phucle996/aurora-api-gateway/control-plane/internal/backup"
	"github.com/phucle996/aurora-api-gateway/control-plane/internal/configops"
	"github.com/phucle996/aurora-api-gateway/control-plane/internal/etp"
	"github.com/phucle996/aurora-api-gateway/control-plane/internal/listener"
	"github.com/phucle996/aurora-api-gateway/control-plane/internal/platform/config"
	"github.com/phucle996/aurora-api-gateway/control-plane/internal/platform/db"
	"github.com/phucle996/aurora-api-gateway/control-plane/internal/platform/httpx"
	"github.com/phucle996/aurora-api-gateway/control-plane/internal/plugin"
	"github.com/phucle996/aurora-api-gateway/control-plane/internal/route"
	"github.com/phucle996/aurora-api-gateway/control-plane/internal/ssl"
	syncbranch "github.com/phucle996/aurora-api-gateway/control-plane/internal/sync"
	"github.com/phucle996/aurora-api-gateway/control-plane/internal/upstream"
)

func main() {
	cfg := config.Load()
	gin.SetMode(cfg.GinMode)

	adminTok, err := auth.LoadStaticTokenFile(cfg.AdminTokenFile)
	if err != nil {
		log.Fatalf("[ControlPlane] load admin token file: %v", err)
	}
	syncTok, err := auth.LoadStaticTokenFile(cfg.SyncTokenFile)
	if err != nil {
		log.Fatalf("[ControlPlane] load sync token file: %v", err)
	}

	pools, err := db.Open(cfg.DBPath)
	if err != nil {
		log.Fatalf("[ControlPlane] open sqlite: %v", err)
	}
	defer func() { _ = pools.Close() }()

	authSvc := auth.NewService(auth.NewRepository(pools), auth.Options{
		SessionTTL:   cfg.SessionTTL,
		CookieSecure: cfg.CookieSecure,
		AdminToken:   adminTok,
		SyncToken:    syncTok,
	})
	if err := authSvc.SeedBootstrapIfEmpty(context.Background(), cfg.BootstrapUser, cfg.BootstrapPassword); err != nil {
		log.Fatalf("[ControlPlane] bootstrap admin user: %v", err)
	}

	loginLimiter := auth.NewLoginRateLimiter(5, time.Minute)
	defer loginLimiter.Stop()

	syncRepo := syncbranch.NewRepository(pools)
	scheduler := syncbranch.NewScheduler(syncRepo, cfg.SyncDebounce)
	scheduler.Start(context.Background())
	defer scheduler.Stop()

	router := newRouter(pools, authSvc, loginLimiter, scheduler, syncRepo)

	tlsCfg, err := httpx.BuildServerTLSConfig(cfg.TLSCertFile, cfg.TLSKeyFile, cfg.TLSClientCAFile)
	if err != nil {
		log.Fatalf("[ControlPlane] configure TLS: %v", err)
	}

	srv := &http.Server{
		Addr:              cfg.ListenAddr,
		Handler:           router,
		TLSConfig:         tlsCfg,
		ReadHeaderTimeout: 10 * time.Second,
	}

	ctx, stop := signal.NotifyContext(context.Background(), syscall.SIGINT, syscall.SIGTERM)
	defer stop()

	go func() {
		if tlsCfg != nil {
			mode := "TLS"
			if tlsCfg.ClientCAs != nil {
				mode = "mTLS"
			}
			log.Printf("[ControlPlane] listening on https://%s (%s, db=%s)", cfg.ListenAddr, mode, cfg.DBPath)
			if err := srv.ListenAndServeTLS("", ""); err != nil && !errors.Is(err, http.ErrServerClosed) {
				log.Fatalf("[ControlPlane] listen TLS error: %v", err)
			}
			return
		}
		log.Printf("[ControlPlane] listening on http://%s (db=%s)", cfg.ListenAddr, cfg.DBPath)
		if err := srv.ListenAndServe(); err != nil && !errors.Is(err, http.ErrServerClosed) {
			log.Fatalf("[ControlPlane] listen error: %v", err)
		}
	}()

	<-ctx.Done()
	shutdownCtx, cancel := context.WithTimeout(context.Background(), 10*time.Second)
	defer cancel()
	if err := srv.Shutdown(shutdownCtx); err != nil {
		log.Printf("[ControlPlane] shutdown error: %v", err)
	}
}

func newRouter(
	pools *db.Pools,
	authSvc *auth.Service,
	loginLimiter *auth.LoginRateLimiter,
	scheduler *syncbranch.Scheduler,
	syncRepo *syncbranch.Repository,
) *gin.Engine {
	r := gin.New()
	r.Use(httpx.RequestID(), httpx.AccessLogger(), gin.Recovery())

	r.GET("/healthz", func(c *gin.Context) {
		c.JSON(http.StatusOK, gin.H{"status": "ok"})
	})
	r.GET("/readyz", func(c *gin.Context) {
		if err := pools.Health(c.Request.Context()); err != nil {
			c.JSON(http.StatusServiceUnavailable, gin.H{"status": "not_ready", "error": err.Error()})
			return
		}
		c.JSON(http.StatusOK, gin.H{"status": "ready"})
	})

	api := r.Group("/api/v1")
	auth.RegisterPublicRoutes(api, authSvc, loginLimiter)

	syncGroup := api.Group("", auth.RequireSync(authSvc))
	syncbranch.RegisterSyncRoutes(syncGroup, scheduler, syncRepo)

	auditRepo := audit.NewRepository(pools)
	adminGroup := api.Group("", auth.RequireAdmin(authSvc), audit.Middleware(auditRepo, func(c *gin.Context) audit.Actor {
		p, ok := auth.PrincipalFromContext(c)
		if !ok {
			return audit.Actor{}
		}
		name := p.Username
		if name == "" {
			name = p.Name
		}
		return audit.Actor{Type: p.Type, ID: p.ID, Name: name}
	}))
	auth.RegisterProtectedRoutes(adminGroup, authSvc)
	ssl.RegisterRoutes(adminGroup, ssl.NewService(ssl.NewRepository(pools), scheduler))
	upstream.RegisterRoutes(adminGroup, upstream.NewService(upstream.NewRepository(pools), scheduler))
	etp.RegisterRoutes(adminGroup, etp.NewService(etp.NewRepository(pools), scheduler))
	listener.RegisterRoutes(adminGroup, listener.NewService(listener.NewRepository(pools), scheduler))
	plugin.RegisterRoutes(adminGroup, plugin.NewService(plugin.NewRepository(pools), scheduler))
	route.RegisterRoutes(adminGroup, route.NewService(route.NewRepository(pools), scheduler))
	syncbranch.RegisterAdminRoutes(adminGroup, scheduler, syncRepo)
	audit.RegisterRoutes(adminGroup, auditRepo)
	configops.RegisterRoutes(adminGroup, configops.NewService(configops.NewRepository(pools), scheduler))
	backup.RegisterRoutes(adminGroup, backup.NewService(backup.NewRepository(pools), scheduler))

	return r
}

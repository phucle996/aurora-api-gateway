package main

import (
	"context"
	"errors"
	"flag"
	"fmt"
	"log"
	"net/http"
	"os"
	"os/signal"
	"strings"
	"sync"
	"syscall"
	"time"

	"aurora-backend/internal/auth"
	"aurora-backend/internal/feed"
	"aurora-backend/internal/notify"
	"aurora-backend/internal/platform/cache"
	"aurora-backend/internal/platform/storage"
	"aurora-backend/internal/platform/telemetry"
	"aurora-backend/internal/search"
	"aurora-backend/internal/web"
)

type runningNode struct {
	name   string
	server *http.Server
	close  func()
}

type nodeOpts struct {
	bind        string
	postgresDSN string
	redisAddr   string
	tempoURL    string
	lokiURL     string
	jwtSecret   []byte
	authURL     string
	searchURL   string
	notifyURL   string
}

func main() {
	var (
		service     = flag.String("service", envOr("SOCIAL_SERVICE", "all"), "service to run: all | web | auth | feed | search | notify")
		bind        = flag.String("bind", envOr("SOCIAL_BIND", "0.0.0.0"), "bind address")
		port        = flag.Int("port", 0, "listen port (single-service mode; 0 uses service default)")
		instance    = flag.String("instance", envOr("SOCIAL_INSTANCE", ""), "instance/replica identifier")
		postgresDSN = flag.String("postgres-dsn", envOr("SOCIAL_POSTGRES_DSN", "postgres://pulse:pulse_prod_pg_2026@127.0.0.1:5432/pulse_social?sslmode=disable"), "PostgreSQL connection string")
		redisAddr   = flag.String("redis-addr", envOr("SOCIAL_REDIS_ADDR", "127.0.0.1:6379"), "Redis server address (empty disables Redis)")
		tempoURL    = flag.String("tempo-url", envOr("SOCIAL_TEMPO_URL", ""), "OTLP/HTTP Tempo endpoint (e.g. http://127.0.0.1:4318)")
		lokiURL     = flag.String("loki-url", envOr("SOCIAL_LOKI_URL", ""), "Loki push endpoint (e.g. http://127.0.0.1:3100)")
		jwtSecret   = flag.String("jwt-secret", envOr("SOCIAL_JWT_SECRET", "aurora-social-prod-jwt-secret-2026"), "HS256 JWT signing secret")
		authURL     = flag.String("auth-url", envOr("SOCIAL_AUTH_URL", "http://127.0.0.1:9101"), "internal social-auth URL")
		searchURL   = flag.String("search-url", envOr("SOCIAL_SEARCH_URL", "http://127.0.0.1:9104"), "internal social-search URL")
		notifyURL   = flag.String("notify-url", envOr("SOCIAL_NOTIFY_URL", "http://127.0.0.1:9105"), "internal social-notify URL")
	)
	flag.Parse()

	svc := strings.ToLower(strings.TrimSpace(*service))
	secret := []byte(*jwtSecret)
	if len(secret) < 16 {
		log.Fatal("jwt-secret must be at least 16 bytes")
	}

	opts := nodeOpts{
		bind:        *bind,
		postgresDSN: *postgresDSN,
		redisAddr:   *redisAddr,
		tempoURL:    *tempoURL,
		lokiURL:     *lokiURL,
		jwtSecret:   secret,
		authURL:     *authURL,
		searchURL:   *searchURL,
		notifyURL:   *notifyURL,
	}

	bgCtx, bgCancel := context.WithCancel(context.Background())
	defer bgCancel()

	var nodes []runningNode
	var err error
	switch svc {
	case "all":
		nodes, err = buildAllNodes(bgCtx, opts)
	case "web":
		nodes, err = singleNode(buildWebNode(opts, portOr(*port, 9100), instOr(*instance, "web-1")))
	case "auth":
		nodes, err = singleNode(buildAuthNode(opts, portOr(*port, 9101), instOr(*instance, "auth-1")))
	case "feed":
		nodes, err = singleNode(buildFeedNode(bgCtx, opts, portOr(*port, 9102), instOr(*instance, "feed-1")))
	case "search":
		nodes, err = singleNode(buildSearchNode(opts, portOr(*port, 9104), instOr(*instance, "search-1")))
	case "notify":
		nodes, err = singleNode(buildNotifyNode(bgCtx, opts, portOr(*port, 9105), instOr(*instance, "notify-1")))
	default:
		log.Fatalf("unsupported --service %q (expected all, web, auth, feed, search, notify)", svc)
	}
	if err != nil {
		log.Fatalf("init %s: %v", svc, err)
	}

	errCh := make(chan error, len(nodes))
	for _, n := range nodes {
		node := n
		go func() {
			log.Printf("[%s] listening on %s", node.name, node.server.Addr)
			if err := node.server.ListenAndServe(); err != nil && !errors.Is(err, http.ErrServerClosed) {
				errCh <- fmt.Errorf("%s: %w", node.name, err)
			}
		}()
	}

	sigCh := make(chan os.Signal, 2)
	signal.Notify(sigCh, syscall.SIGINT, syscall.SIGTERM)

	select {
	case sig := <-sigCh:
		log.Printf("received %s, shutting down %d service(s)...", sig, len(nodes))
	case err := <-errCh:
		log.Printf("fatal server error: %v", err)
	}

	bgCancel()
	ctx, cancel := context.WithTimeout(context.Background(), 5*time.Second)
	defer cancel()

	var wg sync.WaitGroup
	for _, n := range nodes {
		node := n
		wg.Add(1)
		go func() {
			defer wg.Done()
			_ = node.server.Shutdown(ctx)
			node.close()
		}()
	}
	wg.Wait()
}

func buildAllNodes(bgCtx context.Context, opts nodeOpts) ([]runningNode, error) {
	opts.authURL = "http://127.0.0.1:9101"
	opts.searchURL = "http://127.0.0.1:9104"
	opts.notifyURL = "http://127.0.0.1:9105"

	builders := []func() (runningNode, error){
		func() (runningNode, error) { return buildWebNode(opts, 9100, "web-1") },
		func() (runningNode, error) { return buildNotifyNode(bgCtx, opts, 9105, "notify-1") },
		func() (runningNode, error) { return buildSearchNode(opts, 9104, "search-1") },
		func() (runningNode, error) { return buildAuthNode(opts, 9101, "auth-1") },
		func() (runningNode, error) { return buildFeedNode(bgCtx, opts, 9102, "feed-1") },
		func() (runningNode, error) { return buildFeedNode(bgCtx, opts, 9103, "feed-2") },
	}

	nodes := make([]runningNode, 0, len(builders))
	for _, b := range builders {
		n, err := b()
		if err != nil {
			for _, started := range nodes {
				started.close()
			}
			return nil, err
		}
		nodes = append(nodes, n)
	}
	return nodes, nil
}

func buildWebNode(opts nodeOpts, port int, instance string) (runningNode, error) {
	tracer := telemetry.NewTracer("social-web", instance, opts.tempoURL)
	svc, err := web.NewService(web.Config{
		Instance: instance,
		Tracer:   tracer,
	})
	if err != nil {
		tracer.Close()
		return runningNode{}, err
	}
	mux := http.NewServeMux()
	svc.RegisterRoutes(mux)
	return newRunningNode("social-web/"+instance, opts.bind, port, mux, func() {
		tracer.Close()
	}), nil
}

func buildAuthNode(opts nodeOpts, port int, instance string) (runningNode, error) {
	db, err := storage.OpenPostgres(opts.postgresDSN, "auth")
	if err != nil {
		return runningNode{}, err
	}
	store, err := auth.NewStore(db)
	if err != nil {
		_ = db.Close()
		return runningNode{}, err
	}
	rdb, err := cache.OpenRedis(opts.redisAddr, "", 0)
	if err != nil {
		_ = db.Close()
		return runningNode{}, err
	}
	tracer := telemetry.NewTracer("social-auth", instance, opts.tempoURL)
	logs := telemetry.NewLogShipper("social-auth", instance, opts.lokiURL)
	svc := auth.NewService(store, auth.Config{
		Instance:  instance,
		JWTSecret: opts.jwtSecret,
		NotifyURL: opts.notifyURL,
		Cache:     rdb,
		Tracer:    tracer,
		Logs:      logs,
	})
	mux := http.NewServeMux()
	svc.RegisterRoutes(mux)
	return newRunningNode("social-auth/"+instance, opts.bind, port, mux, func() {
		tracer.Close()
		logs.Close()
		_ = rdb.Close()
		_ = db.Close()
	}), nil
}

func buildFeedNode(bgCtx context.Context, opts nodeOpts, port int, instance string) (runningNode, error) {
	db, err := storage.OpenPostgres(opts.postgresDSN, "feed")
	if err != nil {
		return runningNode{}, err
	}
	store, err := feed.NewStore(db)
	if err != nil {
		_ = db.Close()
		return runningNode{}, err
	}
	rdb, err := cache.OpenRedis(opts.redisAddr, "", 0)
	if err != nil {
		_ = db.Close()
		return runningNode{}, err
	}
	tracer := telemetry.NewTracer("social-feed", instance, opts.tempoURL)
	logs := telemetry.NewLogShipper("social-feed", instance, opts.lokiURL)
	svc := feed.NewService(store, feed.Config{
		Instance:  instance,
		JWTSecret: opts.jwtSecret,
		AuthURL:   opts.authURL,
		SearchURL: opts.searchURL,
		NotifyURL: opts.notifyURL,
		Cache:     rdb,
		Tracer:    tracer,
		Logs:      logs,
	})
	svc.StartBackgroundRanker(bgCtx)
	mux := http.NewServeMux()
	svc.RegisterRoutes(mux)
	return newRunningNode("social-feed/"+instance, opts.bind, port, mux, func() {
		tracer.Close()
		logs.Close()
		_ = rdb.Close()
		_ = db.Close()
	}), nil
}

func buildSearchNode(opts nodeOpts, port int, instance string) (runningNode, error) {
	db, err := storage.OpenPostgres(opts.postgresDSN, "search")
	if err != nil {
		return runningNode{}, err
	}
	store, err := search.NewStore(db)
	if err != nil {
		_ = db.Close()
		return runningNode{}, err
	}
	rdb, err := cache.OpenRedis(opts.redisAddr, "", 0)
	if err != nil {
		_ = db.Close()
		return runningNode{}, err
	}
	tracer := telemetry.NewTracer("social-search", instance, opts.tempoURL)
	logs := telemetry.NewLogShipper("social-search", instance, opts.lokiURL)
	svc := search.NewService(store, search.Config{
		Instance: instance,
		Cache:    rdb,
		Tracer:   tracer,
		Logs:     logs,
	})
	mux := http.NewServeMux()
	svc.RegisterRoutes(mux)
	return newRunningNode("social-search/"+instance, opts.bind, port, mux, func() {
		tracer.Close()
		logs.Close()
		_ = rdb.Close()
		_ = db.Close()
	}), nil
}

func buildNotifyNode(bgCtx context.Context, opts nodeOpts, port int, instance string) (runningNode, error) {
	db, err := storage.OpenPostgres(opts.postgresDSN, "notify")
	if err != nil {
		return runningNode{}, err
	}
	store, err := notify.NewStore(db)
	if err != nil {
		_ = db.Close()
		return runningNode{}, err
	}
	rdb, err := cache.OpenRedis(opts.redisAddr, "", 0)
	if err != nil {
		_ = db.Close()
		return runningNode{}, err
	}
	tracer := telemetry.NewTracer("social-notify", instance, opts.tempoURL)
	logs := telemetry.NewLogShipper("social-notify", instance, opts.lokiURL)
	svc := notify.NewService(store, notify.Config{
		Instance:  instance,
		JWTSecret: opts.jwtSecret,
		Cache:     rdb,
		Tracer:    tracer,
		Logs:      logs,
	})
	svc.StartPubSubListener(bgCtx)
	mux := http.NewServeMux()
	svc.RegisterRoutes(mux)
	return newRunningNode("social-notify/"+instance, opts.bind, port, mux, func() {
		tracer.Close()
		logs.Close()
		_ = rdb.Close()
		_ = db.Close()
	}), nil
}

func newRunningNode(name, bind string, port int, handler http.Handler, closeFn func()) runningNode {
	return runningNode{
		name: name,
		server: &http.Server{
			Addr:              fmt.Sprintf("%s:%d", bind, port),
			Handler:           handler,
			ReadHeaderTimeout: 5 * time.Second,
			IdleTimeout:       60 * time.Second,
		},
		close: closeFn,
	}
}

func singleNode(n runningNode, err error) ([]runningNode, error) {
	if err != nil {
		return nil, err
	}
	return []runningNode{n}, nil
}

func envOr(key, fallback string) string {
	if v := strings.TrimSpace(os.Getenv(key)); v != "" {
		return v
	}
	return fallback
}

func portOr(val, fallback int) int {
	if val > 0 {
		return val
	}
	return fallback
}

func instOr(val, fallback string) string {
	if strings.TrimSpace(val) != "" {
		return strings.TrimSpace(val)
	}
	return fallback
}

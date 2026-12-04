package main

import (
	"bytes"
	"context"
	"encoding/json"
	"flag"
	"fmt"
	"io"
	"log"
	"math/rand/v2"
	"net/http"
	"os/signal"
	"sort"
	"strings"
	"sync"
	"syscall"
	"time"
)

type statsCollector struct {
	mu          sync.Mutex
	total       int
	errors      int
	statusCode  map[int]int
	replicas    map[string]int
	cacheStates map[string]int
	encodings   map[string]int
	latenciesMs []float64
}

func newStats() *statsCollector {
	return &statsCollector{
		statusCode:  make(map[int]int),
		replicas:    make(map[string]int),
		cacheStates: make(map[string]int),
		encodings:   make(map[string]int),
		latenciesMs: make([]float64, 0, 2048),
	}
}

func (s *statsCollector) record(resp *http.Response, err error, dur time.Duration) {
	s.mu.Lock()
	defer s.mu.Unlock()
	s.total++
	if err != nil || resp == nil {
		s.errors++
		return
	}
	s.statusCode[resp.StatusCode]++
	if rep := resp.Header.Get("X-Social-Replica"); rep != "" {
		s.replicas[rep]++
	}
	if cs := resp.Header.Get("X-Cache"); cs != "" {
		s.cacheStates[cs]++
	}
	if enc := resp.Header.Get("Content-Encoding"); enc != "" {
		s.encodings[enc]++
	}
	if len(s.latenciesMs) < 100000 {
		s.latenciesMs = append(s.latenciesMs, float64(dur.Microseconds())/1000.0)
	}
}

func (s *statsCollector) snapshot() map[string]any {
	s.mu.Lock()
	defer s.mu.Unlock()
	lat := append([]float64(nil), s.latenciesMs...)
	sort.Float64s(lat)
	pct := func(p float64) float64 {
		if len(lat) == 0 {
			return 0
		}
		idx := int(float64(len(lat)-1) * p)
		return float64(int(lat[idx]*100)) / 100
	}
	return map[string]any{
		"total_requests": s.total,
		"transport_errs": s.errors,
		"status_codes":   s.statusCode,
		"replicas":       s.replicas,
		"cache_states":   s.cacheStates,
		"encodings":      s.encodings,
		"latency_ms": map[string]float64{
			"p50": pct(0.50),
			"p95": pct(0.95),
			"p99": pct(0.99),
		},
	}
}

func main() {
	var (
		gateway  = flag.String("gateway", "http://127.0.0.1:8081", "Aurora API Gateway base URL")
		rps      = flag.Int("rps", 15, "target requests per second")
		duration = flag.Duration("duration", 30*time.Second, "run duration (0 = run forever)")
		workers  = flag.Int("workers", 8, "concurrent worker goroutines")
	)
	flag.Parse()

	base := strings.TrimRight(*gateway, "/")
	if *rps <= 0 {
		*rps = 10
	}
	if *workers <= 0 {
		*workers = 4
	}

	client := &http.Client{
		Timeout: 5 * time.Second,
		Transport: &http.Transport{
			MaxIdleConns:        128,
			MaxIdleConnsPerHost: 128,
			IdleConnTimeout:     60 * time.Second,
			DisableCompression:  true,
		},
	}

	users := []string{"alice", "bob", "carol", "dave", "eve", "frank", "grace", "heidi"}
	tokens := loginSeedUsers(client, base, users)
	if len(tokens) == 0 {
		log.Fatalf("could not login any seed user against %s", base)
	}
	log.Printf("authenticated %d seed users against %s (target %d RPS)", len(tokens), base, *rps)

	ctx, cancel := signal.NotifyContext(context.Background(), syscall.SIGINT, syscall.SIGTERM)
	defer cancel()
	if *duration > 0 {
		var tCancel context.CancelFunc
		ctx, tCancel = context.WithTimeout(ctx, *duration)
		defer tCancel()
	}

	stats := newStats()
	jobs := make(chan int, *rps*2)

	var wg sync.WaitGroup
	for w := 0; w < *workers; w++ {
		wg.Add(1)
		go func() {
			defer wg.Done()
			for step := range jobs {
				runScenario(ctx, client, base, users, tokens, step, stats)
			}
		}()
	}

	interval := time.Second / time.Duration(*rps)
	ticker := time.NewTicker(interval)
	defer ticker.Stop()

	seq := 0
loop:
	for {
		select {
		case <-ctx.Done():
			break loop
		case <-ticker.C:
			seq++
			select {
			case jobs <- seq:
			default:
			}
		}
	}
	close(jobs)
	wg.Wait()

	out, _ := json.MarshalIndent(stats.snapshot(), "", "  ")
	fmt.Println(string(out))
}

func loginSeedUsers(client *http.Client, base string, users []string) map[string]string {
	tokens := make(map[string]string, len(users))
	for _, u := range users {
		body, _ := json.Marshal(map[string]string{
			"username": u,
			"password": "SocialPass2026!",
		})
		for attempt := 0; attempt < 3; attempt++ {
			resp, err := client.Post(base+"/api/social/auth/login", "application/json", bytes.NewReader(body))
			if err != nil {
				time.Sleep(300 * time.Millisecond)
				continue
			}
			raw, _ := io.ReadAll(resp.Body)
			_ = resp.Body.Close()
			if resp.StatusCode == http.StatusTooManyRequests {
				time.Sleep(1100 * time.Millisecond)
				continue
			}
			if resp.StatusCode == http.StatusOK {
				var parsed struct {
					Token string `json:"token"`
				}
				if json.Unmarshal(raw, &parsed) == nil && parsed.Token != "" {
					tokens[u] = parsed.Token
				}
			}
			break
		}
		time.Sleep(220 * time.Millisecond)
	}
	return tokens
}

func runScenario(ctx context.Context, client *http.Client, base string, users []string, tokens map[string]string, step int, stats *statsCollector) {
	user := users[rand.IntN(len(users))]
	tok := tokens[user]
	if tok == "" {
		for _, t := range tokens {
			tok = t
			break
		}
	}

	roll := rand.IntN(100)
	var req *http.Request
	var err error

	switch {
	case roll < 22:
		offset := (rand.IntN(3)) * 15
		req, err = http.NewRequestWithContext(ctx, http.MethodGet, fmt.Sprintf("%s/api/social/feed?limit=15&offset=%d", base, offset), nil)
		if req != nil {
			req.Header.Set("Accept-Encoding", "zstd, gzip")
		}
	case roll < 38:
		cursor := (1 + rand.IntN(3)) * 15
		req, err = http.NewRequestWithContext(ctx, http.MethodGet, fmt.Sprintf("%s/api/social/feed/prefetch?cursor=%d&limit=15", base, cursor), nil)
		if req != nil {
			req.Header.Set("Authorization", "Bearer "+tok)
			req.Header.Set("Accept-Encoding", "zstd, gzip")
		}
	case roll < 48:
		postID := 1 + rand.IntN(120)
		req, err = http.NewRequestWithContext(ctx, http.MethodGet, fmt.Sprintf("%s/api/social/posts/%d", base, postID), nil)
		if req != nil {
			req.Header.Set("Authorization", "Bearer "+tok)
			req.Header.Set("Accept-Encoding", "gzip")
		}
	case roll < 58:
		terms := []string{"coffee", "design", "photography", "sourdough", "running", "books", "music", "startups"}
		term := terms[rand.IntN(len(terms))]
		req, err = http.NewRequestWithContext(ctx, http.MethodGet, fmt.Sprintf("%s/api/social/search?q=%s", base, term), nil)
		if req != nil {
			req.Header.Set("Accept-Encoding", "gzip")
		}
	case roll < 64:
		req, err = http.NewRequestWithContext(ctx, http.MethodGet, base+"/api/social/search/trending", nil)
	case roll < 74:
		postID := 1 + rand.IntN(120)
		req, err = http.NewRequestWithContext(ctx, http.MethodPost, fmt.Sprintf("%s/api/social/posts/%d/like", base, postID), nil)
		if req != nil {
			req.Header.Set("Authorization", "Bearer "+tok)
		}
	case roll < 81:
		postID := 1 + rand.IntN(120)
		replies := []string{
			"Totally agree with this — made my morning reading it.",
			"Bookmarking this for the weekend, thanks for sharing!",
			"Have you tried the neighborhood spot near the river too?",
			"Such a great perspective, couldn't have said it better.",
			"Needed this reminder today!",
		}
		payload, _ := json.Marshal(map[string]string{
			"body": replies[step%len(replies)],
		})
		req, err = http.NewRequestWithContext(ctx, http.MethodPost, fmt.Sprintf("%s/api/social/posts/%d/comments", base, postID), bytes.NewReader(payload))
		if req != nil {
			req.Header.Set("Authorization", "Bearer "+tok)
			req.Header.Set("Content-Type", "application/json")
		}
	case roll < 84:
		drafts := []struct {
			title string
			body  string
			tags  string
		}{
			{"Afternoon espresso break", "Tried a lighter roast from Da Lat today — super sweet citrus notes with zero bitterness.", "coffee,lifestyle"},
			{"Weekend photo walk notes", "Caught the last ten minutes of blue hour down by the waterfront. Sometimes leaving the zoom lens at home forces better framing.", "photography,travel"},
			{"Finished a great design essay", "Good interfaces feel invisible until you switch back to a cluttered one and immediately miss the calm.", "design,craft"},
			{"Sunday kitchen experiment", "Made chili crisp noodles from scratch with toasted sesame and black vinegar. Definitely making a double batch next time.", "food,cooking"},
			{"Trail run sunrise", "Crisp air, empty switchbacks, and a thermos of hot tea waiting in the backpack at the overlook.", "running,outdoors"},
			{"New record on the turntable", "Picked up a clean Japanese pressing from a tiny basement shop — warm mids and zero surface noise.", "music,vinyl"},
		}
		d := drafts[step%len(drafts)]
		payload, _ := json.Marshal(map[string]string{
			"title": d.title,
			"body":  d.body,
			"tags":  d.tags,
		})
		req, err = http.NewRequestWithContext(ctx, http.MethodPost, base+"/api/social/posts", bytes.NewReader(payload))
		if req != nil {
			req.Header.Set("Authorization", "Bearer "+tok)
			req.Header.Set("Content-Type", "application/json")
		}
	case roll < 92:
		req, err = http.NewRequestWithContext(ctx, http.MethodGet, base+"/api/social/notifications?limit=10", nil)
		if req != nil {
			req.Header.Set("Authorization", "Bearer "+tok)
		}
	case roll < 95:
		target := users[rand.IntN(len(users))]
		if target == user {
			target = "alice"
		}
		req, err = http.NewRequestWithContext(ctx, http.MethodPost, fmt.Sprintf("%s/api/social/auth/users/%s/follow", base, target), nil)
		if req != nil {
			req.Header.Set("Authorization", "Bearer "+tok)
		}
	case roll < 97:
		req, err = http.NewRequestWithContext(ctx, http.MethodGet, base+"/api/social/posts/1", nil)
		if req != nil {
			req.Header.Set("Authorization", "Bearer invalid.jwt.signature")
		}
	case roll < 99:
		req, err = http.NewRequestWithContext(ctx, http.MethodGet, base+"/api/social/search?q=union%20select%201,2,3--", nil)
	default:
		req, err = http.NewRequestWithContext(ctx, http.MethodGet, base+"/api/social/search?q=boom", nil)
	}

	if err != nil || req == nil {
		return
	}
	start := time.Now()
	resp, err := client.Do(req)
	dur := time.Since(start)
	if resp != nil {
		_, _ = io.Copy(io.Discard, resp.Body)
		_ = resp.Body.Close()
	}
	stats.record(resp, err, dur)
}

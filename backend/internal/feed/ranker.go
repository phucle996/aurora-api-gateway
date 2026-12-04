package feed

import (
	"context"
	"encoding/json"
	"fmt"
	"net/http"
	"strconv"
	"strings"
	"time"

	"aurora-backend/internal/platform/telemetry"

	"github.com/redis/go-redis/v9"
)

const (
	keyGlobalRanked = "feed:ranked:global"
	keyTagPrefix    = "feed:ranked:tag:"
	keyUserPrefix   = "feed:ranked:user:"
	keyPostCard     = "post:card:"
)

func ComputeRankScore(createdAt time.Time, likes, comments int64, followedAuthor bool) float64 {
	score := float64(createdAt.Unix()) + float64(likes)*900.0 + float64(comments)*1800.0
	if followedAuthor {
		score += 7200.0
	}
	return score
}

func (s *Service) StartBackgroundRanker(ctx context.Context) {
	if !s.cache.Enabled() {
		return
	}
	s.precomputeGlobalFeed(ctx)
	go func() {
		ticker := time.NewTicker(12 * time.Second)
		defer ticker.Stop()
		for {
			select {
			case <-ctx.Done():
				return
			case <-ticker.C:
				s.precomputeGlobalFeed(ctx)
			}
		}
	}()
}

func (s *Service) precomputeGlobalFeed(ctx context.Context) {
	items, err := s.store.ListRecentForRanking(ctx, 500)
	if err != nil || len(items) == 0 {
		return
	}
	pipe := s.cache.Raw().Pipeline()
	globalMembers := make([]redis.Z, 0, len(items))
	tagMembers := make(map[string][]redis.Z)

	for _, it := range items {
		score := ComputeRankScore(it.CreatedAt, it.Post.LikeCount, it.Post.CommentCount, false)
		member := strconv.FormatInt(it.Post.ID, 10)
		globalMembers = append(globalMembers, redis.Z{Score: score, Member: member})
		for _, t := range splitTags(it.Post.Tags) {
			tagMembers[t] = append(tagMembers[t], redis.Z{Score: score, Member: member})
		}
		if raw, err := json.Marshal(it.Post); err == nil {
			pipe.Set(ctx, keyPostCard+member, raw, 90*time.Second)
		}
	}

	pipe.ZAdd(ctx, keyGlobalRanked, globalMembers...)
	pipe.ZRemRangeByRank(ctx, keyGlobalRanked, 0, -501)
	pipe.Expire(ctx, keyGlobalRanked, 5*time.Minute)

	for tag, zs := range tagMembers {
		k := keyTagPrefix + tag
		pipe.ZAdd(ctx, k, zs...)
		pipe.ZRemRangeByRank(ctx, k, 0, -251)
		pipe.Expire(ctx, k, 5*time.Minute)
	}
	_, _ = pipe.Exec(ctx)
}

func (s *Service) writeThroughPostRank(ctx context.Context, sc telemetry.SpanContext, post FeedPostProjection, created time.Time) {
	if !s.cache.Enabled() {
		return
	}
	_, end := s.tracer.StartChildSpan(sc, "redis.rank_write_through", telemetry.SpanKindClient)
	score := ComputeRankScore(created, post.LikeCount, post.CommentCount, false)
	member := strconv.FormatInt(post.ID, 10)

	pipe := s.cache.Raw().Pipeline()
	pipe.ZAdd(ctx, keyGlobalRanked, redis.Z{Score: score, Member: member})
	for _, t := range splitTags(post.Tags) {
		pipe.ZAdd(ctx, keyTagPrefix+t, redis.Z{Score: score, Member: member})
	}
	if raw, err := json.Marshal(post); err == nil {
		pipe.Set(ctx, keyPostCard+member, raw, 90*time.Second)
	}
	pipe.Del(ctx, keyUserPrefix+post.Author)
	_, err := pipe.Exec(ctx)
	end(err, telemetry.Attr{Key: "cache.system", Val: "redis"})
}

func (s *Service) removePostFromRank(ctx context.Context, sc telemetry.SpanContext, postID int64, tags, author string) {
	if !s.cache.Enabled() {
		return
	}
	_, end := s.tracer.StartChildSpan(sc, "redis.rank_remove", telemetry.SpanKindClient)
	member := strconv.FormatInt(postID, 10)
	pipe := s.cache.Raw().Pipeline()
	pipe.ZRem(ctx, keyGlobalRanked, member)
	for _, t := range splitTags(tags) {
		pipe.ZRem(ctx, keyTagPrefix+t, member)
	}
	pipe.Del(ctx, keyPostCard+member, keyUserPrefix+author)
	_, err := pipe.Exec(ctx)
	end(err, telemetry.Attr{Key: "cache.system", Val: "redis"})
}

type rankedFeedResult struct {
	Items       []FeedPostProjection
	Total       int64
	Source      string
	CacheHits   int
	CacheMisses int
}

func (s *Service) readRankedFeed(ctx context.Context, sc telemetry.SpanContext, viewer, tag string, limit, offset int) (rankedFeedResult, error) {
	if !s.cache.Enabled() {
		items, total, err := s.store.ListFeed(ctx, limit, offset, tag, "")
		return rankedFeedResult{Items: items, Total: total, Source: "postgres_direct"}, err
	}

	zsetKey := keyGlobalRanked
	source := "redis_ranked_global"
	if cleanTag := strings.ToLower(strings.TrimSpace(tag)); cleanTag != "" {
		zsetKey = keyTagPrefix + cleanTag
		source = "redis_ranked_tag"
	} else if viewer != "" {
		zsetKey = keyUserPrefix + viewer
		source = "redis_ranked_personalized"
		if err := s.ensurePersonalizedTimeline(ctx, sc, viewer, zsetKey); err != nil {
			zsetKey = keyGlobalRanked
			source = "redis_ranked_global"
		}
	}

	_, endRange := s.tracer.StartChildSpan(sc, "redis.zrevrange_feed", telemetry.SpanKindClient)
	pipe := s.cache.Raw().Pipeline()
	rangeCmd := pipe.ZRevRange(ctx, zsetKey, int64(offset), int64(offset+limit-1))
	cardCmd := pipe.ZCard(ctx, zsetKey)
	_, pipeErr := pipe.Exec(ctx)
	endRange(pipeErr, telemetry.Attr{Key: "cache.system", Val: "redis"}, telemetry.Attr{Key: "redis.key", Val: zsetKey})

	idStrs := rangeCmd.Val()
	total := cardCmd.Val()
	if pipeErr != nil || total == 0 {
		_, endDB := s.tracer.StartChildSpan(sc, "postgres.feed_fallback_cte", telemetry.SpanKindInternal)
		items, dbTotal, err := s.store.ListFeed(ctx, limit, offset, tag, "")
		endDB(err, telemetry.Attr{Key: "db.system", Val: "postgresql"})
		return rankedFeedResult{Items: items, Total: dbTotal, Source: "postgres_fallback"}, err
	}
	if len(idStrs) == 0 {
		return rankedFeedResult{Items: []FeedPostProjection{}, Total: total, Source: source}, nil
	}

	cardKeys := make([]string, len(idStrs))
	ids := make([]int64, len(idStrs))
	for i, sID := range idStrs {
		cardKeys[i] = keyPostCard + sID
		ids[i], _ = strconv.ParseInt(sID, 10, 64)
	}

	_, endMGet := s.tracer.StartChildSpan(sc, "redis.mget_post_cards", telemetry.SpanKindClient)
	vals, mgetErr := s.cache.Raw().MGet(ctx, cardKeys...).Result()
	hydrated := make(map[int64]FeedPostProjection, len(ids))
	missing := make([]int64, 0)
	hits := 0

	if mgetErr == nil {
		for i, v := range vals {
			if raw, ok := v.(string); ok {
				var p FeedPostProjection
				if json.Unmarshal([]byte(raw), &p) == nil {
					hydrated[p.ID] = p
					hits++
					continue
				}
			}
			missing = append(missing, ids[i])
		}
	} else {
		missing = ids
	}
	endMGet(mgetErr,
		telemetry.Attr{Key: "cache.system", Val: "redis"},
		telemetry.Attr{Key: "cache.hits", Val: strconv.Itoa(hits)},
		telemetry.Attr{Key: "cache.misses", Val: strconv.Itoa(len(missing))},
	)

	if len(missing) > 0 {
		_, endHydrate := s.tracer.StartChildSpan(sc, "postgres.hydrate_posts_cte", telemetry.SpanKindInternal)
		fromDB, err := s.store.HydratePostsByIDs(ctx, missing)
		endHydrate(err, telemetry.Attr{Key: "db.system", Val: "postgresql"}, telemetry.Attr{Key: "db.rows", Val: strconv.Itoa(len(fromDB))})
		if err != nil {
			return rankedFeedResult{}, err
		}
		if len(fromDB) > 0 {
			_, endFill := s.tracer.StartChildSpan(sc, "redis.backfill_post_cards", telemetry.SpanKindClient)
			fillPipe := s.cache.Raw().Pipeline()
			for id, p := range fromDB {
				hydrated[id] = p
				if raw, err := json.Marshal(p); err == nil {
					fillPipe.Set(ctx, keyPostCard+strconv.FormatInt(id, 10), raw, 90*time.Second)
				}
			}
			_, fillErr := fillPipe.Exec(ctx)
			endFill(fillErr, telemetry.Attr{Key: "cache.system", Val: "redis"})
		}
	}

	ordered := make([]FeedPostProjection, 0, len(ids))
	for _, id := range ids {
		if p, ok := hydrated[id]; ok {
			ordered = append(ordered, p)
		}
	}
	return rankedFeedResult{
		Items:       ordered,
		Total:       total,
		Source:      source,
		CacheHits:   hits,
		CacheMisses: len(missing),
	}, nil
}

func (s *Service) ensurePersonalizedTimeline(ctx context.Context, sc telemetry.SpanContext, viewer, zsetKey string) error {
	_, endCheck := s.tracer.StartChildSpan(sc, "redis.exists_user_timeline", telemetry.SpanKindClient)
	n, err := s.cache.Raw().Exists(ctx, zsetKey).Result()
	endCheck(err, telemetry.Attr{Key: "cache.system", Val: "redis"}, telemetry.Attr{Key: "cache.hit", Val: strconv.FormatBool(n > 0)})
	if err != nil {
		return err
	}
	if n > 0 {
		return nil
	}

	followed := s.fetchFollowingSet(ctx, sc, viewer)

	_, endDB := s.tracer.StartChildSpan(sc, "postgres.compute_user_feed_cte", telemetry.SpanKindInternal)
	candidates, err := s.store.ListRecentForRanking(ctx, 250)
	endDB(err, telemetry.Attr{Key: "db.system", Val: "postgresql"}, telemetry.Attr{Key: "feed.candidates", Val: strconv.Itoa(len(candidates))})
	if err != nil || len(candidates) == 0 {
		return err
	}

	_, endBuild := s.tracer.StartChildSpan(sc, "redis.zadd_user_timeline", telemetry.SpanKindClient)
	members := make([]redis.Z, 0, len(candidates))
	pipe := s.cache.Raw().Pipeline()
	for _, c := range candidates {
		score := ComputeRankScore(c.CreatedAt, c.Post.LikeCount, c.Post.CommentCount, followed[c.Post.Author])
		idStr := strconv.FormatInt(c.Post.ID, 10)
		members = append(members, redis.Z{Score: score, Member: idStr})
	}
	pipe.ZAdd(ctx, zsetKey, members...)
	pipe.Expire(ctx, zsetKey, 45*time.Second)
	_, err = pipe.Exec(ctx)
	endBuild(err, telemetry.Attr{Key: "cache.system", Val: "redis"}, telemetry.Attr{Key: "feed.following_count", Val: strconv.Itoa(len(followed))})
	return err
}

func (s *Service) fetchFollowingSet(ctx context.Context, parent telemetry.SpanContext, viewer string) map[string]bool {
	out := make(map[string]bool)
	if s.authURL == "" || viewer == "" {
		return out
	}
	rpcSC, endRPC := s.tracer.StartChildSpan(parent, "rpc.auth.following", telemetry.SpanKindClient)
	req, err := http.NewRequestWithContext(ctx, http.MethodGet, fmt.Sprintf("%s/internal/following/%s", s.authURL, viewer), nil)
	if err != nil {
		endRPC(err)
		return out
	}
	telemetry.Inject(req, rpcSC)
	resp, err := s.client.Do(req)
	if err != nil {
		endRPC(err, telemetry.Attr{Key: "peer.service", Val: "social-auth"})
		return out
	}
	defer resp.Body.Close()

	var parsed struct {
		Following []string `json:"following"`
	}
	if json.NewDecoder(resp.Body).Decode(&parsed) == nil {
		for _, u := range parsed.Following {
			out[u] = true
		}
	}
	endRPC(nil, telemetry.Attr{Key: "peer.service", Val: "social-auth"}, telemetry.Attr{Key: "auth.following_len", Val: strconv.Itoa(len(out))})
	return out
}

func splitTags(raw string) []string {
	if strings.TrimSpace(raw) == "" {
		return nil
	}
	parts := strings.Split(raw, ",")
	out := make([]string, 0, len(parts))
	for _, p := range parts {
		if t := strings.ToLower(strings.TrimSpace(p)); t != "" {
			out = append(out, t)
		}
	}
	return out
}

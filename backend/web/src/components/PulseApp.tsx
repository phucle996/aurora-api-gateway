"use client";

import { useCallback, useEffect, useRef, useState } from "react";
import { AnimatePresence, motion } from "framer-motion";
import {
  Activity,
  ArrowLeft,
  BadgeCheck,
  Bell,
  Bookmark,
  Calendar,
  Home,
  Moon,
  RefreshCw,
  Search,
  Sun,
  User,
} from "lucide-react";
import { apiFetch, avatarGradient, formatJoinDate, timeAgo } from "@/lib/api";
import type {
  ActiveView,
  NotificationItem,
  Post,
  PostDetail,
  SearchHit,
  SuggestedUser,
  TrendingTag,
  UserProfile,
} from "@/lib/types";
import { AuthModal, EditProfileModal, ThreadModal } from "./Modals";
import { PostCard, PostSkeleton } from "./PostCard";

interface ToastItem {
  id: number;
  text: string;
}

export function PulseApp() {
  const [view, setView] = useState<ActiveView>("home");
  const [theme, setTheme] = useState<"dark" | "light">("dark");

  const [token, setToken] = useState("");
  const [username, setUsername] = useState("");
  const [me, setMe] = useState<UserProfile | null>(null);

  const [posts, setPosts] = useState<Post[]>([]);
  const [feedTotal, setFeedTotal] = useState(0);
  const [hasMore, setHasMore] = useState(false);
  const [feedLoading, setFeedLoading] = useState(true);
  const [loadingMore, setLoadingMore] = useState(false);
  const [activeTag, setActiveTag] = useState("");

  const [composerTitle, setComposerTitle] = useState("");
  const [composerBody, setComposerBody] = useState("");
  const [composerTags, setComposerTags] = useState("");
  const [publishing, setPublishing] = useState(false);

  const [trending, setTrending] = useState<TrendingTag[]>([]);
  const [suggested, setSuggested] = useState<SuggestedUser[]>([]);

  const [searchQuery, setSearchQuery] = useState("");
  const [quickQuery, setQuickQuery] = useState("");
  const [searchHits, setSearchHits] = useState<SearchHit[]>([]);
  const [searchLabel, setSearchLabel] = useState("");
  const [searching, setSearching] = useState(false);

  const [notifications, setNotifications] = useState<NotificationItem[]>([]);
  const [unreadCount, setUnreadCount] = useState(0);
  const [notifTab, setNotifTab] = useState<"all" | "unread">("all");

  const [bookmarks, setBookmarks] = useState<Post[]>([]);
  const [likedIds, setLikedIds] = useState<Set<number>>(new Set());

  const [profileUser, setProfileUser] = useState("");
  const [profileData, setProfileData] = useState<UserProfile | null>(null);
  const [profilePosts, setProfilePosts] = useState<Post[]>([]);
  const [profileLoading, setProfileLoading] = useState(false);

  const [authModal, setAuthModal] = useState<{ open: boolean; mode: "login" | "register" }>({
    open: false,
    mode: "login",
  });
  const [threadPost, setThreadPost] = useState<PostDetail | null>(null);
  const [editProfileOpen, setEditProfileOpen] = useState(false);
  const [toasts, setToasts] = useState<ToastItem[]>([]);

  const composerTitleRef = useRef<HTMLInputElement>(null);
  const sentinelRef = useRef<HTMLDivElement>(null);
  const prefetchRef = useRef<{
    tag: string;
    cursor: number;
    nextCursor: number;
    hasMore: boolean;
    items: Post[];
    inFlight: boolean;
  }>({ tag: "", cursor: 0, nextCursor: 0, hasMore: false, items: [], inFlight: false });
  const toastSeq = useRef(0);

  const pushToast = useCallback((text: string) => {
    const id = ++toastSeq.current;
    setToasts((prev) => [...prev.slice(-2), { id, text }]);
    setTimeout(() => {
      setToasts((prev) => prev.filter((t) => t.id !== id));
    }, 3200);
  }, []);

  const prefetchNextPage = useCallback(
    async (cursor: number, tag: string, authTok = token) => {
      if (prefetchRef.current.inFlight) return;
      prefetchRef.current.inFlight = true;
      const qs = new URLSearchParams({ cursor: String(cursor), limit: "15" });
      if (tag) qs.set("tag", tag);
      const res = await apiFetch<{
        next_cursor: number;
        has_more: boolean;
        items: Post[];
      }>("GET", `/api/social/feed/prefetch?${qs.toString()}`, authTok);
      prefetchRef.current.inFlight = false;
      if (!res.ok || !res.data) return;
      prefetchRef.current = {
        tag,
        cursor,
        nextCursor: res.data.next_cursor,
        hasMore: res.data.has_more,
        items: res.data.items || [],
        inFlight: false,
      };
    },
    [token]
  );

  const loadFeed = useCallback(
    async (tag: string, offset = 0, append = false, authTok = token) => {
      if (!append) {
        setFeedLoading(true);
        prefetchRef.current = { tag, cursor: 0, nextCursor: 0, hasMore: false, items: [], inFlight: false };
      } else {
        setLoadingMore(true);
      }
      const qs = new URLSearchParams({ limit: "15", offset: String(offset) });
      if (tag) qs.set("tag", tag);
      const res = await apiFetch<{
        total: number;
        next_cursor: number;
        has_more: boolean;
        items: Post[];
      }>("GET", `/api/social/feed?${qs.toString()}`, authTok);
      setFeedLoading(false);
      setLoadingMore(false);
      if (!res.ok || !res.data) return;
      setFeedTotal(res.data.total || 0);
      setHasMore(Boolean(res.data.has_more));
      const items = res.data.items || [];
      setPosts((prev) => {
        if (!append) return items;
        const seen = new Set(prev.map((p) => p.id));
        return [...prev, ...items.filter((p) => !seen.has(p.id))];
      });
      if (res.data.has_more) {
        void prefetchNextPage(res.data.next_cursor ?? offset + items.length, tag, authTok);
      }
    },
    [token, prefetchNextPage]
  );

  const consumePrefetchedOrLoad = useCallback(async () => {
    if (feedLoading || loadingMore || !hasMore) return;
    const buf = prefetchRef.current;
    if (buf.tag === activeTag && buf.items.length > 0) {
      const batch = buf.items;
      const nextCur = buf.nextCursor;
      const more = buf.hasMore;
      prefetchRef.current = {
        tag: activeTag,
        cursor: nextCur,
        nextCursor: nextCur,
        hasMore: more,
        items: [],
        inFlight: false,
      };
      setPosts((prev) => {
        const seen = new Set(prev.map((p) => p.id));
        return [...prev, ...batch.filter((p) => !seen.has(p.id))];
      });
      setHasMore(more);
      if (more) {
        void prefetchNextPage(nextCur, activeTag, token);
      }
      return;
    }
    await loadFeed(activeTag, posts.length, true, token);
  }, [feedLoading, loadingMore, hasMore, activeTag, posts.length, token, prefetchNextPage, loadFeed]);

  useEffect(() => {
    if (view !== "home") return;
    const node = sentinelRef.current;
    if (!node) return;
    const observer = new IntersectionObserver(
      (entries) => {
        if (entries[0]?.isIntersecting) {
          void consumePrefetchedOrLoad();
        }
      },
      { rootMargin: "320px 0px" }
    );
    observer.observe(node);
    return () => observer.disconnect();
  }, [view, consumePrefetchedOrLoad]);

  const loadTrending = useCallback(async () => {
    const res = await apiFetch<{ tags: TrendingTag[] }>("GET", "/api/social/search/trending", "");
    if (res.ok && res.data) setTrending(res.data.tags || []);
  }, []);

  const loadSuggested = useCallback(
    async (authTok = token) => {
      const res = await apiFetch<{ users: SuggestedUser[] }>(
        "GET",
        "/api/social/auth/users?limit=5",
        authTok
      );
      if (res.ok && res.data) setSuggested(res.data.users || []);
    },
    [token]
  );

  const loadNotifications = useCallback(
    async (authTok = token) => {
      if (!authTok) {
        setNotifications([]);
        setUnreadCount(0);
        return;
      }
      const res = await apiFetch<{ unread_count: number; items: NotificationItem[] }>(
        "GET",
        "/api/social/notifications?limit=40",
        authTok
      );
      if (res.ok && res.data) {
        setUnreadCount(res.data.unread_count || 0);
        setNotifications(res.data.items || []);
      }
    },
    [token]
  );

  const loadProfile = useCallback(
    async (target: string, authTok = token) => {
      const handle = target || username || "alice";
      setProfileUser(handle);
      setProfileLoading(true);
      const [pRes, postsRes] = await Promise.all([
        apiFetch<UserProfile>("GET", `/api/social/auth/users/${encodeURIComponent(handle)}`, authTok),
        apiFetch<{ items: Post[] }>(
          "GET",
          `/api/social/feed?limit=25&author=${encodeURIComponent(handle)}`,
          authTok
        ),
      ]);
      setProfileLoading(false);
      setProfileData(pRes.ok ? pRes.data : null);
      setProfilePosts(postsRes.ok && postsRes.data ? postsRes.data.items || [] : []);
    },
    [token, username]
  );

  useEffect(() => {
    const savedTok = localStorage.getItem("pulse_token") || "";
    const savedUser = localStorage.getItem("pulse_user") || "";
    const savedTheme = (localStorage.getItem("pulse_theme") as "dark" | "light") || "dark";
    try {
      const savedBm = JSON.parse(localStorage.getItem("pulse_bookmarks") || "[]");
      if (Array.isArray(savedBm)) setBookmarks(savedBm);
    } catch {}

    setTheme(savedTheme);
    document.documentElement.setAttribute("data-theme", savedTheme);

    if (savedTok && savedUser) {
      setToken(savedTok);
      setUsername(savedUser);
      apiFetch<UserProfile>("GET", "/api/social/auth/me", savedTok).then((r) => {
        if (r.ok && r.data) setMe(r.data);
      });
      loadNotifications(savedTok);
    }
    loadFeed("", 0, false, savedTok);
    loadTrending();
    loadSuggested(savedTok);
  }, []); // eslint-disable-line react-hooks/exhaustive-deps

  useEffect(() => {
    if (!token) return;
    const ctrl = new AbortController();
    let timer: ReturnType<typeof setTimeout> | null = null;

    async function connect() {
      try {
        const resp = await fetch("/api/social/notifications/stream", {
          headers: { Authorization: `Bearer ${token}` },
          signal: ctrl.signal,
        });
        if (!resp.ok || !resp.body) return;
        const reader = resp.body.getReader();
        const dec = new TextDecoder();
        let buf = "";
        while (true) {
          const { done, value } = await reader.read();
          if (done) break;
          buf += dec.decode(value, { stream: true });
          const frames = buf.split("\n\n");
          buf = frames.pop() || "";
          for (const frame of frames) {
            if (!frame.includes("event: notification")) continue;
            const dataLine = frame.split("\n").find((l) => l.startsWith("data: "));
            if (!dataLine) continue;
            try {
              const ev = JSON.parse(dataLine.slice(6)) as NotificationItem;
              if (ev.actor !== username) pushToast(ev.message);
              loadNotifications(token);
            } catch {}
          }
        }
      } catch {
        if (!ctrl.signal.aborted) {
          timer = setTimeout(connect, 4000);
        }
      }
    }

    connect();
    return () => {
      ctrl.abort();
      if (timer) clearTimeout(timer);
    };
  }, [token, username, loadNotifications, pushToast]);

  function toggleTheme() {
    const next = theme === "dark" ? "light" : "dark";
    setTheme(next);
    document.documentElement.setAttribute("data-theme", next);
    localStorage.setItem("pulse_theme", next);
  }

  async function handleAuthSubmit(payload: {
    mode: "login" | "register";
    username: string;
    password: string;
    display_name?: string;
    bio?: string;
  }): Promise<string | null> {
    const endpoint =
      payload.mode === "login" ? "/api/social/auth/login" : "/api/social/auth/register";
    const body =
      payload.mode === "login"
        ? { username: payload.username, password: payload.password }
        : {
            username: payload.username,
            password: payload.password,
            display_name: payload.display_name,
            bio: payload.bio,
          };

    const res = await apiFetch<{ token: string; username?: string; user?: UserProfile }>(
      "POST",
      endpoint,
      "",
      body
    );
    if (!res.ok || !res.data?.token) {
      return res.error || "Authentication failed";
    }
    const uname = res.data.username || res.data.user?.username || payload.username;
    const tok = res.data.token;
    localStorage.setItem("pulse_token", tok);
    localStorage.setItem("pulse_user", uname);
    setToken(tok);
    setUsername(uname);

    const meRes = await apiFetch<UserProfile>("GET", "/api/social/auth/me", tok);
    if (meRes.ok && meRes.data) setMe(meRes.data);
    loadSuggested(tok);
    loadNotifications(tok);
    pushToast(`Welcome back, @${uname}`);
    return null;
  }

  function signOut() {
    localStorage.removeItem("pulse_token");
    localStorage.removeItem("pulse_user");
    setToken("");
    setUsername("");
    setMe(null);
    setNotifications([]);
    setUnreadCount(0);
    loadSuggested("");
    pushToast("Signed out");
  }

  async function handlePublish(e: React.FormEvent) {
    e.preventDefault();
    if (!token) {
      setAuthModal({ open: true, mode: "login" });
      return;
    }
    if (!composerTitle.trim() || !composerBody.trim()) return;
    setPublishing(true);
    const res = await apiFetch<Post>("POST", "/api/social/posts", token, {
      title: composerTitle.trim(),
      body: composerBody.trim(),
      tags: composerTags.replace(/#/g, "").trim(),
    });
    setPublishing(false);
    if (!res.ok || !res.data) {
      pushToast(res.error || "Could not publish post");
      return;
    }
    setComposerTitle("");
    setComposerBody("");
    setComposerTags("");
    setPosts((prev) => [res.data!, ...prev]);
    setFeedTotal((n) => n + 1);
    loadTrending();
    pushToast("Your post is live");
  }

  async function handleToggleLike(postId: number) {
    if (!token) {
      pushToast("Sign in to like posts");
      setAuthModal({ open: true, mode: "login" });
      return;
    }
    const res = await apiFetch<{ liked: boolean; like_count: number }>(
      "POST",
      `/api/social/posts/${postId}/like`,
      token
    );
    if (!res.ok || !res.data) return;
    const { liked, like_count } = res.data;
    setLikedIds((prev) => {
      const next = new Set(prev);
      if (liked) next.add(postId);
      else next.delete(postId);
      return next;
    });
    const updateList = (list: Post[]) =>
      list.map((p) => (p.id === postId ? { ...p, like_count } : p));
    setPosts(updateList);
    setProfilePosts(updateList);
    setBookmarks(updateList);
  }

  function handleToggleBookmark(post: Post) {
    setBookmarks((prev) => {
      const exists = prev.some((p) => p.id === post.id);
      const next = exists ? prev.filter((p) => p.id !== post.id) : [post, ...prev];
      localStorage.setItem("pulse_bookmarks", JSON.stringify(next));
      pushToast(exists ? "Removed from Bookmarks" : "Saved to Bookmarks");
      return next;
    });
  }

  async function handleDeletePost(postId: number) {
    const res = await apiFetch<unknown>("DELETE", `/api/social/posts/${postId}`, token);
    if (!res.ok) return;
    setPosts((prev) => prev.filter((p) => p.id !== postId));
    setProfilePosts((prev) => prev.filter((p) => p.id !== postId));
    pushToast("Post deleted");
  }

  async function handleOpenThread(postId: number) {
    if (!token) {
      pushToast("Sign in to join the conversation");
      setAuthModal({ open: true, mode: "login" });
      return;
    }
    const res = await apiFetch<PostDetail>("GET", `/api/social/posts/${postId}`, token);
    if (!res.ok || !res.data) {
      pushToast("Couldn't open this post");
      return;
    }
    setThreadPost(res.data);
  }

  async function handleReply(postId: number, body: string): Promise<boolean> {
    const res = await apiFetch<unknown>("POST", `/api/social/posts/${postId}/comments`, token, {
      body,
    });
    if (!res.ok) {
      pushToast("Couldn't post reply");
      return false;
    }
    const bump = (list: Post[]) =>
      list.map((p) => (p.id === postId ? { ...p, comment_count: (p.comment_count || 0) + 1 } : p));
    setPosts(bump);
    setProfilePosts(bump);
    const updated = await apiFetch<PostDetail>("GET", `/api/social/posts/${postId}`, token);
    if (updated.ok && updated.data) setThreadPost(updated.data);
    return true;
  }

  async function handleToggleFollow(target: string) {
    if (!token) {
      setAuthModal({ open: true, mode: "login" });
      return;
    }
    const res = await apiFetch<{ following: boolean; follower_count: number }>(
      "POST",
      `/api/social/auth/users/${encodeURIComponent(target)}/follow`,
      token
    );
    if (!res.ok || !res.data) return;
    const { following, follower_count } = res.data;
    setSuggested((prev) =>
      prev.map((u) =>
        u.username === target ? { ...u, is_following: following, follower_count } : u
      )
    );
    setProfileData((prev) =>
      prev && prev.username === target
        ? { ...prev, is_following: following, follower_count }
        : prev
    );
  }

  async function runSearch(q: string) {
    const trimmed = q.trim();
    if (!trimmed) return;
    setSearchQuery(trimmed);
    setView("explore");
    setSearching(true);
    setSearchLabel(`Searching for "${trimmed}"...`);
    const res = await apiFetch<{ query: string; count: number; hits: SearchHit[] }>(
      "GET",
      `/api/social/search?q=${encodeURIComponent(trimmed)}`,
      token
    );
    setSearching(false);
    if (!res.ok || !res.data) {
      setSearchLabel("Could not complete search right now.");
      setSearchHits([]);
      return;
    }
    const hits = res.data.hits || [];
    setSearchHits(hits);
    setSearchLabel(`${hits.length} result${hits.length === 1 ? "" : "s"} for "${res.data.query}"`);
  }

  async function handleSaveProfile(displayName: string, bio: string) {
    const res = await apiFetch<UserProfile>("PATCH", "/api/social/auth/me", token, {
      display_name: displayName,
      bio,
    });
    if (res.ok && res.data) {
      setMe(res.data);
      if (profileData?.username === res.data.username) setProfileData(res.data);
      pushToast("Profile updated");
    }
  }

  function openProfile(target: string) {
    setView("profile");
    loadProfile(target);
  }

  function selectTag(tag: string) {
    setActiveTag(tag);
    setView("home");
    loadFeed(tag, 0, false);
  }

  function handleNav(next: ActiveView) {
    setView(next);
    if (next === "home") loadFeed(activeTag, 0, false);
    if (next === "notifications") loadNotifications();
    if (next === "profile") loadProfile(username || "alice");
  }

  const navItems: { id: ActiveView; label: string; icon: typeof Home }[] = [
    { id: "home", label: "Home", icon: Home },
    { id: "explore", label: "Explore", icon: Search },
    { id: "notifications", label: "Notifications", icon: Bell },
    { id: "bookmarks", label: "Bookmarks", icon: Bookmark },
    { id: "profile", label: "Profile", icon: User },
  ];

  const visibleNotifs =
    notifTab === "unread" ? notifications.filter((n) => !n.read) : notifications;

  const pageTitle =
    view === "profile" && profileData
      ? profileData.display_name
      : view.charAt(0).toUpperCase() + view.slice(1);

  return (
    <div className="max-w-[1260px] mx-auto grid grid-cols-1 md:grid-cols-[235px_minmax(0,1fr)] xl:grid-cols-[245px_minmax(0,620px)_320px] justify-center min-h-screen">
      {/* Left Sidebar */}
      <aside className="hidden md:flex sticky top-0 h-screen flex-col justify-between px-4 py-4 border-r border-[var(--border)]">
        <div>
          <button
            type="button"
            onClick={() => {
              setActiveTag("");
              setView("home");
              loadFeed("", 0, false);
            }}
            className="inline-flex items-center gap-2.5 px-2.5 pt-1 pb-4 cursor-pointer"
          >
            <span className="w-8 h-8 rounded-xl bg-gradient-to-br from-blue-600 to-cyan-500 text-white grid place-items-center shadow-md shadow-blue-500/20">
              <Activity className="w-[18px] h-[18px]" strokeWidth={2.5} />
            </span>
            <span className="text-xl font-extrabold tracking-tight">Pulse</span>
          </button>

          <nav className="flex flex-col gap-1" aria-label="Main navigation">
            {navItems.map(({ id, label, icon: Icon }) => {
              const active = view === id;
              return (
                <button
                  key={id}
                  type="button"
                  onClick={() => handleNav(id)}
                  className={`relative flex items-center gap-3.5 px-3.5 py-2.5 rounded-full text-[15.5px] transition-colors cursor-pointer ${
                    active
                      ? "font-bold text-[var(--accent)]"
                      : "font-medium text-[var(--text)] hover:bg-[var(--surface-hover)]"
                  }`}
                >
                  {active && (
                    <motion.span
                      layoutId="nav-active-pill"
                      transition={{ type: "spring", stiffness: 420, damping: 32 }}
                      className="absolute inset-0 rounded-full bg-[var(--accent-soft)]"
                    />
                  )}
                  <Icon className="relative z-10 w-5 h-5" />
                  <span className="relative z-10">{label}</span>
                  {id === "notifications" && unreadCount > 0 && (
                    <motion.span
                      initial={{ scale: 0.6 }}
                      animate={{ scale: 1 }}
                      className="relative z-10 ml-auto px-2 py-0.5 text-[11px] font-bold rounded-full bg-[var(--accent)] text-white"
                    >
                      {unreadCount > 99 ? "99+" : unreadCount}
                    </motion.span>
                  )}
                </button>
              );
            })}
          </nav>

          <motion.button
            whileHover={{ scale: 1.015 }}
            whileTap={{ scale: 0.97 }}
            type="button"
            onClick={() => {
              if (!token) {
                setAuthModal({ open: true, mode: "login" });
                return;
              }
              if (view !== "home") setView("home");
              setTimeout(() => composerTitleRef.current?.focus(), 60);
              window.scrollTo({ top: 0, behavior: "smooth" });
            }}
            className="mt-4 w-full py-2.5 rounded-full bg-[var(--accent)] hover:bg-[var(--accent-hover)] text-white font-bold text-[15px] shadow-md shadow-blue-500/20 cursor-pointer"
          >
            New Post
          </motion.button>
        </div>

        <div className="space-y-2.5">
          <button
            type="button"
            onClick={toggleTheme}
            className="w-full flex items-center justify-center gap-2 py-2 px-3 rounded-full border border-[var(--border)] text-xs font-medium text-[var(--text-muted)] hover:text-[var(--text)] hover:bg-[var(--surface-hover)] transition-colors cursor-pointer"
          >
            {theme === "dark" ? <Sun className="w-3.5 h-3.5" /> : <Moon className="w-3.5 h-3.5" />}
            <span>{theme === "dark" ? "Light appearance" : "Dark appearance"}</span>
          </button>

          <div className="p-2.5 rounded-2xl border border-[var(--border)] bg-[var(--surface)]">
            {token && username ? (
              <div className="flex items-center gap-2.5">
                <div
                  style={{ background: avatarGradient(username) }}
                  className="w-9 h-9 rounded-full text-white font-bold text-sm grid place-items-center shrink-0"
                >
                  {(me?.display_name || username).slice(0, 1).toUpperCase()}
                </div>
                <div className="min-w-0 flex-1">
                  <div className="text-sm font-bold truncate">
                    {me?.display_name || username}
                  </div>
                  <div className="text-xs text-[var(--text-muted)] truncate">@{username}</div>
                </div>
                <button
                  type="button"
                  onClick={signOut}
                  className="text-xs font-semibold text-[var(--accent)] hover:underline shrink-0 cursor-pointer"
                >
                  Sign out
                </button>
              </div>
            ) : (
              <div className="space-y-2">
                <button
                  type="button"
                  onClick={() => setAuthModal({ open: true, mode: "login" })}
                  className="w-full py-2 rounded-full bg-[var(--accent)] hover:bg-[var(--accent-hover)] text-white text-sm font-semibold cursor-pointer"
                >
                  Sign in
                </button>
                <button
                  type="button"
                  onClick={() => setAuthModal({ open: true, mode: "register" })}
                  className="w-full py-1.5 rounded-full border border-[var(--border-strong)] text-sm font-semibold hover:bg-[var(--surface-hover)] cursor-pointer"
                >
                  Create account
                </button>
              </div>
            )}
          </div>
        </div>
      </aside>

      {/* Center Column */}
      <main className="border-r border-[var(--border)] min-w-0 flex flex-col">
        <header className="sticky top-0 z-20 h-14 px-4 sm:px-5 flex items-center justify-between bg-[var(--bg)]/85 backdrop-blur-md border-b border-[var(--border)]">
          <div className="flex items-center gap-2.5 min-w-0">
            {view !== "home" && (
              <button
                type="button"
                onClick={() => setView("home")}
                className="w-8 h-8 rounded-full grid place-items-center text-[var(--text-muted)] hover:bg-[var(--surface-hover)] hover:text-[var(--text)] cursor-pointer"
                aria-label="Back"
              >
                <ArrowLeft className="w-4 h-4" />
              </button>
            )}
            <div className="min-w-0">
              <h1 className="text-[18px] font-extrabold tracking-tight truncate">{pageTitle}</h1>
              {view === "profile" && profileData && (
                <p className="text-xs text-[var(--text-muted)] leading-none mt-0.5">
                  {profilePosts.length} posts
                </p>
              )}
            </div>
          </div>

          <motion.button
            whileTap={{ rotate: 180 }}
            transition={{ duration: 0.35 }}
            type="button"
            onClick={() => {
              if (view === "home") loadFeed(activeTag, 0, false);
              if (view === "notifications") loadNotifications();
              if (view === "profile") loadProfile(profileUser);
              loadTrending();
              loadSuggested();
            }}
            className="w-8 h-8 rounded-full grid place-items-center text-[var(--text-muted)] hover:bg-[var(--surface-hover)] hover:text-[var(--text)] cursor-pointer"
            title="Refresh"
          >
            <RefreshCw className="w-4 h-4" />
          </motion.button>
        </header>

        <AnimatePresence mode="wait">
          {view === "home" && (
            <motion.section
              key="home"
              initial={{ opacity: 0, y: 6 }}
              animate={{ opacity: 1, y: 0 }}
              exit={{ opacity: 0, y: -4 }}
              transition={{ duration: 0.18 }}
            >
              <form
                onSubmit={handlePublish}
                className="flex gap-3 px-4 sm:px-5 py-4 border-b border-[var(--border)]"
              >
                <div
                  style={{ background: avatarGradient(username || "pulse") }}
                  className="w-10 h-10 rounded-full text-white font-bold text-sm grid place-items-center shrink-0"
                >
                  {(me?.display_name || username || "P").slice(0, 1).toUpperCase()}
                </div>
                <div className="flex-1 min-w-0 space-y-2">
                  <input
                    ref={composerTitleRef}
                    type="text"
                    maxLength={120}
                    value={composerTitle}
                    onChange={(e) => setComposerTitle(e.target.value)}
                    placeholder="Add a title..."
                    required
                    className="w-full bg-transparent text-[16px] font-bold outline-none placeholder:text-[var(--text-muted)]"
                  />
                  <textarea
                    rows={3}
                    maxLength={500}
                    value={composerBody}
                    onChange={(e) => setComposerBody(e.target.value)}
                    placeholder="What's on your mind?"
                    required
                    className="w-full bg-transparent text-[15px] outline-none resize-none placeholder:text-[var(--text-muted)]"
                  />
                  <div className="flex items-center justify-between gap-2 pt-2.5 border-t border-[var(--border)]">
                    <input
                      type="text"
                      maxLength={80}
                      value={composerTags}
                      onChange={(e) => setComposerTags(e.target.value)}
                      placeholder="#topics (comma separated)"
                      className="flex-1 min-w-0 rounded-full bg-[var(--surface-soft)] px-3 py-1.5 text-xs outline-none border border-transparent focus:border-[var(--accent)] placeholder:text-[var(--text-muted)]"
                    />
                    <div className="flex items-center gap-2.5">
                      <span className="text-xs text-[var(--text-muted)] tabular-nums">
                        {composerBody.length}/500
                      </span>
                      <motion.button
                        whileTap={{ scale: 0.94 }}
                        type="submit"
                        disabled={publishing}
                        className="px-4 py-1.5 rounded-full bg-[var(--accent)] hover:bg-[var(--accent-hover)] text-white text-sm font-semibold cursor-pointer disabled:opacity-60"
                      >
                        {publishing ? "Posting..." : "Post"}
                      </motion.button>
                    </div>
                  </div>
                </div>
              </form>

              <AnimatePresence>
                {activeTag && (
                  <motion.div
                    initial={{ opacity: 0, height: 0 }}
                    animate={{ opacity: 1, height: "auto" }}
                    exit={{ opacity: 0, height: 0 }}
                    className="overflow-hidden"
                  >
                    <div className="flex items-center justify-between px-5 py-2.5 bg-[var(--accent-soft)] border-b border-[var(--border)] text-sm">
                      <span>
                        Showing posts tagged <strong>#{activeTag}</strong>
                      </span>
                      <button
                        type="button"
                        onClick={() => {
                          setActiveTag("");
                          loadFeed("", 0, false);
                        }}
                        className="text-xs font-semibold text-[var(--accent)] hover:underline cursor-pointer"
                      >
                        Clear filter
                      </button>
                    </div>
                  </motion.div>
                )}
              </AnimatePresence>

              {feedLoading ? (
                <div>
                  <PostSkeleton />
                  <PostSkeleton />
                  <PostSkeleton />
                </div>
              ) : (
                <AnimatePresence initial={false}>
                  {posts.map((p, idx) => (
                    <PostCard
                      key={p.id}
                      post={p}
                      index={idx}
                      currentUser={username}
                      liked={likedIds.has(p.id)}
                      bookmarked={bookmarks.some((b) => b.id === p.id)}
                      onOpenProfile={openProfile}
                      onSelectTag={selectTag}
                      onOpenThread={handleOpenThread}
                      onToggleLike={handleToggleLike}
                      onToggleBookmark={handleToggleBookmark}
                      onShare={(id) => {
                        navigator.clipboard?.writeText(`${location.origin}/#post-${id}`).catch(() => {});
                        pushToast("Post link copied");
                      }}
                      onDelete={handleDeletePost}
                    />
                  ))}
                </AnimatePresence>
              )}

              <div ref={sentinelRef} className="h-2" />
              {!feedLoading && hasMore && (
                <div className="py-5 flex justify-center">
                  <motion.button
                    whileTap={{ scale: 0.96 }}
                    type="button"
                    disabled={loadingMore}
                    onClick={() => void consumePrefetchedOrLoad()}
                    className="px-5 py-2 rounded-full border border-[var(--border-strong)] text-sm font-semibold hover:bg-[var(--surface-hover)] cursor-pointer disabled:opacity-60"
                  >
                    {loadingMore ? "Loading..." : "Show more posts"}
                  </motion.button>
                </div>
              )}
              {!feedLoading && !hasMore && posts.length > 0 && feedTotal > 0 && (
                <div className="py-6 text-center text-xs text-[var(--text-muted)]">
                  You&apos;re all caught up
                </div>
              )}
            </motion.section>
          )}

          {view === "explore" && (
            <motion.section
              key="explore"
              initial={{ opacity: 0, y: 6 }}
              animate={{ opacity: 1, y: 0 }}
              exit={{ opacity: 0, y: -4 }}
              transition={{ duration: 0.18 }}
            >
              <div className="px-5 py-3.5 border-b border-[var(--border)]">
                <form
                  onSubmit={(e) => {
                    e.preventDefault();
                    runSearch(searchQuery);
                  }}
                  className="flex items-center gap-2 rounded-full bg-[var(--surface)] border border-[var(--border)] px-3.5 py-1.5 focus-within:border-[var(--accent)]"
                >
                  <Search className="w-4 h-4 text-[var(--text-muted)] shrink-0" />
                  <input
                    type="search"
                    value={searchQuery}
                    onChange={(e) => setSearchQuery(e.target.value)}
                    placeholder="Search posts, topics, or keywords..."
                    className="flex-1 bg-transparent text-sm outline-none"
                  />
                  <button
                    type="submit"
                    className="px-3.5 py-1 rounded-full bg-[var(--accent)] text-white text-xs font-semibold cursor-pointer"
                  >
                    Search
                  </button>
                </form>
              </div>

              {searchLabel && (
                <div className="px-5 py-2.5 text-xs text-[var(--text-muted)] border-b border-[var(--border)]">
                  {searchLabel}
                </div>
              )}

              {searching ? (
                <div>
                  <PostSkeleton />
                  <PostSkeleton />
                </div>
              ) : searchHits.length > 0 ? (
                searchHits.map((h, idx) => (
                  <motion.article
                    key={h.post_id}
                    initial={{ opacity: 0, y: 8 }}
                    animate={{ opacity: 1, y: 0 }}
                    transition={{ delay: Math.min(idx * 0.03, 0.2) }}
                    className="flex gap-3 px-5 py-4 border-b border-[var(--border)] hover:bg-[var(--surface)]/50 transition-colors"
                  >
                    <button
                      type="button"
                      onClick={() => openProfile(h.author)}
                      style={{ background: avatarGradient(h.author) }}
                      className="w-10 h-10 rounded-full text-white font-bold text-sm grid place-items-center shrink-0 cursor-pointer"
                    >
                      {h.author.slice(0, 1).toUpperCase()}
                    </button>
                    <div className="flex-1 min-w-0">
                      <div className="flex items-center gap-1.5 text-sm">
                        <button
                          type="button"
                          onClick={() => openProfile(h.author)}
                          className="font-bold hover:underline cursor-pointer"
                        >
                          {h.author}
                        </button>
                        <span className="text-[var(--text-muted)]">@{h.author}</span>
                        <span className="text-[var(--text-muted)]">&middot; {timeAgo(h.created_at)}</span>
                      </div>
                      <h3 className="mt-1 font-bold text-base">{h.title}</h3>
                      <p className="mt-1 text-sm text-[var(--text)]/85">{h.snippet}...</p>
                      <button
                        type="button"
                        onClick={() => handleOpenThread(h.post_id)}
                        className="mt-2.5 text-xs font-semibold text-[var(--accent)] hover:underline cursor-pointer"
                      >
                        View conversation
                      </button>
                    </div>
                  </motion.article>
                ))
              ) : (
                <div className="px-5 py-6 space-y-2">
                  <h2 className="text-sm font-bold text-[var(--text-muted)] uppercase tracking-wider mb-3">
                    Popular topics
                  </h2>
                  {trending.map((t) => (
                    <button
                      key={t.tag}
                      type="button"
                      onClick={() => selectTag(t.tag)}
                      className="w-full flex items-center justify-between px-3.5 py-3 rounded-xl bg-[var(--surface)] hover:bg-[var(--surface-hover)] border border-[var(--border)] transition-colors cursor-pointer"
                    >
                      <span className="font-bold text-sm">#{t.tag}</span>
                      <span className="text-xs text-[var(--text-muted)]">{t.count} posts</span>
                    </button>
                  ))}
                </div>
              )}
            </motion.section>
          )}

          {view === "notifications" && (
            <motion.section
              key="notifications"
              initial={{ opacity: 0, y: 6 }}
              animate={{ opacity: 1, y: 0 }}
              exit={{ opacity: 0, y: -4 }}
              transition={{ duration: 0.18 }}
            >
              <div className="flex items-center justify-between px-5 py-2.5 border-b border-[var(--border)]">
                <div className="inline-flex p-0.5 rounded-full bg-[var(--surface)] border border-[var(--border)]">
                  {(["all", "unread"] as const).map((tab) => (
                    <button
                      key={tab}
                      type="button"
                      onClick={() => setNotifTab(tab)}
                      className="relative px-3.5 py-1 text-xs font-semibold rounded-full cursor-pointer"
                    >
                      {notifTab === tab && (
                        <motion.span
                          layoutId="notif-tab-pill"
                          transition={{ type: "spring", stiffness: 460, damping: 34 }}
                          className="absolute inset-0 rounded-full bg-[var(--accent)]"
                        />
                      )}
                      <span
                        className={`relative z-10 capitalize ${
                          notifTab === tab ? "text-white" : "text-[var(--text-muted)]"
                        }`}
                      >
                        {tab}
                      </span>
                    </button>
                  ))}
                </div>
                {token && (
                  <button
                    type="button"
                    onClick={async () => {
                      const r = await apiFetch("POST", "/api/social/notifications/read", token);
                      if (r.ok) {
                        loadNotifications();
                        pushToast("All notifications marked as read");
                      }
                    }}
                    className="text-xs font-semibold text-[var(--accent)] hover:underline cursor-pointer"
                  >
                    Mark all as read
                  </button>
                )}
              </div>

              {!token ? (
                <div className="py-12 text-center text-sm text-[var(--text-muted)]">
                  Sign in to see your notifications.
                </div>
              ) : visibleNotifs.length === 0 ? (
                <div className="py-12 text-center text-sm text-[var(--text-muted)]">
                  You&apos;re all caught up.
                </div>
              ) : (
                visibleNotifs.map((n, idx) => (
                  <motion.div
                    key={n.id}
                    initial={{ opacity: 0, x: -6 }}
                    animate={{ opacity: 1, x: 0 }}
                    transition={{ delay: Math.min(idx * 0.02, 0.18) }}
                    onClick={() => (n.post_id ? handleOpenThread(n.post_id) : openProfile(n.actor))}
                    className={`flex items-start gap-3 px-5 py-3.5 border-b border-[var(--border)] hover:bg-[var(--surface-hover)] transition-colors cursor-pointer ${
                      n.read ? "" : "bg-[var(--accent-soft)]/50"
                    }`}
                  >
                    <div
                      style={{ background: avatarGradient(n.actor) }}
                      className="w-9 h-9 rounded-full text-white font-bold text-xs grid place-items-center shrink-0"
                    >
                      {n.actor.slice(0, 1).toUpperCase()}
                    </div>
                    <div className="flex-1 min-w-0">
                      <p className="text-sm">{n.message}</p>
                      <span className="text-xs text-[var(--text-muted)]">{timeAgo(n.created_at)}</span>
                    </div>
                  </motion.div>
                ))
              )}
            </motion.section>
          )}

          {view === "bookmarks" && (
            <motion.section
              key="bookmarks"
              initial={{ opacity: 0, y: 6 }}
              animate={{ opacity: 1, y: 0 }}
              exit={{ opacity: 0, y: -4 }}
              transition={{ duration: 0.18 }}
            >
              {bookmarks.length === 0 ? (
                <div className="py-14 px-6 text-center text-sm text-[var(--text-muted)]">
                  Save posts you want to revisit later — they&apos;ll appear here.
                </div>
              ) : (
                <AnimatePresence initial={false}>
                  {bookmarks.map((p, idx) => (
                    <PostCard
                      key={p.id}
                      post={p}
                      index={idx}
                      currentUser={username}
                      liked={likedIds.has(p.id)}
                      bookmarked
                      onOpenProfile={openProfile}
                      onSelectTag={selectTag}
                      onOpenThread={handleOpenThread}
                      onToggleLike={handleToggleLike}
                      onToggleBookmark={handleToggleBookmark}
                      onShare={(id) => {
                        navigator.clipboard?.writeText(`${location.origin}/#post-${id}`).catch(() => {});
                        pushToast("Post link copied");
                      }}
                      onDelete={handleDeletePost}
                    />
                  ))}
                </AnimatePresence>
              )}
            </motion.section>
          )}

          {view === "profile" && (
            <motion.section
              key={`profile-${profileUser}`}
              initial={{ opacity: 0, y: 6 }}
              animate={{ opacity: 1, y: 0 }}
              exit={{ opacity: 0, y: -4 }}
              transition={{ duration: 0.18 }}
            >
              {profileLoading ? (
                <div>
                  <div className="h-36 skeleton" />
                  <PostSkeleton />
                </div>
              ) : !profileData ? (
                <div className="py-14 text-center text-sm text-[var(--text-muted)]">
                  Account @{profileUser} doesn&apos;t exist.
                </div>
              ) : (
                <>
                  <div
                    className="h-36 w-full"
                    style={{ background: avatarGradient(profileData.username) }}
                  />
                  <div className="px-5 pb-5 border-b border-[var(--border)]">
                    <div className="flex items-end justify-between -mt-10 mb-3">
                      <div
                        style={{ background: avatarGradient(profileData.username) }}
                        className="w-20 h-20 rounded-full text-white font-bold text-3xl grid place-items-center border-4 border-[var(--bg)] shadow-md"
                      >
                        {profileData.display_name.slice(0, 1).toUpperCase()}
                      </div>

                      {token && username === profileData.username ? (
                        <motion.button
                          whileTap={{ scale: 0.95 }}
                          type="button"
                          onClick={() => setEditProfileOpen(true)}
                          className="px-4 py-1.5 rounded-full border border-[var(--border-strong)] text-sm font-semibold hover:bg-[var(--surface-hover)] cursor-pointer"
                        >
                          Edit profile
                        </motion.button>
                      ) : (
                        <motion.button
                          whileTap={{ scale: 0.94 }}
                          type="button"
                          onClick={() => handleToggleFollow(profileData.username)}
                          className={`px-4 py-1.5 rounded-full text-sm font-semibold transition-colors cursor-pointer ${
                            profileData.is_following
                              ? "border border-[var(--border-strong)] text-[var(--text-muted)] hover:bg-[var(--surface-hover)]"
                              : "bg-[var(--accent)] hover:bg-[var(--accent-hover)] text-white"
                          }`}
                        >
                          {profileData.is_following ? "Following" : "Follow"}
                        </motion.button>
                      )}
                    </div>

                    <h2 className="text-xl font-extrabold flex items-center gap-1.5">
                      <span>{profileData.display_name}</span>
                      {profileData.verified && (
                        <BadgeCheck className="w-5 h-5 text-[var(--accent)]" />
                      )}
                    </h2>
                    <div className="text-sm text-[var(--text-muted)]">@{profileData.username}</div>
                    {profileData.bio && (
                      <p className="mt-2.5 text-sm leading-relaxed">{profileData.bio}</p>
                    )}
                    <div className="flex flex-wrap items-center gap-4 mt-3 text-sm text-[var(--text-muted)]">
                      <span>
                        <strong className="text-[var(--text)]">{profileData.following_count}</strong>{" "}
                        Following
                      </span>
                      <span>
                        <strong className="text-[var(--text)]">{profileData.follower_count}</strong>{" "}
                        Followers
                      </span>
                      <span className="inline-flex items-center gap-1">
                        <Calendar className="w-3.5 h-3.5" />
                        Joined {formatJoinDate(profileData.created_at)}
                      </span>
                    </div>
                  </div>

                  <div className="px-5 py-3 text-xs font-bold uppercase tracking-wider text-[var(--text-muted)] border-b border-[var(--border)]">
                    Posts
                  </div>

                  {profilePosts.length === 0 ? (
                    <div className="py-12 text-center text-sm text-[var(--text-muted)]">
                      No posts yet.
                    </div>
                  ) : (
                    profilePosts.map((p, idx) => (
                      <PostCard
                        key={p.id}
                        post={p}
                        index={idx}
                        currentUser={username}
                        liked={likedIds.has(p.id)}
                        bookmarked={bookmarks.some((b) => b.id === p.id)}
                        onOpenProfile={openProfile}
                        onSelectTag={selectTag}
                        onOpenThread={handleOpenThread}
                        onToggleLike={handleToggleLike}
                        onToggleBookmark={handleToggleBookmark}
                        onShare={(id) => {
                          navigator.clipboard?.writeText(`${location.origin}/#post-${id}`).catch(() => {});
                          pushToast("Post link copied");
                        }}
                        onDelete={handleDeletePost}
                      />
                    ))
                  )}
                </>
              )}
            </motion.section>
          )}
        </AnimatePresence>
      </main>

      {/* Right Discovery Sidebar */}
      <aside className="hidden xl:flex sticky top-0 h-screen overflow-y-auto no-scrollbar flex-col gap-4 px-5 py-3.5">
        <form
          onSubmit={(e) => {
            e.preventDefault();
            if (quickQuery.trim()) runSearch(quickQuery);
          }}
          className="flex items-center gap-2 rounded-full bg-[var(--surface)] border border-[var(--border)] px-3.5 py-2 focus-within:border-[var(--accent)]"
        >
          <Search className="w-4 h-4 text-[var(--text-muted)] shrink-0" />
          <input
            type="search"
            value={quickQuery}
            onChange={(e) => setQuickQuery(e.target.value)}
            placeholder="Search Pulse"
            className="flex-1 bg-transparent text-sm outline-none"
          />
        </form>

        <div className="rounded-2xl bg-[var(--surface)] border border-[var(--border)] p-4">
          <h2 className="text-[15.5px] font-extrabold mb-2.5">Trending now</h2>
          <div className="space-y-0.5">
            {trending.slice(0, 7).map((t) => (
              <button
                key={t.tag}
                type="button"
                onClick={() => selectTag(t.tag)}
                className="w-full flex items-center justify-between px-2 py-2 -mx-2 rounded-xl hover:bg-[var(--surface-hover)] transition-colors text-left cursor-pointer"
              >
                <span className="font-bold text-sm">#{t.tag}</span>
                <span className="text-xs text-[var(--text-muted)]">{t.count} posts</span>
              </button>
            ))}
          </div>
        </div>

        <div className="rounded-2xl bg-[var(--surface)] border border-[var(--border)] p-4">
          <h2 className="text-[15.5px] font-extrabold mb-2.5">Who to follow</h2>
          <div className="space-y-2.5">
            {suggested.map((u) => (
              <div key={u.username} className="flex items-center gap-2.5">
                <button
                  type="button"
                  onClick={() => openProfile(u.username)}
                  style={{ background: avatarGradient(u.username) }}
                  className="w-9 h-9 rounded-full text-white font-bold text-xs grid place-items-center shrink-0 cursor-pointer"
                >
                  {u.display_name.slice(0, 1).toUpperCase()}
                </button>
                <div className="min-w-0 flex-1">
                  <button
                    type="button"
                    onClick={() => openProfile(u.username)}
                    className="flex items-center gap-1 text-sm font-bold hover:underline max-w-full cursor-pointer"
                  >
                    <span className="truncate">{u.display_name}</span>
                    {u.verified && <BadgeCheck className="w-3.5 h-3.5 text-[var(--accent)] shrink-0" />}
                  </button>
                  <div className="text-xs text-[var(--text-muted)] truncate">@{u.username}</div>
                </div>
                <motion.button
                  whileTap={{ scale: 0.92 }}
                  type="button"
                  onClick={() => handleToggleFollow(u.username)}
                  className={`px-3 py-1 rounded-full text-xs font-semibold shrink-0 transition-colors cursor-pointer ${
                    u.is_following
                      ? "border border-[var(--border-strong)] text-[var(--text-muted)] hover:bg-[var(--surface-hover)]"
                      : "border border-[var(--border-strong)] hover:border-[var(--accent)] hover:text-[var(--accent)]"
                  }`}
                >
                  {u.is_following ? "Following" : "Follow"}
                </motion.button>
              </div>
            ))}
          </div>
        </div>

        <footer className="flex items-center gap-2 text-xs text-[var(--text-muted)] px-1 pb-2">
          <span>Pulse &copy; 2026</span>
          <span>&middot;</span>
          <span>Privacy</span>
          <span>&middot;</span>
          <span>Terms</span>
        </footer>
      </aside>

      {/* Modals */}
      <AuthModal
        open={authModal.open}
        initialMode={authModal.mode}
        onClose={() => setAuthModal((prev) => ({ ...prev, open: false }))}
        onSubmit={handleAuthSubmit}
      />
      <ThreadModal
        post={threadPost}
        onClose={() => setThreadPost(null)}
        onReply={handleReply}
      />
      <EditProfileModal
        open={editProfileOpen}
        initialDisplayName={me?.display_name || username}
        initialBio={me?.bio || ""}
        onClose={() => setEditProfileOpen(false)}
        onSave={handleSaveProfile}
      />

      {/* Centered Floating Pill Toasts */}
      <div className="fixed bottom-5 left-1/2 -translate-x-1/2 z-50 flex flex-col items-center gap-2 pointer-events-none">
        <AnimatePresence>
          {toasts.map((t) => (
            <motion.div
              key={t.id}
              initial={{ opacity: 0, y: 16, scale: 0.94 }}
              animate={{ opacity: 1, y: 0, scale: 1 }}
              exit={{ opacity: 0, y: 10, scale: 0.95 }}
              transition={{ type: "spring", stiffness: 450, damping: 32 }}
              className="px-4 py-2.5 rounded-full bg-[var(--surface)] border border-[var(--border-strong)] text-sm font-medium shadow-xl"
            >
              {t.text}
            </motion.div>
          ))}
        </AnimatePresence>
      </div>
    </div>
  );
}

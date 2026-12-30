package main

import (
	"context"
	"embed"
	"encoding/json"
	"fmt"
	"io/fs"
	"log"
	"net/http"
	"os"
	"os/signal"
	"path/filepath"
	"regexp"
	"strings"
	"syscall"
	"time"
)

//go:embed assets/*
var embeddedAssets embed.FS

var validSetting = regexp.MustCompile(`^[\w./:@+-]+$`)

func writeJSON(w http.ResponseWriter, code int, v any) {
	w.Header().Set("Content-Type", "application/json")
	w.WriteHeader(code)
	_ = json.NewEncoder(w).Encode(v)
}

func extractToken(r *http.Request) string {
	auth := r.Header.Get("Authorization")
	if strings.HasPrefix(strings.ToLower(auth), "bearer ") {
		return strings.TrimSpace(auth[7:])
	}
	if tok := strings.TrimSpace(r.Header.Get("X-Studio-Token")); tok != "" {
		return tok
	}
	return r.URL.Query().Get("token")
}

func resolveWorkspaceDir(dataRoot string, r *http.Request) (string, string, bool) {
	raw := r.Header.Get("X-Workspace")
	if raw == "" {
		raw = r.URL.Query().Get("workspace")
	}
	ws, ok := sanitizeWorkspace(raw)
	if !ok {
		return "", "", false
	}
	return ws, workspaceDir(dataRoot, ws), true
}

func protectLocalService(allowed map[string]bool, apiToken string, next http.Handler) http.Handler {
	return http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.Host != "" && !isHostTrusted(r.Host, allowed) {
			writeJSON(w, http.StatusForbidden, map[string]string{"error": "Untrusted Host header: " + r.Host})
			return
		}
		if apiToken != "" && (strings.HasPrefix(r.URL.Path, "/api/") || strings.HasPrefix(r.URL.Path, "/media/")) {
			if !constantTimeTokenEq(extractToken(r), apiToken) {
				writeJSON(w, http.StatusUnauthorized, map[string]string{"error": "Invalid or missing STUDIO_API_TOKEN"})
				return
			}
		}
		if r.Method == http.MethodPost {
			if r.Header.Get("X-Studio") != "1" || !strings.Contains(r.Header.Get("Content-Type"), "application/json") {
				writeJSON(w, http.StatusForbidden, map[string]string{"error": "Missing X-Studio: 1 or JSON content type"})
				return
			}
		}
		next.ServeHTTP(w, r)
	})
}

func main() {
	baseDir, err := os.Getwd()
	if err != nil {
		log.Fatal(err)
	}
	dataDir := os.Getenv("STUDIO_DATA")
	if dataDir == "" {
		dataDir = filepath.Join(baseDir, "studio_data")
	}
	port := os.Getenv("STUDIO_PORT")
	if port == "" {
		port = "5077"
	}

	cfg := loadSettings(baseDir)
	apiToken := strings.TrimSpace(cfg["STUDIO_API_TOKEN"])

	st, err := NewStudio(baseDir, dataDir)
	if err != nil {
		log.Fatal(err)
	}

	ctx, stop := signal.NotifyContext(context.Background(), os.Interrupt, syscall.SIGTERM)
	defer stop()

	go st.Worker(ctx, "render")
	go st.Worker(ctx, "upload")

	mux := http.NewServeMux()

	// Embedded UI (with optional templates/index.html disk override)
	mux.HandleFunc("GET /", func(w http.ResponseWriter, r *http.Request) {
		if b, err := os.ReadFile(filepath.Join(baseDir, "templates", "index.html")); err == nil {
			w.Header().Set("Content-Type", "text/html; charset=utf-8")
			_, _ = w.Write(b)
			return
		}
		b, err := embeddedAssets.ReadFile("assets/index.html")
		if err != nil {
			http.NotFound(w, r)
			return
		}
		w.Header().Set("Content-Type", "text/html; charset=utf-8")
		_, _ = w.Write(b)
	})

	assetsFS, _ := fs.Sub(embeddedAssets, "assets")
	mux.Handle("GET /assets/", http.StripPrefix("/assets/", http.FileServer(http.FS(assetsFS))))

	// Media streaming (http.ServeFile supports HTTP Range 206 natively)
	mux.HandleFunc("GET /media/{pid}/{sid}/{field}", func(w http.ResponseWriter, r *http.Request) {
		pid := r.PathValue("pid")
		sid := r.PathValue("sid")
		field := r.PathValue("field")
		p, err := st.Get(pid)
		if err != nil {
			http.NotFound(w, r)
			return
		}
		var target string
		switch field {
		case "final":
			target = p.Final
		case "srt":
			target = p.SRTFile
		default:
			for _, sc := range p.Scenes {
				if sc.ID == sid {
					switch field {
					case "file":
						target = sc.File
					case "thumb":
						target = sc.Thumb
					case "dub":
						target = sc.Dub
					}
				}
			}
		}
		ext := strings.ToLower(filepath.Ext(target))
		if target == "" || (ext != ".mp4" && ext != ".jpg" && ext != ".jpeg" && ext != ".png" && ext != ".webp" && ext != ".srt") {
			http.NotFound(w, r)
			return
		}
		http.ServeFile(w, r, target)
	})

	// SSE real-time progress stream
	mux.HandleFunc("GET /api/events", func(w http.ResponseWriter, r *http.Request) {
		flusher, ok := w.(http.Flusher)
		if !ok {
			writeJSON(w, http.StatusInternalServerError, map[string]string{"error": "streaming unsupported"})
			return
		}
		w.Header().Set("Content-Type", "text/event-stream")
		w.Header().Set("Cache-Control", "no-cache")
		w.Header().Set("Connection", "keep-alive")
		ch, unsub := st.Subscribe()
		defer unsub()

		keepAlive := time.NewTicker(20 * time.Second)
		defer keepAlive.Stop()
		for {
			select {
			case <-r.Context().Done():
				return
			case <-ctx.Done():
				return
			case ev := <-ch:
				b, _ := json.Marshal(ev)
				_, _ = fmt.Fprintf(w, "event: project\ndata: %s\n\n", b)
				flusher.Flush()
			case <-keepAlive.C:
				_, _ = fmt.Fprint(w, ": ping\n\n")
				flusher.Flush()
			}
		}
	})

	// Pre-render USD cost estimator
	mux.HandleFunc("POST /api/estimate", func(w http.ResponseWriter, r *http.Request) {
		var body struct {
			Count            int     `json:"count"`
			Duration         int     `json:"duration"`
			Voice            bool    `json:"voice"`
			NarrationChars   int     `json:"narration_chars"`
			VideoUSDPerSec   float64 `json:"video_usd_per_sec"`
			LLMUSDPerRequest float64 `json:"llm_usd_per_request"`
			TTSUSDPer1KChars float64 `json:"tts_usd_per_1k_chars"`
		}
		if err := json.NewDecoder(r.Body).Decode(&body); err != nil {
			writeJSON(w, http.StatusBadRequest, map[string]string{"error": err.Error()})
			return
		}
		if body.Count == 0 {
			body.Count = 4
		}
		if body.Duration == 0 {
			body.Duration = 7
		}
		writeJSON(w, http.StatusOK, estimateCost(body.Count, body.Duration, body.Voice, body.NarrationChars, body.VideoUSDPerSec, body.LLMUSDPerRequest, body.TTSUSDPer1KChars))
	})

	// Multi-channel workspaces
	mux.HandleFunc("GET /api/workspaces", func(w http.ResponseWriter, r *http.Request) {
		writeJSON(w, http.StatusOK, map[string]any{"workspaces": listWorkspaces(dataDir)})
	})
	mux.HandleFunc("POST /api/workspaces", func(w http.ResponseWriter, r *http.Request) {
		var body struct {
			Name string `json:"name"`
		}
		if err := json.NewDecoder(r.Body).Decode(&body); err != nil {
			writeJSON(w, http.StatusBadRequest, map[string]string{"error": err.Error()})
			return
		}
		ws, ok := sanitizeWorkspace(body.Name)
		if !ok {
			writeJSON(w, http.StatusBadRequest, map[string]string{"error": "Invalid workspace name (use [a-zA-Z0-9_-]{1,40})"})
			return
		}
		if err := os.MkdirAll(workspaceDir(dataDir, ws), 0o755); err != nil {
			writeJSON(w, http.StatusInternalServerError, map[string]string{"error": err.Error()})
			return
		}
		writeJSON(w, http.StatusOK, map[string]any{"workspace": ws, "workspaces": listWorkspaces(dataDir)})
	})

	mux.HandleFunc("GET /api/state", func(w http.ResponseWriter, r *http.Request) {
		ws, wsDir, ok := resolveWorkspaceDir(dataDir, r)
		if !ok {
			writeJSON(w, http.StatusBadRequest, map[string]string{"error": "Invalid workspace name"})
			return
		}
		cfg := loadSettings(baseDir)
		items, _ := st.List()
		views := make([]map[string]any, 0, len(items))
		for _, p := range items {
			views = append(views, projectView(p))
		}
		_, err := os.Stat(filepath.Join(wsDir, "youtube.json"))
		st.mu.Lock()
		pending, authErr := st.authPending, st.authError
		st.mu.Unlock()
		writeJSON(w, http.StatusOK, map[string]any{
			"version":       "1.0.0",
			"workspace":     ws,
			"auth_required": apiToken != "",
			"projects":      views,
			"connected":     err == nil,
			"auth":          map[string]any{"pending": pending, "error": authErr},
			"openrouter":    cfg["OPENROUTER_API_KEY"] != "",
			"api_key":       youtubeAPIKey(baseDir) != "",
			"channel_id":    cfg["YOUTUBE_CHANNEL_ID"],
		})
	})

	handleOptions := func(refresh bool) http.HandlerFunc {
		return func(w http.ResponseWriter, r *http.Request) {
			models, err := fetchModels(baseDir, dataDir, refresh)
			if err != nil {
				writeJSON(w, http.StatusBadRequest, map[string]string{"error": err.Error()})
				return
			}
			voices := make([]map[string]string, 0, len(Voices))
			for _, v := range Voices {
				voices = append(voices, map[string]string{"id": v[0], "name": v[1]})
			}
			writeJSON(w, http.StatusOK, map[string]any{
				"defaults": projectView(st.Defaults()),
				"models":   models,
				"voices":   voices,
			})
		}
	}
	mux.HandleFunc("GET /api/options", handleOptions(false))
	mux.HandleFunc("POST /api/options", handleOptions(true))

	mux.HandleFunc("POST /api/settings", func(w http.ResponseWriter, r *http.Request) {
		var body map[string]string
		if err := json.NewDecoder(r.Body).Decode(&body); err != nil {
			writeJSON(w, http.StatusBadRequest, map[string]string{"error": err.Error()})
			return
		}
		allowed := []string{"OPENROUTER_API_KEY", "YOUTUBE_CHANNEL_ID", "YOUTUBE_API_KEY", "ELEVENLABS_VOICE_ID", "OPENROUTER_MODEL"}
		envPath := filepath.Join(baseDir, ".env")
		existing, _ := os.ReadFile(envPath)
		lines := strings.Split(strings.TrimSpace(string(existing)), "\n")
		if len(lines) == 1 && lines[0] == "" {
			lines = nil
		}
		for _, k := range allowed {
			v, ok := body[k]
			if !ok {
				continue
			}
			v = strings.TrimSpace(v)
			if len(v) > 300 || (v != "" && !validSetting.MatchString(v)) {
				writeJSON(w, http.StatusBadRequest, map[string]string{"error": "Invalid value for " + k})
				return
			}
			filtered := lines[:0]
			for _, l := range lines {
				if !strings.HasPrefix(l, k+"=") {
					filtered = append(filtered, l)
				}
			}
			lines = append(filtered, k+"="+v)
		}
		if err := os.WriteFile(envPath, []byte(strings.Join(lines, "\n")+"\n"), 0o600); err != nil {
			writeJSON(w, http.StatusInternalServerError, map[string]string{"error": err.Error()})
			return
		}
		writeJSON(w, http.StatusOK, map[string]bool{"ok": true})
	})

	mux.HandleFunc("POST /api/plan", func(w http.ResponseWriter, r *http.Request) {
		var body map[string]any
		if err := json.NewDecoder(r.Body).Decode(&body); err != nil {
			writeJSON(w, http.StatusBadRequest, map[string]string{"error": err.Error()})
			return
		}
		p, err := st.Plan(body)
		if err != nil {
			writeJSON(w, http.StatusBadRequest, map[string]string{"error": err.Error()})
			return
		}
		writeJSON(w, http.StatusOK, projectView(p))
	})

	mux.HandleFunc("POST /api/project/{pid}", func(w http.ResponseWriter, r *http.Request) {
		var body map[string]any
		if err := json.NewDecoder(r.Body).Decode(&body); err != nil {
			writeJSON(w, http.StatusBadRequest, map[string]string{"error": err.Error()})
			return
		}
		st.mu.Lock()
		pending := st.authPending
		st.mu.Unlock()
		act, _ := body["action"].(string)
		if pending && (act == "publish" || act == "generate" || act == "generate_upload") {
			writeJSON(w, http.StatusConflict, map[string]string{"error": "YouTube OAuth connection in progress"})
			return
		}
		p, err := st.Action(r.PathValue("pid"), body)
		if err != nil {
			writeJSON(w, http.StatusBadRequest, map[string]string{"error": err.Error()})
			return
		}
		writeJSON(w, http.StatusOK, projectView(p))
	})

	mux.HandleFunc("POST /api/connect", func(w http.ResponseWriter, r *http.Request) {
		ws, wsDir, ok := resolveWorkspaceDir(dataDir, r)
		if !ok {
			writeJSON(w, http.StatusBadRequest, map[string]string{"error": "Invalid workspace name"})
			return
		}
		items, _ := st.List()
		for _, p := range items {
			if p.State == "scheduled" || p.State == "upload_queue" || p.State == "uploading" ||
				((p.State == "queued" || p.State == "rendering") && (p.Privacy == "scheduled" || p.AutoUpload)) {
				writeJSON(w, http.StatusConflict, map[string]string{"error": "Cannot connect YouTube while uploads are queued or scheduled"})
				return
			}
		}

		st.mu.Lock()
		if st.authPending {
			st.mu.Unlock()
			writeJSON(w, http.StatusConflict, map[string]string{"error": "OAuth connection already in progress"})
			return
		}
		st.authPending = true
		st.authError = ""
		st.mu.Unlock()

		go func() {
			_, err := connectYouTubeOAuthPKCE(baseDir, wsDir)
			st.mu.Lock()
			st.authPending = false
			if err != nil {
				st.authError = err.Error()
			} else {
				st.authError = ""
			}
			st.mu.Unlock()
		}()

		writeJSON(w, http.StatusOK, map[string]any{"pending": true, "workspace": ws})
	})

	mux.HandleFunc("GET /api/channel", func(w http.ResponseWriter, r *http.Request) {
		_, wsDir, ok := resolveWorkspaceDir(dataDir, r)
		if !ok {
			writeJSON(w, http.StatusBadRequest, map[string]string{"error": "Invalid workspace name"})
			return
		}
		res, err := channelPage(baseDir, wsDir, r.URL.Query().Get("page"))
		if err != nil {
			writeJSON(w, http.StatusBadRequest, map[string]string{"error": err.Error()})
			return
		}
		writeJSON(w, http.StatusOK, res)
	})

	mux.HandleFunc("GET /api/analytics", func(w http.ResponseWriter, r *http.Request) {
		_, wsDir, ok := resolveWorkspaceDir(dataDir, r)
		if !ok {
			writeJSON(w, http.StatusBadRequest, map[string]string{"error": "Invalid workspace name"})
			return
		}
		q := r.URL.Query()
		res, err := fetchChannelAnalytics(baseDir, wsDir, q.Get("start_date"), q.Get("end_date"), q.Get("by"))
		if err != nil {
			writeJSON(w, http.StatusBadRequest, map[string]string{"error": err.Error()})
			return
		}
		writeJSON(w, http.StatusOK, res)
	})

	srv := &http.Server{
		Addr:    "0.0.0.0:" + port,
		Handler: protectLocalService(trustedHosts(), apiToken, mux),
	}

	go func() {
		<-ctx.Done()
		fmt.Println("Shutdown signal received — pausing workers...")
		shutCtx, cancel := context.WithTimeout(context.Background(), 10*time.Second)
		defer cancel()
		_ = srv.Shutdown(shutCtx)
	}()

	fmt.Printf("YouTube Automation Studio (Go v1.0.0) listening on http://localhost:%s\n", port)
	if err := srv.ListenAndServe(); err != nil && err != http.ErrServerClosed {
		log.Fatal(err)
	}
}

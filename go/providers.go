package main

import (
	"bytes"
	"context"
	"crypto/rand"
	"crypto/sha256"
	"encoding/base64"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"math"
	"net"
	"net/http"
	"net/url"
	"os"
	"os/exec"
	"path/filepath"
	"runtime"
	"strconv"
	"strings"
	"time"
	"unicode/utf8"

	"github.com/joho/godotenv"
)

const (
	DefaultTextModel      = "google/gemini-2.5-flash-lite"
	DefaultVideoModel     = "heygen/heygen-video-1"
	DefaultVoice          = "george"
	SpeechModel           = "elevenlabs/eleven-v3"
	YouTubeAnalyticsScope = "https://www.googleapis.com/auth/yt-analytics.readonly"
	UploadChunkSize       = 2 * 1024 * 1024 // 2 MB chunks
	UploadMaxRetries      = 4
)

var YouTubeScopes = []string{
	"https://www.googleapis.com/auth/youtube.upload",
	"https://www.googleapis.com/auth/youtube.readonly",
}

var Voices = [][2]string{
	{"adam", "Adam"}, {"alice", "Alice"}, {"bella", "Bella"}, {"bill", "Bill"},
	{"brian", "Brian"}, {"callum", "Callum"}, {"charlie", "Charlie"}, {"chris", "Chris"},
	{"daniel", "Daniel"}, {"eric", "Eric"}, {"george", "George"}, {"harry", "Harry"},
	{"jessica", "Jessica"}, {"laura", "Laura"}, {"liam", "Liam"}, {"lily", "Lily"},
	{"matilda", "Matilda"}, {"river", "River"}, {"roger", "Roger"}, {"sarah", "Sarah"},
	{"will", "Will"},
}

func voiceName(v string) string {
	v = strings.TrimSpace(v)
	if v == "" || v == "JBFqnCBsd6RMkjVDRZzb" {
		return DefaultVoice
	}
	lower := strings.ToLower(v)
	for _, pair := range Voices {
		if pair[0] == lower {
			return lower
		}
	}
	return v
}

func loadSettings(baseDir string) map[string]string {
	cfg := map[string]string{}
	for _, p := range []string{
		filepath.Join(filepath.Dir(baseDir), ".env"),
		filepath.Join(baseDir, ".env"),
	} {
		if m, err := godotenv.Read(p); err == nil {
			for k, v := range m {
				cfg[k] = v
			}
		}
	}
	for _, kv := range os.Environ() {
		if k, v, ok := strings.Cut(kv, "="); ok {
			cfg[k] = v
		}
	}
	return cfg
}

func openRouterFromEnv(baseDir string) (*OpenRouterClient, error) {
	cfg := loadSettings(baseDir)
	return NewOpenRouterClient(cfg["OPENROUTER_API_KEY"], cfg["OPENROUTER_API_ORIGIN"])
}

func fetchModels(baseDir, dataDir string, refresh bool) (map[string]any, error) {
	cachePath := filepath.Join(dataDir, "models.json")
	if !refresh {
		if raw, err := os.ReadFile(cachePath); err == nil {
			var v map[string]any
			if json.Unmarshal(raw, &v) == nil {
				return v, nil
			}
		}
		return map[string]any{
			"video": []map[string]string{{"id": DefaultVideoModel, "name": DefaultVideoModel}},
			"text":  []map[string]string{{"id": DefaultTextModel, "name": DefaultTextModel}},
		}, nil
	}

	client, err := openRouterFromEnv(baseDir)
	if err != nil {
		return nil, err
	}
	videoRaw, err := client.CallJSON("/api/v1/videos/models", nil, nil, true)
	if err != nil {
		return nil, err
	}
	textRaw, err := client.CallJSON("/api/v1/models?output_modalities=text", nil, nil, false)
	if err != nil {
		return nil, err
	}

	result := map[string]any{
		"video": videoRaw["data"],
		"text":  textRaw["data"],
	}
	if err := os.MkdirAll(dataDir, 0o755); err != nil {
		return nil, err
	}
	b, _ := json.MarshalIndent(result, "", "  ")
	_ = os.WriteFile(cachePath, b, 0o644)
	return result, nil
}

func chatJSON(client *OpenRouterClient, model, instructions string, data any) (map[string]any, error) {
	dataJSON, _ := json.Marshal(data)
	payload := map[string]any{
		"model":           model,
		"max_tokens":      16000,
		"response_format": map[string]string{"type": "json_object"},
		"messages": []map[string]string{
			{"role": "system", "content": instructions},
			{"role": "user", "content": string(dataJSON)},
		},
	}
	resp, err := client.CallJSON("/api/v1/chat/completions", payload, nil, false)
	if err != nil {
		return nil, err
	}
	choices, _ := resp["choices"].([]any)
	if len(choices) == 0 {
		return nil, errors.New("empty choices from OpenRouter")
	}
	msg, _ := choices[0].(map[string]any)["message"].(map[string]any)
	content, _ := msg["content"].(string)
	var out map[string]any
	if err := json.Unmarshal([]byte(content), &out); err != nil {
		return nil, err
	}
	return out, nil
}

func planStoryboard(client *OpenRouterClient, options map[string]any) (map[string]any, error) {
	model, _ := options["text_model"].(string)
	if model == "" {
		model = DefaultTextModel
	}
	instructions := "You are a YouTube storyboard planner. Return strictly JSON with keys: title (<=100 chars, no < or >), description (<=5000 bytes, no < or >), bible (character & style guide), and scenes (array of exact requested count, each with title, prompt, narration)."
	return chatJSON(client, model, instructions, options)
}

func narrateScene(client *OpenRouterClient, textModel string, scene Scene, duration int) (string, error) {
	instructions := fmt.Sprintf(`Return JSON {"narration": "..."} containing one natural spoken voiceover fitting ~%d seconds.`, duration)
	res, err := chatJSON(client, textModel, instructions, scene)
	if err != nil {
		return "", err
	}
	s, _ := res["narration"].(string)
	return strings.TrimSpace(s), nil
}

func buildVideoPayload(model, prompt, bible string, duration int, ratio, resolution string, seed int64, firstFrame, anchorRef string) (map[string]any, error) {
	fullPrompt := prompt
	if bible != "" {
		fullPrompt = prompt + "\n\nCharacter & visual continuity:\n" + bible
	}
	payload := map[string]any{
		"model":          model,
		"prompt":         fullPrompt,
		"duration":       duration,
		"aspect_ratio":   ratio,
		"resolution":     resolution,
		"seed":           seed,
		"generate_audio": true,
	}
	if firstFrame != "" {
		uri, err := imageDataURI(firstFrame)
		if err != nil {
			return nil, err
		}
		payload["frame_images"] = []map[string]string{{"type": "first_frame", "image": uri}}
	} else if anchorRef != "" {
		uri, err := imageDataURI(anchorRef)
		if err != nil {
			return nil, err
		}
		payload["input_references"] = []string{uri}
	}
	return payload, nil
}

func applyVoiceover(client *OpenRouterClient, ffmpeg, ffprobe, source, target, text, voiceID string) error {
	text = strings.TrimSpace(text)
	if text == "" || utf8.RuneCountInString(text) > 5000 {
		return errors.New("voiceover text must be 1-5000 characters")
	}

	payload := map[string]any{
		"model":           SpeechModel,
		"input":           text,
		"voice":           voiceName(voiceID),
		"response_format": "mp3",
	}
	audioBytes, err := client.CallBytes("/api/v1/audio/speech", payload, "audio/mpeg")
	if err != nil {
		return err
	}

	mp3Path := target + ".voice.mp3"
	if err := os.WriteFile(mp3Path, audioBytes, 0o644); err != nil {
		return err
	}
	defer os.Remove(mp3Path)

	info, err := probeVideo(ffprobe, source)
	if err != nil {
		return err
	}
	durOut, err := runProcess(ffprobe, []string{
		"-v", "error", "-show_entries", "format=duration", "-of", "csv=p=0", mp3Path,
	}, "")
	if err != nil {
		return err
	}
	voiceDur, _ := strconv.ParseFloat(strings.TrimSpace(durOut), 64)
	rate := 1.0
	if info.Duration > 0 && voiceDur > info.Duration {
		rate = voiceDur / info.Duration
	}
	if rate > 1.45 {
		return fmt.Errorf("voiceover too long (%.2fx speedup required; max is 1.45x)", rate)
	}

	filter := fmt.Sprintf("[1:a]atempo=%.6f,apad[voice]", rate)
	mapAudio := "[voice]"
	if info.HasAudio {
		filter = fmt.Sprintf("[1:a]atempo=%.6f,apad[voice];[0:a]volume=0.18,apad[bed];[bed][voice]amix=inputs=2,volume=1.65[mix]", rate)
		mapAudio = "[mix]"
	}

	tmpTarget := target + ".tmp.mp4"
	_, err = runProcess(ffmpeg, []string{
		"-y", "-v", "error",
		"-i", source, "-i", mp3Path,
		"-filter_complex", filter,
		"-map", "0:v:0", "-map", mapAudio,
		"-t", fmt.Sprintf("%.6f", info.Duration),
		"-c:v", "copy", "-c:a", "aac", "-strict", "experimental", "-ar", "48000",
		tmpTarget,
	}, "")
	if err != nil {
		return err
	}
	return os.Rename(tmpTarget, target)
}

// ---------- YouTube OAuth2 PKCE & Auto-Refresh ----------

type ClientSecret struct {
	ClientID     string
	ClientSecret string
	AuthURI      string
	TokenURI     string
}

type YouTubeToken struct {
	AccessToken  string `json:"access_token"`
	RefreshToken string `json:"refresh_token,omitempty"`
	TokenType    string `json:"token_type,omitempty"`
	Scope        string `json:"scope,omitempty"`
	ExpiresAt    int64  `json:"expires_at,omitempty"`
	ClientID     string `json:"client_id,omitempty"`
	ClientSecret string `json:"client_secret,omitempty"`
	TokenURI     string `json:"token_uri,omitempty"`
}

func findClientSecret(baseDir string) (ClientSecret, error) {
	matches, err := filepath.Glob(filepath.Join(baseDir, "client_secret*.json"))
	if err != nil {
		return ClientSecret{}, err
	}
	if len(matches) == 0 {
		return ClientSecret{}, fmt.Errorf("no client_secret*.json found in %s", baseDir)
	}
	if len(matches) > 1 {
		return ClientSecret{}, errors.New("multiple client_secret*.json files found; keep only one")
	}
	raw, err := os.ReadFile(matches[0])
	if err != nil {
		return ClientSecret{}, err
	}
	var parsed map[string]struct {
		ClientID     string `json:"client_id"`
		ClientSecret string `json:"client_secret"`
		AuthURI      string `json:"auth_uri"`
		TokenURI     string `json:"token_uri"`
	}
	if err := json.Unmarshal(raw, &parsed); err != nil {
		return ClientSecret{}, err
	}
	cfg, ok := parsed["installed"]
	if !ok {
		cfg, ok = parsed["web"]
	}
	if !ok || cfg.ClientID == "" {
		return ClientSecret{}, errors.New("client_secret JSON must contain 'installed' or 'web' with client_id")
	}
	if cfg.AuthURI == "" {
		cfg.AuthURI = "https://accounts.google.com/o/oauth2/v2/auth"
	}
	if cfg.TokenURI == "" {
		cfg.TokenURI = "https://oauth2.googleapis.com/token"
	}
	return ClientSecret{
		ClientID:     cfg.ClientID,
		ClientSecret: cfg.ClientSecret,
		AuthURI:      cfg.AuthURI,
		TokenURI:     cfg.TokenURI,
	}, nil
}

func generatePKCEPair() (verifier, challenge, state string, err error) {
	vb := make([]byte, 32)
	if _, err = rand.Read(vb); err != nil {
		return
	}
	verifier = base64.RawURLEncoding.EncodeToString(vb)
	sum := sha256.Sum256([]byte(verifier))
	challenge = base64.RawURLEncoding.EncodeToString(sum[:])

	sb := make([]byte, 16)
	if _, err = rand.Read(sb); err != nil {
		return
	}
	state = base64.RawURLEncoding.EncodeToString(sb)
	return
}

func openBrowser(targetURL string) {
	switch runtime.GOOS {
	case "darwin":
		_ = exec.Command("open", targetURL).Start()
	case "windows":
		_ = exec.Command("cmd", "/C", "start", "", targetURL).Start()
	default:
		_ = exec.Command("xdg-open", targetURL).Start()
	}
}

func saveTokenAtomic(dataDir string, tok *YouTubeToken) error {
	if err := os.MkdirAll(dataDir, 0o755); err != nil {
		return err
	}
	b, err := json.MarshalIndent(tok, "", "  ")
	if err != nil {
		return err
	}
	tmp := filepath.Join(dataDir, "youtube.json.tmp")
	target := filepath.Join(dataDir, "youtube.json")
	if err := os.WriteFile(tmp, b, 0o600); err != nil {
		return err
	}
	return os.Rename(tmp, target)
}

func connectYouTubeOAuthPKCE(baseDir, dataDir string) (*YouTubeToken, error) {
	secret, err := findClientSecret(baseDir)
	if err != nil {
		return nil, err
	}
	verifier, challenge, expectedState, err := generatePKCEPair()
	if err != nil {
		return nil, err
	}

	ln, err := net.Listen("tcp", "127.0.0.1:0")
	if err != nil {
		return nil, err
	}
	defer ln.Close()
	port := ln.Addr().(*net.TCPAddr).Port
	redirectURI := fmt.Sprintf("http://127.0.0.1:%d/", port)

	type oauthResult struct {
		code  string
		state string
		err   error
	}
	resCh := make(chan oauthResult, 1)

	srv := &http.Server{
		Handler: http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
			if strings.HasPrefix(r.URL.Path, "/favicon") {
				w.WriteHeader(http.StatusNotFound)
				return
			}
			q := r.URL.Query()
			if errStr := q.Get("error"); errStr != "" {
				w.Header().Set("Content-Type", "text/html; charset=utf-8")
				w.WriteHeader(http.StatusBadRequest)
				_, _ = w.Write([]byte("<h2>Authorization cancelled or failed.</h2><p>You may close this tab.</p>"))
				resCh <- oauthResult{err: fmt.Errorf("google OAuth error: %s", errStr)}
				return
			}
			code := q.Get("code")
			if code == "" {
				return
			}
			w.Header().Set("Content-Type", "text/html; charset=utf-8")
			_, _ = w.Write([]byte("<h2>YouTube connected!</h2><p>You may close this tab and return to Studio.</p>"))
			resCh <- oauthResult{code: code, state: q.Get("state")}
		}),
	}
	go func() { _ = srv.Serve(ln) }()
	defer func() {
		ctx, cancel := context.WithTimeout(context.Background(), 2*time.Second)
		defer cancel()
		_ = srv.Shutdown(ctx)
	}()

	u, err := url.Parse(secret.AuthURI)
	if err != nil {
		return nil, err
	}
	reqScopes := append(append([]string{}, YouTubeScopes...), YouTubeAnalyticsScope)
	q := u.Query()
	q.Set("client_id", secret.ClientID)
	q.Set("redirect_uri", redirectURI)
	q.Set("response_type", "code")
	q.Set("scope", strings.Join(reqScopes, " "))
	q.Set("access_type", "offline")
	q.Set("prompt", "select_account consent")
	q.Set("code_challenge", challenge)
	q.Set("code_challenge_method", "S256")
	q.Set("state", expectedState)
	u.RawQuery = q.Encode()

	fmt.Printf("Open this URL to authorize YouTube:\n%s\n", u.String())
	openBrowser(u.String())

	var res oauthResult
	select {
	case res = <-resCh:
	case <-time.After(240 * time.Second):
		return nil, errors.New("YouTube OAuth timed out after 240 seconds")
	}
	if res.err != nil {
		return nil, res.err
	}
	if res.state != expectedState {
		return nil, errors.New("OAuth state mismatch (possible CSRF)")
	}

	form := url.Values{
		"client_id":     {secret.ClientID},
		"client_secret": {secret.ClientSecret},
		"code":          {res.code},
		"code_verifier": {verifier},
		"grant_type":    {"authorization_code"},
		"redirect_uri":  {redirectURI},
	}
	httpClient := &http.Client{Timeout: 30 * time.Second}
	resp, err := httpClient.PostForm(secret.TokenURI, form)
	if err != nil {
		return nil, err
	}
	defer resp.Body.Close()
	raw, _ := io.ReadAll(resp.Body)
	if resp.StatusCode >= 300 {
		return nil, fmt.Errorf("token exchange failed (HTTP %d): %s", resp.StatusCode, string(raw))
	}

	var parsed struct {
		AccessToken  string `json:"access_token"`
		RefreshToken string `json:"refresh_token"`
		TokenType    string `json:"token_type"`
		Scope        string `json:"scope"`
		ExpiresIn    int64  `json:"expires_in"`
	}
	if err := json.Unmarshal(raw, &parsed); err != nil {
		return nil, err
	}
	if parsed.RefreshToken == "" {
		return nil, errors.New("google did not return a refresh_token; revoke app access and reconnect")
	}
	for _, reqScope := range YouTubeScopes {
		if !strings.Contains(parsed.Scope, reqScope) {
			return nil, fmt.Errorf("missing required YouTube scope: %s", reqScope)
		}
	}
	if parsed.ExpiresIn <= 0 {
		parsed.ExpiresIn = 3600
	}

	tok := &YouTubeToken{
		AccessToken:  parsed.AccessToken,
		RefreshToken: parsed.RefreshToken,
		TokenType:    parsed.TokenType,
		Scope:        parsed.Scope,
		ExpiresAt:    time.Now().Unix() + parsed.ExpiresIn,
		ClientID:     secret.ClientID,
		ClientSecret: secret.ClientSecret,
		TokenURI:     secret.TokenURI,
	}
	if err := saveTokenAtomic(dataDir, tok); err != nil {
		return nil, err
	}
	return tok, nil
}

func youtubeAPIKey(baseDir string) string {
	cfg := loadSettings(baseDir)
	if k := strings.TrimSpace(cfg["YOUTUBE_API_KEY"]); k != "" {
		return k
	}
	if b, err := os.ReadFile(filepath.Join(baseDir, "youtube-apikey.txt")); err == nil {
		return strings.TrimSpace(string(b))
	}
	return ""
}

func loadYouTubeToken(dataDir string) (*YouTubeToken, error) {
	b, err := os.ReadFile(filepath.Join(dataDir, "youtube.json"))
	if err != nil {
		return nil, err
	}
	var t YouTubeToken
	if err := json.Unmarshal(b, &t); err != nil {
		return nil, err
	}
	return &t, nil
}

func ensureYouTubeToken(baseDir, dataDir string) (*YouTubeToken, error) {
	tok, err := loadYouTubeToken(dataDir)
	if err != nil {
		return nil, errors.New("YouTube account not connected (missing youtube.json)")
	}
	if tok.ExpiresAt > time.Now().Unix()+60 {
		return tok, nil
	}
	if tok.RefreshToken == "" {
		return nil, errors.New("cannot refresh token: missing refresh_token")
	}

	clientID, clientSecret, tokenURI := tok.ClientID, tok.ClientSecret, tok.TokenURI
	if clientID == "" || clientSecret == "" {
		cs, err := findClientSecret(baseDir)
		if err != nil {
			return nil, err
		}
		clientID, clientSecret, tokenURI = cs.ClientID, cs.ClientSecret, cs.TokenURI
	}
	if tokenURI == "" {
		tokenURI = "https://oauth2.googleapis.com/token"
	}

	form := url.Values{
		"client_id":     {clientID},
		"client_secret": {clientSecret},
		"refresh_token": {tok.RefreshToken},
		"grant_type":    {"refresh_token"},
	}
	httpClient := &http.Client{Timeout: 30 * time.Second}
	resp, err := httpClient.PostForm(tokenURI, form)
	if err != nil {
		return nil, err
	}
	defer resp.Body.Close()
	raw, _ := io.ReadAll(resp.Body)
	if resp.StatusCode >= 300 {
		return nil, fmt.Errorf("failed to refresh YouTube token (HTTP %d): %s", resp.StatusCode, string(raw))
	}

	var parsed struct {
		AccessToken string `json:"access_token"`
		ExpiresIn   int64  `json:"expires_in"`
	}
	if err := json.Unmarshal(raw, &parsed); err != nil {
		return nil, err
	}
	if parsed.AccessToken == "" {
		return nil, errors.New("refresh response missing access_token")
	}
	if parsed.ExpiresIn <= 0 {
		parsed.ExpiresIn = 3600
	}

	tok.AccessToken = parsed.AccessToken
	tok.ExpiresAt = time.Now().Unix() + parsed.ExpiresIn
	tok.ClientID = clientID
	tok.ClientSecret = clientSecret
	tok.TokenURI = tokenURI

	if err := saveTokenAtomic(dataDir, tok); err != nil {
		return nil, err
	}
	return tok, nil
}

func channelPage(baseDir, dataDir, pageToken string) (map[string]any, error) {
	cfg := loadSettings(baseDir)
	tok, _ := ensureYouTubeToken(baseDir, dataDir)
	apiKey := youtubeAPIKey(baseDir)
	channelID := cfg["YOUTUBE_CHANNEL_ID"]

	q := url.Values{"part": {"snippet,statistics,contentDetails"}}
	if channelID != "" && tok == nil {
		q.Set("id", channelID)
	} else {
		q.Set("mine", "true")
	}

	req, _ := http.NewRequest(http.MethodGet, "https://youtube.googleapis.com/youtube/v3/channels?"+q.Encode(), nil)
	if tok != nil {
		req.Header.Set("Authorization", "Bearer "+tok.AccessToken)
	}
	if apiKey != "" {
		req.Header.Set("X-Goog-Api-Key", apiKey)
	}

	httpClient := &http.Client{Timeout: 30 * time.Second}
	resp, err := httpClient.Do(req)
	if err != nil {
		return nil, err
	}
	defer resp.Body.Close()

	var ch map[string]any
	if err := json.NewDecoder(resp.Body).Decode(&ch); err != nil {
		return nil, err
	}
	items, _ := ch["items"].([]any)
	if len(items) == 0 {
		return nil, errors.New("no YouTube channel found")
	}
	item := items[0].(map[string]any)
	uploadsID := item["contentDetails"].(map[string]any)["relatedPlaylists"].(map[string]any)["uploads"].(string)

	pq := url.Values{
		"part":       {"snippet,contentDetails"},
		"playlistId": {uploadsID},
		"maxResults": {"50"},
	}
	if pageToken != "" {
		pq.Set("pageToken", pageToken)
	}
	plReq, _ := http.NewRequest(http.MethodGet, "https://youtube.googleapis.com/youtube/v3/playlistItems?"+pq.Encode(), nil)
	if tok != nil {
		plReq.Header.Set("Authorization", "Bearer "+tok.AccessToken)
	}
	if apiKey != "" {
		plReq.Header.Set("X-Goog-Api-Key", apiKey)
	}
	plResp, err := httpClient.Do(plReq)
	if err != nil {
		return nil, err
	}
	defer plResp.Body.Close()

	var pl map[string]any
	if err := json.NewDecoder(plResp.Body).Decode(&pl); err != nil {
		return nil, err
	}
	return map[string]any{
		"channel": item["snippet"],
		"stats":   item["statistics"],
		"own":     tok != nil,
		"videos":  pl["items"],
		"next":    pl["nextPageToken"],
	}, nil
}

func fetchChannelAnalytics(baseDir, dataDir, startDate, endDate, dimension string) (map[string]any, error) {
	tok, err := ensureYouTubeToken(baseDir, dataDir)
	if err != nil {
		return nil, err
	}
	today := time.Now().UTC()
	if endDate == "" {
		endDate = today.Format("2006-01-02")
	}
	if startDate == "" {
		startDate = today.AddDate(0, 0, -28).Format("2006-01-02")
	}
	dim := "day"
	sortCol := "day"
	if dimension == "video" {
		dim = "video"
		sortCol = "-views"
	}

	q := url.Values{
		"ids":        {"channel==MINE"},
		"startDate":  {startDate},
		"endDate":    {endDate},
		"metrics":    {"views,estimatedMinutesWatched,averageViewDuration,averageViewPercentage,likes,subscribersGained"},
		"dimensions": {dim},
		"sort":       {sortCol},
	}
	if dim == "video" {
		q.Set("maxResults", "25")
	}

	req, _ := http.NewRequest(http.MethodGet, "https://youtubeanalytics.googleapis.com/v2/reports?"+q.Encode(), nil)
	req.Header.Set("Authorization", "Bearer "+tok.AccessToken)
	client := &http.Client{Timeout: 30 * time.Second}
	resp, err := client.Do(req)
	if err != nil {
		return nil, err
	}
	defer resp.Body.Close()

	raw, _ := io.ReadAll(resp.Body)
	if resp.StatusCode >= 300 {
		return nil, fmt.Errorf("YouTube Analytics API error (HTTP %d): %s", resp.StatusCode, string(raw))
	}
	var body map[string]any
	if err := json.Unmarshal(raw, &body); err != nil {
		return nil, err
	}
	rows, _ := body["rows"].([]any)
	if rows == nil {
		rows = []any{}
	}
	return map[string]any{
		"start_date":     startDate,
		"end_date":       endDate,
		"dimension":      dim,
		"column_headers": body["columnHeaders"],
		"rows":           rows,
	}, nil
}

func parseUploadedEnd(rangeHeader string) (int64, bool) {
	parts := strings.Split(rangeHeader, "-")
	if len(parts) < 2 {
		return 0, false
	}
	end, err := strconv.ParseInt(strings.TrimSpace(parts[1]), 10, 64)
	if err != nil {
		return 0, false
	}
	return end + 1, true
}

// uploadVideoResumableChunked streams a video in 2 MB chunks with exponential backoff retry.
func uploadVideoResumableChunked(
	accessToken, filePath, title, description, privacy, audience string,
	onProgress func(sent, total int64),
	shouldCancel func() bool,
) (string, error) {
	statusPrivacy := privacy
	if privacy == "scheduled" {
		statusPrivacy = "public"
	}
	statusObj := map[string]any{"privacyStatus": statusPrivacy}
	if audience == "yes" {
		statusObj["selfDeclaredMadeForKids"] = true
	} else if audience == "no" {
		statusObj["selfDeclaredMadeForKids"] = false
	}

	meta := map[string]any{
		"snippet": map[string]any{"title": title, "description": description},
		"status":  statusObj,
	}
	metaBytes, _ := json.Marshal(meta)

	f, err := os.Open(filePath)
	if err != nil {
		return "", err
	}
	defer f.Close()

	st, err := f.Stat()
	if err != nil {
		return "", err
	}
	totalSize := st.Size()
	if totalSize == 0 {
		return "", errors.New("cannot upload empty video file")
	}

	client := &http.Client{Timeout: 2 * time.Minute}
	initReq, _ := http.NewRequest(
		http.MethodPost,
		"https://www.googleapis.com/upload/youtube/v3/videos?uploadType=resumable&part=snippet,status&notifySubscribers=false",
		bytes.NewReader(metaBytes),
	)
	initReq.Header.Set("Authorization", "Bearer "+accessToken)
	initReq.Header.Set("Content-Type", "application/json")
	initReq.Header.Set("X-Upload-Content-Type", "video/mp4")
	initReq.Header.Set("X-Upload-Content-Length", strconv.FormatInt(totalSize, 10))

	initResp, err := client.Do(initReq)
	if err != nil {
		return "", err
	}
	_ = initResp.Body.Close()
	if initResp.StatusCode >= 300 {
		return "", fmt.Errorf("failed to start YouTube upload: HTTP %d", initResp.StatusCode)
	}
	uploadURL := initResp.Header.Get("Location")
	if uploadURL == "" {
		return "", errors.New("missing resumable upload Location header")
	}

	var offset int64
	for offset < totalSize {
		if shouldCancel != nil && shouldCancel() {
			return "", errors.New("upload cancelled by user or shutdown")
		}
		chunkLen := int64(UploadChunkSize)
		if offset+chunkLen > totalSize {
			chunkLen = totalSize - offset
		}
		end := offset + chunkLen - 1
		contentRange := fmt.Sprintf("bytes %d-%d/%d", offset, end, totalSize)

		for attempt := 0; ; attempt++ {
			reader := io.NewSectionReader(f, offset, chunkLen)
			req, _ := http.NewRequest(http.MethodPut, uploadURL, reader)
			req.ContentLength = chunkLen
			req.Header.Set("Content-Type", "video/mp4")
			req.Header.Set("Content-Range", contentRange)

			resp, err := client.Do(req)
			if err != nil {
				if attempt < UploadMaxRetries {
					time.Sleep(time.Duration(math.Pow(2, float64(attempt+1))) * time.Second)
					continue
				}
				return "", fmt.Errorf("youtube upload network error after retries: %w", err)
			}
			raw, _ := io.ReadAll(resp.Body)
			_ = resp.Body.Close()

			if resp.StatusCode == http.StatusPermanentRedirect { // 308 Resume Incomplete
				if nextOff, ok := parseUploadedEnd(resp.Header.Get("Range")); ok {
					offset = nextOff
				} else {
					offset = end + 1
				}
				if onProgress != nil {
					onProgress(offset, totalSize)
				}
				break
			}
			if resp.StatusCode >= 200 && resp.StatusCode < 300 {
				if onProgress != nil {
					onProgress(totalSize, totalSize)
				}
				var out map[string]any
				if err := json.Unmarshal(raw, &out); err != nil {
					return "", err
				}
				id, _ := out["id"].(string)
				if id == "" {
					return "", errors.New("youtube upload response missing video id")
				}
				return id, nil
			}
			if resp.StatusCode >= 500 && attempt < UploadMaxRetries {
				time.Sleep(time.Duration(math.Pow(2, float64(attempt+1))) * time.Second)
				continue
			}
			return "", fmt.Errorf("youtube upload failed (HTTP %d): %s", resp.StatusCode, string(raw))
		}
	}
	return "", errors.New("upload loop ended without completion response")
}

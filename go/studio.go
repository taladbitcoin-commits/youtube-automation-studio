package main

import (
	"context"
	"crypto/sha256"
	"database/sql"
	"encoding/hex"
	"encoding/json"
	"errors"
	"fmt"
	"math"
	"math/rand"
	"os"
	"path/filepath"
	"strings"
	"sync"
	"time"
	"unicode/utf8"

	"github.com/google/uuid"
	_ "modernc.org/sqlite"
)

type StudioEvent struct {
	ProjectID string  `json:"project_id"`
	State     string  `json:"state"`
	Note      string  `json:"note"`
	Error     string  `json:"error,omitempty"`
	Updated   float64 `json:"updated"`
}

type CostEstimate struct {
	Currency       string  `json:"currency"`
	TotalUSD       float64 `json:"total_usd"`
	VideoUSD       float64 `json:"video_usd"`
	LLMUSD         float64 `json:"llm_usd"`
	TTSUSD         float64 `json:"tts_usd"`
	TotalSeconds   int     `json:"total_seconds"`
	SceneCount     int     `json:"scene_count"`
	EstimatedChars int     `json:"estimated_chars"`
	Note           string  `json:"note"`
}

type Scene struct {
	ID        string `json:"id"`
	Title     string `json:"title"`
	Duration  int    `json:"duration"`
	Prompt    string `json:"prompt"`
	Narration string `json:"narration"`
	File      string `json:"file,omitempty"`
	Thumb     string `json:"thumb,omitempty"`
	Dub       string `json:"dub,omitempty"`
	Poll      string `json:"poll,omitempty"`
	RequestID string `json:"request_id,omitempty"`
}

type Project struct {
	ID            string  `json:"id"`
	Title         string  `json:"title"`
	Description   string  `json:"description"`
	Idea          string  `json:"idea"`
	Bible         string  `json:"bible"`
	TextModel     string  `json:"text_model"`
	Model         string  `json:"model"`
	Ratio         string  `json:"ratio"`
	Resolution    string  `json:"resolution"`
	Duration      int     `json:"duration"`
	Count         int     `json:"count"`
	Seed          int64   `json:"seed"`
	Voice         bool    `json:"voice"`
	VoiceID       string  `json:"voice_id"`
	Subtitles     bool    `json:"subtitles"`
	BurnSubtitles bool    `json:"burn_subtitles"`
	MatchFrame    bool    `json:"match_frame"`
	Reference     bool    `json:"reference"`
	Privacy       string  `json:"privacy"`
	Audience      string  `json:"audience"`
	PublishAt     *int64  `json:"publish_at,omitempty"`
	AutoUpload    bool    `json:"auto_upload"`
	StopUpload    bool    `json:"stop_upload"`
	State         string  `json:"state"`
	Note          string  `json:"note"`
	Error         string  `json:"error,omitempty"`
	Final         string  `json:"final,omitempty"`
	SRTFile       string  `json:"srt_file,omitempty"`
	Digest        string  `json:"digest,omitempty"`
	YouTube       string  `json:"youtube,omitempty"`
	Updated       float64 `json:"updated"`
	Revision      uint64  `json:"revision"`
	Scenes        []Scene `json:"scenes"`
}

type Studio struct {
	BaseDir     string
	DataDir     string
	DB          *sql.DB
	mu          sync.Mutex
	authPending bool
	authError   string

	subMu sync.Mutex
	subs  map[chan StudioEvent]struct{}
}

func NewStudio(baseDir, dataDir string) (*Studio, error) {
	if err := os.MkdirAll(dataDir, 0o755); err != nil {
		return nil, err
	}
	dbPath := filepath.Join(dataDir, "studio.sqlite3")
	db, err := sql.Open("sqlite", dbPath)
	if err != nil {
		return nil, err
	}
	s := &Studio{
		BaseDir: baseDir,
		DataDir: dataDir,
		DB:      db,
		subs:    map[chan StudioEvent]struct{}{},
	}
	if err := s.init(); err != nil {
		return nil, err
	}
	return s, nil
}

func (s *Studio) Subscribe() (chan StudioEvent, func()) {
	ch := make(chan StudioEvent, 32)
	s.subMu.Lock()
	s.subs[ch] = struct{}{}
	s.subMu.Unlock()
	return ch, func() {
		s.subMu.Lock()
		delete(s.subs, ch)
		close(ch)
		s.subMu.Unlock()
	}
}

func (s *Studio) broadcast(ev StudioEvent) {
	s.subMu.Lock()
	defer s.subMu.Unlock()
	for ch := range s.subs {
		select {
		case ch <- ev:
		default:
		}
	}
}

func (s *Studio) init() error {
	_, err := s.DB.Exec(`CREATE TABLE IF NOT EXISTS projects (id TEXT PRIMARY KEY, updated REAL, body TEXT)`)
	if err != nil {
		return err
	}
	items, err := s.List()
	if err != nil {
		return err
	}
	for i := range items {
		p := items[i]
		if p.State == "rendering" {
			p.State = "queued"
			_ = s.Save(&p)
		} else if p.State == "uploading" {
			p.State = "unknown"
			_ = s.Save(&p)
		}
	}
	return nil
}

func estimateCost(sceneCount, durationPerScene int, voice bool, narrationChars int, videoRate, llmRate, ttsRate float64) CostEstimate {
	if sceneCount < 1 {
		sceneCount = 1
	} else if sceneCount > 30 {
		sceneCount = 30
	}
	if durationPerScene < 1 {
		durationPerScene = 1
	} else if durationPerScene > 120 {
		durationPerScene = 120
	}
	totalSeconds := sceneCount * durationPerScene
	chars := narrationChars
	if chars <= 0 {
		chars = totalSeconds * 14
	}
	if videoRate <= 0 {
		videoRate = 0.05
	}
	if llmRate <= 0 {
		llmRate = 0.002
	}
	if ttsRate <= 0 {
		ttsRate = 0.18
	}
	round4 := func(v float64) float64 { return math.Round(v*10000) / 10000 }
	videoUSD := round4(float64(totalSeconds) * videoRate)
	llmUSD := round4(float64(sceneCount+1) * llmRate)
	ttsUSD := 0.0
	if voice {
		ttsUSD = round4((float64(chars) / 1000.0) * ttsRate)
	}
	return CostEstimate{
		Currency:       "USD",
		TotalUSD:       round4(videoUSD + llmUSD + ttsUSD),
		VideoUSD:       videoUSD,
		LLMUSD:         llmUSD,
		TTSUSD:         ttsUSD,
		TotalSeconds:   totalSeconds,
		SceneCount:     sceneCount,
		EstimatedChars: chars,
		Note:           "Approximate estimate based on configured/fallback rates; verify live OpenRouter pricing.",
	}
}

func (s *Studio) Defaults() Project {
	cfg := loadSettings(s.BaseDir)
	tm := cfg["OPENROUTER_MODEL"]
	if tm == "" {
		tm = DefaultTextModel
	}
	return Project{
		ID:         strings.ReplaceAll(uuid.NewString(), "-", ""),
		TextModel:  tm,
		Model:      DefaultVideoModel,
		Ratio:      "9:16",
		Resolution: "768p",
		Duration:   7,
		Count:      4,
		Seed:       int64(rand.Int31()),
		VoiceID:    voiceName(cfg["ELEVENLABS_VOICE_ID"]),
		Subtitles:  true,
		Privacy:    "private",
		Audience:   "default",
		State:      "draft",
		Scenes:     []Scene{},
	}
}

func (s *Studio) List() ([]Project, error) {
	s.mu.Lock()
	defer s.mu.Unlock()
	rows, err := s.DB.Query(`SELECT body FROM projects ORDER BY updated DESC`)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	var list []Project
	for rows.Next() {
		var body string
		if err := rows.Scan(&body); err != nil {
			continue
		}
		var p Project
		if json.Unmarshal([]byte(body), &p) == nil {
			list = append(list, p)
		}
	}
	return list, nil
}

func (s *Studio) Get(pid string) (Project, error) {
	s.mu.Lock()
	defer s.mu.Unlock()
	var body string
	err := s.DB.QueryRow(`SELECT body FROM projects WHERE id = ?`, pid).Scan(&body)
	if err != nil {
		return Project{}, fmt.Errorf("project not found: %s", pid)
	}
	var p Project
	if err := json.Unmarshal([]byte(body), &p); err != nil {
		return Project{}, err
	}
	return p, nil
}

func (s *Studio) Save(p *Project) error {
	s.mu.Lock()
	p.Updated = float64(time.Now().UnixMilli()) / 1000.0
	p.Revision++
	b, err := json.Marshal(p)
	if err != nil {
		s.mu.Unlock()
		return err
	}
	_, err = s.DB.Exec(`INSERT OR REPLACE INTO projects (id, updated, body) VALUES (?, ?, ?)`, p.ID, p.Updated, string(b))
	s.mu.Unlock()
	if err == nil {
		s.broadcast(StudioEvent{
			ProjectID: p.ID,
			State:     p.State,
			Note:      p.Note,
			Error:     p.Error,
			Updated:   p.Updated,
		})
	}
	return err
}

func fileStem(p string) string {
	base := filepath.Base(p)
	return strings.TrimSuffix(base, filepath.Ext(base))
}

func projectView(p Project) map[string]any {
	scenes := make([]map[string]any, 0, len(p.Scenes))
	for _, sc := range p.Scenes {
		active := sc.File
		if p.Voice && sc.Dub != "" {
			active = sc.Dub
		}
		var fileURL, thumbURL any
		if active != "" {
			fileURL = fmt.Sprintf("/media/%s/%s/file?v=%s", p.ID, sc.ID, fileStem(active))
		}
		if sc.Thumb != "" {
			thumbURL = fmt.Sprintf("/media/%s/%s/thumb?v=%s", p.ID, sc.ID, fileStem(sc.Thumb))
		}
		scenes = append(scenes, map[string]any{
			"id":        sc.ID,
			"title":     sc.Title,
			"duration":  sc.Duration,
			"prompt":    sc.Prompt,
			"narration": sc.Narration,
			"thumb":     thumbURL,
			"file":      fileURL,
		})
	}
	var finalURL, srtURL any
	if p.Final != "" {
		finalURL = fmt.Sprintf("/media/%s/final/final?v=%s", p.ID, fileStem(p.Final))
	}
	if p.SRTFile != "" {
		srtURL = fmt.Sprintf("/media/%s/final/srt?v=%s", p.ID, fileStem(p.SRTFile))
	}
	return map[string]any{
		"id":             p.ID,
		"title":          p.Title,
		"description":    p.Description,
		"idea":           p.Idea,
		"bible":          p.Bible,
		"text_model":     p.TextModel,
		"model":          p.Model,
		"ratio":          p.Ratio,
		"resolution":     p.Resolution,
		"duration":       p.Duration,
		"count":          p.Count,
		"seed":           p.Seed,
		"voice":          p.Voice,
		"voice_id":       p.VoiceID,
		"subtitles":      p.Subtitles,
		"burn_subtitles": p.BurnSubtitles,
		"privacy":        p.Privacy,
		"audience":       p.Audience,
		"publish_at":     p.PublishAt,
		"state":          p.State,
		"note":           p.Note,
		"error":          p.Error,
		"youtube":        p.YouTube,
		"final":          finalURL,
		"srt":            srtURL,
		"scenes":         scenes,
	}
}

func applySceneUpdates(p *Project, updates []any) bool {
	dirty := false
	for _, raw := range updates {
		u, ok := raw.(map[string]any)
		if !ok {
			continue
		}
		sid, _ := u["id"].(string)
		for i := range p.Scenes {
			sc := &p.Scenes[i]
			if sc.ID != sid {
				continue
			}
			if title, ok := u["title"].(string); ok {
				sc.Title = strings.TrimSpace(title)
			}
			if prompt, ok := u["prompt"].(string); ok {
				next := strings.TrimSpace(prompt)
				if next != sc.Prompt {
					sc.Prompt = next
					sc.File, sc.Thumb, sc.Dub, sc.Poll = "", "", "", ""
					dirty = true
				}
			}
			if dur, ok := u["duration"].(float64); ok {
				next := int(dur)
				if next < 1 {
					next = 1
				} else if next > 120 {
					next = 120
				}
				if next != sc.Duration {
					sc.Duration = next
					sc.File, sc.Thumb, sc.Dub, sc.Poll = "", "", "", ""
					dirty = true
				}
			}
			if narr, ok := u["narration"].(string); ok {
				next := strings.TrimSpace(narr)
				if next != sc.Narration {
					sc.Narration = next
					sc.Dub = ""
					dirty = true
				}
			}
		}
	}
	if dirty {
		p.Final = ""
		p.SRTFile = ""
		p.Digest = ""
	}
	return dirty
}

func (s *Studio) Plan(data map[string]any) (Project, error) {
	p := s.Defaults()
	if idea, ok := data["idea"].(string); ok {
		p.Idea = strings.TrimSpace(idea)
	}
	if c, ok := data["count"].(float64); ok && int(c) >= 1 && int(c) <= 30 {
		p.Count = int(c)
	}
	if d, ok := data["duration"].(float64); ok && int(d) >= 1 && int(d) <= 120 {
		p.Duration = int(d)
	}
	if tm, ok := data["text_model"].(string); ok && tm != "" {
		p.TextModel = tm
	}
	if m, ok := data["model"].(string); ok && m != "" {
		p.Model = m
	}

	client, err := openRouterFromEnv(s.BaseDir)
	if err != nil {
		return Project{}, err
	}
	res, err := planStoryboard(client, data)
	if err != nil {
		return Project{}, err
	}

	if t, ok := res["title"].(string); ok {
		p.Title = t
	}
	if d, ok := res["description"].(string); ok {
		p.Description = d
	}
	if b, ok := res["bible"].(string); ok {
		p.Bible = b
	} else if res["bible"] != nil {
		raw, _ := json.Marshal(res["bible"])
		p.Bible = string(raw)
	}

	if rawScenes, ok := res["scenes"].([]any); ok {
		for _, rs := range rawScenes {
			m, _ := rs.(map[string]any)
			p.Scenes = append(p.Scenes, Scene{
				ID:        strings.ReplaceAll(uuid.NewString(), "-", ""),
				Title:     fmt.Sprint(m["title"]),
				Duration:  p.Duration,
				Prompt:    fmt.Sprint(m["prompt"]),
				Narration: fmt.Sprint(m["narration"]),
			})
		}
	}
	if err := s.Save(&p); err != nil {
		return Project{}, err
	}
	return p, nil
}

func (s *Studio) Action(pid string, body map[string]any) (Project, error) {
	p, err := s.Get(pid)
	if err != nil {
		return Project{}, err
	}
	act, _ := body["action"].(string)
	switch act {
	case "copy":
		cp := p
		cp.ID = strings.ReplaceAll(uuid.NewString(), "-", "")
		cp.Privacy = "private"
		cp.YouTube = ""
		cp.Digest = ""
		cp.PublishAt = nil
		if cp.Final != "" {
			cp.State = "ready"
		} else {
			cp.State = "draft"
		}
		if err := s.Save(&cp); err != nil {
			return Project{}, err
		}
		return cp, nil
	case "cancel":
		if p.State == "uploading" {
			p.StopUpload = true
		} else if p.State != "uploaded" && p.State != "unknown" {
			p.State = "cancelled"
		}
		return p, s.Save(&p)
	case "save":
		if t, ok := body["title"].(string); ok {
			if t == "" || utf8.RuneCountInString(t) > 100 || strings.ContainsAny(t, "<>") {
				return Project{}, errors.New("invalid title (1-100 chars, no < or >)")
			}
			p.Title = t
		}
		if d, ok := body["description"].(string); ok {
			if len(d) > 5000 || strings.ContainsAny(d, "<>") {
				return Project{}, errors.New("invalid description (<=5000 bytes, no < or >)")
			}
			p.Description = d
		}
		if v, ok := body["voice"].(bool); ok {
			p.Voice = v
		}
		if sub, ok := body["subtitles"].(bool); ok {
			p.Subtitles = sub
		}
		if burn, ok := body["burn_subtitles"].(bool); ok {
			p.BurnSubtitles = burn
		}
		if vid, ok := body["voice_id"].(string); ok {
			next := voiceName(vid)
			if next != p.VoiceID {
				p.VoiceID = next
				for i := range p.Scenes {
					p.Scenes[i].Dub = ""
				}
				p.Final = ""
			}
		}
		if rawScenes, ok := body["scenes"].([]any); ok {
			applySceneUpdates(&p, rawScenes)
		}
		return p, s.Save(&p)
	case "generate", "generate_upload":
		if _, _, err := findFFTools(s.BaseDir); err != nil {
			return Project{}, err
		}
		p.AutoUpload = act == "generate_upload"
		p.StopUpload = false
		p.Error = ""
		p.State = "queued"
		return p, s.Save(&p)
	case "publish":
		if p.Final == "" {
			return Project{}, errors.New("no final rendered video")
		}
		p.StopUpload = false
		if p.Privacy == "scheduled" {
			p.State = "scheduled"
		} else {
			p.State = "upload_queue"
		}
		return p, s.Save(&p)
	default:
		return Project{}, fmt.Errorf("unknown action: %s", act)
	}
}

func (s *Studio) runRender(ctx context.Context, p *Project) error {
	client, err := openRouterFromEnv(s.BaseDir)
	if err != nil {
		return err
	}
	ffmpeg, ffprobe, err := findFFTools(s.BaseDir)
	if err != nil {
		return err
	}
	projDir := filepath.Join(s.DataDir, p.ID)
	if err := os.MkdirAll(projDir, 0o755); err != nil {
		return err
	}

	var clips []string
	var srtSegs []SRTSegment
	var prevVideo string

	for i := range p.Scenes {
		if ctx.Err() != nil {
			p.State = "queued"
			p.Note = "Paused for shutdown"
			return s.Save(p)
		}
		sc := &p.Scenes[i]
		mp4 := filepath.Join(projDir, sc.ID+".mp4")
		thumb := filepath.Join(projDir, sc.ID+".jpg")

		if sc.File == "" {
			var firstFrame string
			if p.MatchFrame && prevVideo != "" {
				firstFrame = filepath.Join(projDir, sc.ID+"_first.jpg")
				if err := extractFrame(ffmpeg, ffprobe, prevVideo, firstFrame, true); err != nil {
					return err
				}
			}
			payload, err := buildVideoPayload(p.Model, sc.Prompt, p.Bible, sc.Duration, p.Ratio, p.Resolution, p.Seed+int64(i), firstFrame, "")
			if err != nil {
				return err
			}
			reqID := uuid.NewString()
			sc.RequestID = reqID
			resp, err := client.CallJSON("/api/v1/videos", payload, map[string]string{"Idempotency-Key": reqID}, true)
			if err != nil {
				return err
			}
			pollURL, _ := resp["polling_url"].(string)
			if pollURL == "" {
				return errors.New("missing polling_url from OpenRouter")
			}
			sc.Poll = pollURL
			p.Note = fmt.Sprintf("Generating scene %d/%d", i+1, len(p.Scenes))
			_ = s.Save(p)

			var downloadURL string
			for range 720 {
				if ctx.Err() != nil {
					p.State = "queued"
					p.Note = "Paused for shutdown"
					return s.Save(p)
				}
				time.Sleep(5 * time.Second)
				status, err := client.CallJSON(pollURL, nil, nil, true)
				if err != nil {
					return err
				}
				switch status["status"] {
				case "completed":
					urls, _ := status["unsigned_urls"].([]any)
					if len(urls) > 0 {
						downloadURL, _ = urls[0].(string)
					}
				case "failed", "expired", "cancelled", "canceled":
					return fmt.Errorf("scene generation stopped: %v", status["status"])
				}
				if downloadURL != "" {
					break
				}
			}
			if downloadURL == "" {
				return errors.New("video polling timed out")
			}
			if err := client.Download(downloadURL, mp4); err != nil {
				return err
			}
			if err := extractFrame(ffmpeg, ffprobe, mp4, thumb, false); err != nil {
				return err
			}
			sc.File = mp4
			sc.Thumb = thumb
			_ = s.Save(p)
		}

		active := mp4
		if p.Voice && sc.Dub == "" {
			if strings.TrimSpace(sc.Narration) == "" {
				sc.Narration, err = narrateScene(client, p.TextModel, *sc, sc.Duration)
				if err != nil {
					return err
				}
			}
			dub := filepath.Join(projDir, sc.ID+"_dub.mp4")
			if err := applyVoiceover(client, ffmpeg, ffprobe, mp4, dub, sc.Narration, p.VoiceID); err != nil {
				return err
			}
			sc.Dub = dub
			active = dub
			_ = s.Save(p)
		} else if p.Voice && sc.Dub != "" {
			active = sc.Dub
		}

		info, err := probeVideo(ffprobe, active)
		if err != nil {
			return err
		}
		srtSegs = append(srtSegs, SRTSegment{Duration: info.Duration, Text: sc.Narration})
		prevVideo = mp4
		clips = append(clips, active)
	}

	finalPath := filepath.Join(projDir, "final.mp4")
	p.Note = "Combining scenes with FFmpeg"
	_ = s.Save(p)
	if err := combineVideos(ffmpeg, ffprobe, clips, finalPath); err != nil {
		return err
	}

	if p.Subtitles {
		srtPath := filepath.Join(projDir, "final.srt")
		p.Note = "Generating subtitles (.srt)"
		_ = s.Save(p)
		if err := writeSRT(srtPath, srtSegs); err != nil {
			return err
		}
		p.SRTFile = srtPath

		if p.BurnSubtitles && buildSRT(srtSegs) != "" {
			p.Note = "Burning subtitles into final MP4"
			_ = s.Save(p)
			if err := burnSubtitles(ffmpeg, finalPath, srtPath, finalPath); err != nil {
				return err
			}
		}
	}

	p.Final = finalPath
	if p.AutoUpload {
		if p.Privacy == "scheduled" {
			p.State = "scheduled"
		} else {
			p.State = "upload_queue"
		}
	} else {
		p.State = "ready"
	}
	p.Note = "Completed"
	return s.Save(p)
}

func sha256File(path string) (string, error) {
	b, err := os.ReadFile(path)
	if err != nil {
		return "", err
	}
	sum := sha256.Sum256(b)
	return hex.EncodeToString(sum[:]), nil
}

func (s *Studio) runUpload(ctx context.Context, p *Project) error {
	if p.Final == "" {
		return errors.New("missing final video")
	}
	digest, err := sha256File(p.Final)
	if err != nil {
		return err
	}
	items, _ := s.List()
	for _, other := range items {
		if other.ID != p.ID && other.Digest == digest && other.YouTube != "" {
			return fmt.Errorf("duplicate video already uploaded as %s", other.YouTube)
		}
	}
	tok, err := ensureYouTubeToken(s.BaseDir, s.DataDir)
	if err != nil {
		return err
	}
	var lastPct int64
	vid, err := uploadVideoResumableChunked(
		tok.AccessToken,
		p.Final,
		p.Title,
		p.Description,
		p.Privacy,
		p.Audience,
		func(sent, total int64) {
			if total <= 0 {
				return
			}
			pct := sent * 100 / total
			if pct >= lastPct+10 || pct == 100 {
				lastPct = pct
				p.Note = fmt.Sprintf("Uploading %d%% (%d/%d bytes)", pct, sent, total)
				_ = s.Save(p)
			}
		},
		func() bool {
			if ctx.Err() != nil {
				return true
			}
			curr, err := s.Get(p.ID)
			return err == nil && curr.StopUpload
		},
	)
	if err != nil {
		return err
	}
	p.Digest = digest
	p.YouTube = vid
	p.State = "uploaded"
	p.Note = "Uploaded to YouTube"
	return s.Save(p)
}

func (s *Studio) Worker(ctx context.Context, kind string) {
	for ctx.Err() == nil {
		items, _ := s.List()
		now := time.Now().Unix()
		var target *Project
		for i := len(items) - 1; i >= 0; i-- {
			p := items[i]
			if kind == "render" && p.State == "queued" {
				target = &p
				break
			}
			if kind == "upload" && (p.State == "upload_queue" || (p.State == "scheduled" && p.PublishAt != nil && *p.PublishAt <= now)) {
				target = &p
				break
			}
		}
		if target == nil {
			select {
			case <-ctx.Done():
				return
			case <-time.After(time.Second):
				continue
			}
		}
		if kind == "upload" && target.State == "scheduled" && target.PublishAt != nil && now-*target.PublishAt > 300 {
			target.State = "ready"
			target.Error = "Scheduled time missed by more than 5 minutes"
			_ = s.Save(target)
			continue
		}
		if kind == "render" {
			target.State = "rendering"
		} else {
			target.State = "uploading"
		}
		_ = s.Save(target)

		var err error
		if kind == "render" {
			err = s.runRender(ctx, target)
		} else {
			err = s.runUpload(ctx, target)
		}
		if err != nil {
			if kind == "upload" {
				if ctx.Err() != nil || target.StopUpload {
					target.State = "ready"
				} else {
					target.State = "unknown"
				}
			} else {
				target.State = "error"
			}
			target.Error = err.Error()
			_ = s.Save(target)
		}
	}
}

package main

import (
	"bytes"
	"encoding/base64"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"math"
	"net/http"
	"net/url"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"time"
)

var allowedOrigins = map[string]bool{
	"https://openrouter.ai":    true,
	"https://us.openrouter.ai": true,
	"https://eu.openrouter.ai": true,
}

type OpenRouterClient struct {
	Key       string
	Origin    string
	HTTP      *http.Client
	HTTPVideo *http.Client
}

func NewOpenRouterClient(key, origin string) (*OpenRouterClient, error) {
	if origin == "" {
		origin = "https://openrouter.ai"
	}
	origin = strings.TrimRight(origin, "/")
	if !allowedOrigins[origin] {
		return nil, fmt.Errorf("openrouter origin not allowed: %s", origin)
	}

	noRedirect := func(req *http.Request, via []*http.Request) error {
		return http.ErrUseLastResponse
	}

	return &OpenRouterClient{
		Key:    key,
		Origin: origin,
		HTTP: &http.Client{
			Timeout:       90 * time.Second,
			CheckRedirect: noRedirect,
		},
		HTTPVideo: &http.Client{
			Timeout:       150 * time.Second,
			CheckRedirect: noRedirect,
		},
	}, nil
}

func (c *OpenRouterClient) Redact(s string) string {
	if c.Key == "" {
		return s
	}
	return strings.ReplaceAll(s, c.Key, "[REDACTED]")
}

func (c *OpenRouterClient) ValidateURL(endpoint string, video bool) (string, error) {
	full := endpoint
	if !strings.HasPrefix(endpoint, "http://") && !strings.HasPrefix(endpoint, "https://") {
		full = c.Origin + endpoint
	}
	u, err := url.Parse(full)
	if err != nil {
		return "", err
	}
	origin := u.Scheme + "://" + u.Host
	if !allowedOrigins[origin] {
		return "", fmt.Errorf("blocked URL origin: %s", origin)
	}
	if !strings.HasPrefix(u.Path, "/api/v1/") {
		return "", fmt.Errorf("blocked URL path: %s", u.Path)
	}
	if video && !strings.HasPrefix(u.Path, "/api/v1/videos/") && u.Path != "/api/v1/videos" {
		return "", fmt.Errorf("blocked video URL path: %s", u.Path)
	}
	return full, nil
}

func (c *OpenRouterClient) CallJSON(endpoint string, payload any, extraHeaders map[string]string, video bool) (map[string]any, error) {
	fullURL, err := c.ValidateURL(endpoint, video)
	if err != nil {
		return nil, err
	}

	var body io.Reader
	method := http.MethodGet
	if payload != nil {
		method = http.MethodPost
		b, err := json.Marshal(payload)
		if err != nil {
			return nil, err
		}
		body = bytes.NewReader(b)
	}

	req, err := http.NewRequest(method, fullURL, body)
	if err != nil {
		return nil, err
	}
	req.Header.Set("Authorization", "Bearer "+c.Key)
	req.Header.Set("Content-Type", "application/json")
	req.Header.Set("X-Title", "YouTube Automation Studio")
	for k, v := range extraHeaders {
		req.Header.Set(k, v)
	}

	client := c.HTTP
	if video {
		client = c.HTTPVideo
	}
	resp, err := client.Do(req)
	if err != nil {
		return nil, errors.New(c.Redact(err.Error()))
	}
	defer resp.Body.Close()

	raw, _ := io.ReadAll(resp.Body)
	if resp.StatusCode < 200 || resp.StatusCode >= 300 {
		return nil, errors.New(c.Redact(fmt.Sprintf("HTTP %d: %s", resp.StatusCode, string(raw))))
	}

	var out map[string]any
	if err := json.Unmarshal(raw, &out); err != nil {
		return nil, fmt.Errorf("invalid JSON from OpenRouter: %s", c.Redact(err.Error()))
	}
	return out, nil
}

func (c *OpenRouterClient) CallBytes(endpoint string, payload any, accept string) ([]byte, error) {
	fullURL, err := c.ValidateURL(endpoint, false)
	if err != nil {
		return nil, err
	}
	b, err := json.Marshal(payload)
	if err != nil {
		return nil, err
	}
	req, err := http.NewRequest(http.MethodPost, fullURL, bytes.NewReader(b))
	if err != nil {
		return nil, err
	}
	req.Header.Set("Authorization", "Bearer "+c.Key)
	req.Header.Set("Content-Type", "application/json")
	req.Header.Set("Accept", accept)
	req.Header.Set("X-Title", "YouTube Automation Studio")

	resp, err := c.HTTP.Do(req)
	if err != nil {
		return nil, errors.New(c.Redact(err.Error()))
	}
	defer resp.Body.Close()

	raw, _ := io.ReadAll(resp.Body)
	if resp.StatusCode < 200 || resp.StatusCode >= 300 {
		return nil, errors.New(c.Redact(fmt.Sprintf("HTTP %d: %s", resp.StatusCode, string(raw))))
	}
	return raw, nil
}

func (c *OpenRouterClient) Download(rawURL, target string) error {
	fullURL, err := c.ValidateURL(rawURL, true)
	if err != nil {
		return err
	}
	req, err := http.NewRequest(http.MethodGet, fullURL, nil)
	if err != nil {
		return err
	}
	req.Header.Set("Authorization", "Bearer "+c.Key)
	req.Header.Set("X-Title", "YouTube Automation Studio")

	resp, err := c.HTTPVideo.Do(req)
	if err != nil {
		return errors.New(c.Redact(err.Error()))
	}
	defer resp.Body.Close()

	if resp.StatusCode < 200 || resp.StatusCode >= 300 {
		return fmt.Errorf("video download failed: HTTP %d", resp.StatusCode)
	}
	if strings.Contains(resp.Header.Get("Content-Type"), "application/json") {
		return errors.New("unexpected JSON response while downloading video")
	}
	if err := os.MkdirAll(filepath.Dir(target), 0o755); err != nil {
		return err
	}

	part := target + ".part"
	f, err := os.Create(part)
	if err != nil {
		return err
	}
	n, err := io.Copy(f, resp.Body)
	_ = f.Close()
	if err != nil {
		_ = os.Remove(part)
		return err
	}
	if n < 32 {
		_ = os.Remove(part)
		return fmt.Errorf("downloaded video too small (%d bytes)", n)
	}
	return os.Rename(part, target)
}

type ProbeInfo struct {
	Width    int
	Height   int
	Duration float64
	HasAudio bool
}

func findFFTools(baseDir string) (string, string, error) {
	locate := func(envKey, name string) (string, error) {
		if v := os.Getenv(envKey); v != "" {
			if _, err := os.Stat(v); err == nil {
				return v, nil
			}
		}
		local := filepath.Join(baseDir, name)
		if _, err := os.Stat(local); err == nil {
			return local, nil
		}
		return exec.LookPath(name)
	}
	ffmpeg, err := locate("FFMPEG_PATH", "ffmpeg")
	if err != nil {
		return "", "", fmt.Errorf("ffmpeg not found: %w", err)
	}
	ffprobe, err := locate("FFPROBE_PATH", "ffprobe")
	if err != nil {
		return "", "", fmt.Errorf("ffprobe not found: %w", err)
	}
	return ffmpeg, ffprobe, nil
}

func runProcess(bin string, args []string, cwd string) (string, error) {
	cmd := exec.Command(bin, args...)
	if cwd != "" {
		cmd.Dir = cwd
	}
	var stdout, stderr bytes.Buffer
	cmd.Stdout = &stdout
	cmd.Stderr = &stderr
	if err := cmd.Run(); err != nil {
		msg := stderr.String()
		if len(msg) > 1300 {
			msg = msg[len(msg)-1300:]
		}
		return "", fmt.Errorf("%s failed: %w (%s)", bin, err, msg)
	}
	return stdout.String(), nil
}

func probeVideo(ffprobe, path string) (ProbeInfo, error) {
	out, err := runProcess(ffprobe, []string{
		"-v", "error", "-show_format", "-show_streams", "-of", "json", path,
	}, "")
	if err != nil {
		return ProbeInfo{}, err
	}
	var parsed struct {
		Streams []struct {
			CodecType string `json:"codec_type"`
			Width     int    `json:"width"`
			Height    int    `json:"height"`
		} `json:"streams"`
		Format struct {
			Duration string `json:"duration"`
		} `json:"format"`
	}
	if err := json.Unmarshal([]byte(out), &parsed); err != nil {
		return ProbeInfo{}, err
	}

	info := ProbeInfo{}
	for _, s := range parsed.Streams {
		if s.CodecType == "video" && info.Width == 0 {
			info.Width = s.Width
			info.Height = s.Height
		}
		if s.CodecType == "audio" {
			info.HasAudio = true
		}
	}
	fmt.Sscanf(parsed.Format.Duration, "%f", &info.Duration)
	return info, nil
}

func extractFrame(ffmpeg, ffprobe, video, target string, last bool) error {
	info, err := probeVideo(ffprobe, video)
	if err != nil {
		return err
	}
	maxSide := math.Max(float64(info.Width), math.Max(float64(info.Height), 1))
	scale := math.Min(960.0/maxSide, 1.0)
	outW := max(2, int(math.Round(float64(info.Width)*scale))/2*2)
	outH := max(2, int(math.Round(float64(info.Height)*scale))/2*2)

	positions := []float64{info.Duration / 2, 0}
	if last {
		positions = []float64{math.Max(0, info.Duration-0.15), info.Duration / 2, 0}
	}
	for _, pos := range positions {
		_, err := runProcess(ffmpeg, []string{
			"-y", "-loglevel", "error",
			"-ss", fmt.Sprintf("%.3f", pos),
			"-i", video,
			"-frames:v", "1",
			"-vf", fmt.Sprintf("scale=%d:%d", outW, outH),
			"-q:v", "3",
			target,
		}, "")
		if err == nil {
			if st, err := os.Stat(target); err == nil && st.Size() > 100 {
				return nil
			}
		}
	}
	return fmt.Errorf("could not extract frame from %s", video)
}

func combineVideos(ffmpeg, ffprobe string, paths []string, target string) error {
	if len(paths) == 0 {
		return errors.New("no clips to combine")
	}
	first, err := probeVideo(ffprobe, paths[0])
	if err != nil {
		return err
	}
	w := max(2, first.Width/2*2)
	h := max(2, first.Height/2*2)

	workDir := filepath.Join(filepath.Dir(target), "_combine_tmp")
	if err := os.MkdirAll(workDir, 0o755); err != nil {
		return err
	}
	defer os.RemoveAll(workDir)

	var lines []string
	for i, p := range paths {
		info, err := probeVideo(ffprobe, p)
		if err != nil {
			return err
		}
		outClip := filepath.Join(workDir, fmt.Sprintf("clip_%04d.mp4", i))
		args := []string{"-y", "-loglevel", "error", "-i", p}
		if !info.HasAudio {
			args = append(args,
				"-f", "lavfi", "-i", "anullsrc=r=48000:cl=stereo",
				"-map", "0:v:0", "-map", "1:a:0",
			)
		} else {
			args = append(args, "-map", "0:v:0", "-map", "0:a:0")
		}
		vf := fmt.Sprintf("scale=%d:%d:force_original_aspect_ratio=decrease,pad=%d:%d:(ow-iw)/2:(oh-ih)/2:black,setsar=1,fps=30", w, h, w, h)
		args = append(args,
			"-vf", vf,
			"-t", fmt.Sprintf("%.6f", info.Duration),
			"-c:v", "libx264", "-preset", "veryfast", "-crf", "20", "-pix_fmt", "yuv420p",
			"-c:a", "aac", "-strict", "experimental", "-ar", "48000", "-ac", "2", "-b:a", "160k",
		)
		if info.HasAudio {
			args = append(args, "-af", "apad")
		}
		args = append(args, outClip)
		if _, err := runProcess(ffmpeg, args, ""); err != nil {
			return err
		}
		lines = append(lines, fmt.Sprintf("file '%s'", filepath.Base(outClip)))
	}

	concatTxt := filepath.Join(workDir, "concat.txt")
	if err := os.WriteFile(concatTxt, []byte(strings.Join(lines, "\n")), 0o644); err != nil {
		return err
	}

	_, err = runProcess(ffmpeg, []string{
		"-y", "-loglevel", "error", "-f", "concat", "-i", concatTxt,
		"-c", "copy", "-movflags", "+faststart", target,
	}, workDir)
	return err
}

// ---------- Subtitle (.srt) Generation & Burn-in ----------

type SRTSegment struct {
	Duration float64
	Text     string
}

func formatSRTTimestamp(seconds float64) string {
	totalMS := uint64(math.Round(math.Max(0, seconds) * 1000))
	hrs := totalMS / 3_600_000
	mins := (totalMS % 3_600_000) / 60_000
	secs := (totalMS % 60_000) / 1000
	ms := totalMS % 1000
	return fmt.Sprintf("%02d:%02d:%02d,%03d", hrs, mins, secs, ms)
}

func buildSRT(segments []SRTSegment) string {
	cursor := 0.0
	idx := 1
	var blocks []string
	for _, seg := range segments {
		d := math.Max(0, seg.Duration)
		txt := strings.TrimSpace(seg.Text)
		if txt != "" && d > 0 {
			blocks = append(blocks, fmt.Sprintf("%d\n%s --> %s\n%s", idx, formatSRTTimestamp(cursor), formatSRTTimestamp(cursor+d), txt))
			idx++
		}
		cursor += d
	}
	if len(blocks) == 0 {
		return ""
	}
	return strings.Join(blocks, "\n\n") + "\n"
}

func writeSRT(target string, segments []SRTSegment) error {
	return os.WriteFile(target, []byte(buildSRT(segments)), 0o644)
}

func burnSubtitles(ffmpeg, source, srtPath, target string) error {
	srtName := filepath.Base(srtPath)
	cwd := filepath.Dir(srtPath)
	style := "Fontsize=20,PrimaryColour=&H00FFFFFF,OutlineColour=&H00000000,BorderStyle=1,Outline=2"
	vf := fmt.Sprintf("subtitles='%s':force_style='%s'", srtName, style)
	tmp := target + ".sub.tmp.mp4"
	_, err := runProcess(ffmpeg, []string{
		"-y", "-loglevel", "error",
		"-i", source,
		"-vf", vf,
		"-c:v", "libx264", "-preset", "veryfast", "-crf", "20", "-pix_fmt", "yuv420p",
		"-c:a", "copy", "-movflags", "+faststart",
		tmp,
	}, cwd)
	if err != nil {
		return err
	}
	return os.Rename(tmp, target)
}

func imageDataURI(path string) (string, error) {
	b, err := os.ReadFile(path)
	if err != nil {
		return "", err
	}
	if len(b) > 8*1024*1024 {
		return "", errors.New("image exceeds 8 MB limit")
	}
	mime := "image/jpeg"
	switch strings.ToLower(filepath.Ext(path)) {
	case ".png":
		mime = "image/png"
	case ".webp":
		mime = "image/webp"
	}
	return "data:" + mime + ";base64," + base64.StdEncoding.EncodeToString(b), nil
}

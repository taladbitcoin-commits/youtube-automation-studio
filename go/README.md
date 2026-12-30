# YouTube Automation Studio — Go v1.0.0

Single-binary YouTube automation studio ภาษา **Go** (`net/http` stdlib + `modernc.org/sqlite` pure Go + `//go:embed`) ที่อัปเกรดฟีเจอร์ครบเทียบเท่า **Rust v1.0.0**

## ฟีเจอร์ครบทุกอย่างเหมือน Rust v1.0.0
- **Single Binary + Embedded UI (`//go:embed assets/*`):** ฝัง `assets/index.html` ลงใน binary เดียว (รองรับการวาง `templates/index.html` ข้าง binary เพื่อ override)
- **SSE Real-time Progress (`GET /api/events`):** สตรีมความคืบหน้าผ่าน channel + `http.Flusher`
- **Cost Estimator (`POST /api/estimate`):** คำนวณค่าใช้จ่ายโดยประมาณ (USD) แยกส่วนวิดีโอ, LLM และ ElevenLabs TTS
- **Subtitles `.srt` & Burn-in:** สร้าง `final.srt` อัตโนมัติ (ดาวน์โหลดได้ที่ `/media/:pid/final/srt`) และรองรับ `burn_subtitles: true`
- **Chunked Resumable Upload (2 MB) + Retry/Backoff:** สตรีมทีละ 2 MB ด้วย `io.SectionReader` (รองรับ `308 Resume Incomplete` และ retry สูงสุด 4 รอบ)
- **HTTP Range Streaming (`206`):** ใช้ `http.ServeFile` ในตัว Go stdlib
- **Dirty-Flag Scene Invalidation:** ล้างแคชเฉพาะฉากที่แก้ไข `prompt`/`duration`/`narration` หรือ `voice_id`
- **OAuth2 PKCE (`POST /api/connect`) & Auto-refresh:** รองรับ `client_secret*.json` (PKCE `S256` + CSRF `state`) และต่ออายุ token อัตโนมัติก่อนหมดอายุ 60 วินาที
- **YouTube Analytics API v2 (`GET /api/analytics`):** ดึงสถิติย้อนหลัง 28 วันหรือรายวิดีโอ (ต้องเปิดใช้ **YouTube Analytics API** ใน Google Cloud Console)
- **Security & Multi-Channel Workspaces:** `TRUSTED_HOSTS`, constant-time `STUDIO_API_TOKEN`, `X-Studio: 1` guard, และแยก `youtube.json` ตาม workspace (`GET/POST /api/workspaces`)
- **Graceful Shutdown (`SIGINT`/`SIGTERM`), Unit Tests & Pure-Go Cross-Compile CI**

## วิธีใช้งาน
```bash
go mod tidy
go test ./...
go run .
```
หรือ cross-compile จากเครื่องเดียวได้ทันที (ไม่ต้องใช้ C compiler):
```bash
CGO_ENABLED=0 GOOS=windows GOARCH=amd64 go build -o youtube-automation-studio.exe .
```

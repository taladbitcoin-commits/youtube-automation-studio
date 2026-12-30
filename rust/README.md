# YouTube Automation Studio — Rust v1.0.0

Single-binary YouTube automation studio ภาษา **Rust** (`Axum` + `Tokio` + `rusqlite` + `tower-http` + `rust-embed`) ที่พอร์ตและพัฒนาต่อจาก [UncleLabsBlacksmith/YouTube-Automation](https://github.com/UncleLabsBlacksmith/YouTube-Automation) จนครบสมบูรณ์

## สิ่งที่เพิ่มใน v1.0.0
- **Single Binary + Embedded UI (`rust-embed` + `mime_guess`):** ฝังหน้าเว็บแดชบอร์ด (`assets/index.html`) ลงใน binary เดียวพร้อมใช้งานทันที (รองรับ Cost Estimator, Storyboard Planner, SSE live events, Workspaces, และ Analytics) และยัง override ด้วย `templates/index.html` ภายนอกได้ถ้าต้องการ
- **YouTube Analytics API (`GET /api/analytics`):** ดึงสถิติ `views`, `estimatedMinutesWatched`, `averageViewDuration`, `averageViewPercentage`, `likes`, และ `subscribersGained` ย้อนหลัง 28 วัน (รองรับ `?start_date=YYYY-MM-DD&end_date=YYYY-MM-DD&by=day|video`)
  - **หมายเหตุ:** ตอนเชื่อมต่อ OAuth2 ใหม่ผ่าน `POST /api/connect` ระบบจะขอ scope `yt-analytics.readonly` เพิ่มให้อัตโนมัติ (ต้องเปิดใช้ **YouTube Analytics API** ใน Google Cloud Console ด้วย)

## สรุปฟีเจอร์ทั้งหมด (v0.1 – v1.0)
- `GET /`, `/assets/*path` — Embedded UI & static assets
- `GET /media/:pid/:sid/:field` — HTTP Range streaming (`206`) สำหรับ `.mp4`, `.jpg`, `.png`, `.webp`, `.srt`
- `GET /api/events` — SSE real-time progress
- `POST /api/estimate` — Pre-render USD cost estimator
- `GET /api/workspaces`, `POST /api/workspaces` — Multi-channel workspaces (`X-Workspace` / `?workspace=`)
- `POST /api/connect` — YouTube OAuth2 PKCE (`S256`) + CSRF `state` + auto-refresh token
- `GET /api/channel` — รายการวิดีโอและสถิติช่อง (YouTube Data API v3)
- `GET /api/analytics` — รายงานสถิติ (YouTube Analytics API v2)
- `POST /api/plan`, `POST /api/project/:pid` — OpenRouter storyboard, ElevenLabs TTS (`elevenlabs/eleven-v3`), FFmpeg combine & `.srt` subtitle burn-in, 2 MB chunked resumable upload + retry/backoff
- Security: `TRUSTED_HOSTS`, optional constant-time `STUDIO_API_TOKEN`, `X-Studio: 1` guard, Graceful shutdown (`SIGINT`/`SIGTERM`), unit tests & GitHub Actions CI

## วิธีใช้งาน
```bash
cargo test
cargo run --release
```
เปิดที่ `http://localhost:5077` (ไม่ต้องติดตั้ง Python หรือ Node.js; เพียงมี FFmpeg/FFprobe และวาง `client_secret*.json` ไว้ข้าง binary เพื่อเชื่อมต่อ YouTube)

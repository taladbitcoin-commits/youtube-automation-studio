# YouTube Automation Studio

สตูดิโออัตโนมัติสำหรับทำคลิป YouTube แบบ single-binary มี 3 เวอร์ชันใน repo เดียว: **Go**, **Rust** และ **Blood** (ทดลอง)

> **เครดิตต้นฉบับ:** โปรเจกต์นี้เป็นเวอร์ชันพอร์ต/ทดลองต่อยอดจากต้นฉบับ Python [UncleLabsBlacksmith/YouTube-Automation](https://github.com/UncleLabsBlacksmith/YouTube-Automation) โดย UncleLabsBlacksmith (ลุงวิศวกร) ขอบคุณต้นฉบับสำหรับไอเดียและโครงสร้างฟีเจอร์ค่ะ

## โครงสร้าง

| โฟลเดอร์ | ภาษา | สถานะ |
|---|---|---|
| [`go/`](go/) | Go (`net/http` + `modernc.org/sqlite` + `//go:embed`) | ✅ ทดสอบผ่านครบ |
| [`rust/`](rust/) | Rust (Axum + Tokio + rusqlite + rust-embed) | ✅ ทดสอบผ่าน (แก้ borrow error 1 จุด) |
| [`blood/`](blood/) | Blood v0.0.25 (ทดลอง) | ⚠️ ยังคอมไพล์ไม่ได้ ดูข้อจำกัดด้านล่าง |

## ฟีเจอร์ (Go / Rust เทียบเท่ากัน)

- Single binary + embedded web UI (override ด้วย `templates/index.html` ได้)
- วางแผน storyboard ด้วย OpenRouter (ค่าเริ่มต้น `google/gemini-2.5-flash-lite`), สร้างวิดีโอ + เสียงพากย์ ElevenLabs (`elevenlabs/eleven-v3`) ผ่าน OpenRouter, รวมไฟล์ด้วย FFmpeg, ซับไตเติล `.srt` + burn-in
- อัปโหลด YouTube แบบ chunked resumable 2 MB + retry/backoff, OAuth2 PKCE + auto-refresh, YouTube Analytics API v2
- SSE real-time progress, cost estimator (USD), multi-channel workspaces, HTTP Range streaming
- Security: `TRUSTED_HOSTS`, `STUDIO_API_TOKEN` (constant-time), `X-Studio: 1` guard, graceful shutdown

Blood version เป็นชุดทดลองขนาดเล็กกว่า: REST API + SQLite (projects/scenes), budget guard, คิวงานโซเชียล (youtube/facebook/tiktok) พร้อม dedup, เรียก FFmpeg รวมซีน — ยังไม่ผูก OAuth2/YouTube จริง

## สิ่งที่ต้องมีเพื่อใช้งานจริง

- `OPENROUTER_API_KEY` — สำหรับ LLM / สร้างวิดีโอ / TTS (มีค่าใช้จ่ายตามการใช้)
- `client_secret*.json` จาก Google Cloud — สำหรับเชื่อม YouTube (OAuth2) และเปิดใช้ YouTube Data API v3 + YouTube Analytics API
- `YOUTUBE_API_KEY` (ถ้าใช้), `STUDIO_API_TOKEN` (แนะนำเมื่อเปิดออกนอกเครื่อง)
- FFmpeg / FFprobe ในเครื่อง

## ผลทดสอบ (30 ธ.ค. 2026, Linux x86_64, ทดสอบ local เท่านั้น ไม่ใส่ API key จริง)

### Go v1.0.0 — ผ่านครบ ✅
- `go mod tidy`, `go vet ./...` สะอาด, `go test ./...` ผ่าน 7/7
- `CGO_ENABLED=0 go build` ได้ binary เดี่ยว ~15 MB (static)
- รันจริง: `GET /` 200, `GET /api/state` 200, `POST /api/estimate` 200

### Rust v1.0.0 — ผ่านหลังแก้ 1 จุด ✅
- เดิมคอมไพล์ไม่ผ่าน: borrow error `E0500` ที่ `src/studio.rs` (closure อัปโหลดยืม `p` ซ้อนกับ `&p.title` ฯลฯ) — แก้โดย clone `title`/`description`/`privacy` ก่อนเรียก upload (อยู่ในโค้ดชุดนี้แล้ว)
- `cargo test` ผ่าน 10/10, `cargo build --release` ได้ binary ~12 MB
- รันจริง: `GET /` 200, `GET /api/state` 200

### Blood v0.0.25 — ยังคอมไพล์ไม่ได้ ⚠️
- โครงสร้างแพ็กเกจใช้ `blood.toml` + ไฟล์ `.bl` แต่ Blood compiler จริง (ทดสอบกับ 0.0.26) ต้องการ `package.blood` + ไฟล์ `.blood`
- ซอร์สเขียนด้วย syntax แบบ Rust (`mod`, `use`, `impl`, `String`, `&str`) ซึ่งไม่ใช่ syntax ของ Blood จริง — `blood check` ปฏิเสธตั้งแต่บรรทัด `use ...`
- ถือเป็นโครงร่าง/สเปกสำหรับพอร์ตต่อ ไม่ใช่โค้ดที่รันได้ในตอนนี้ และ Blood เองยังเป็น pre-alpha, HTTP/TLS/Crypto ยังไม่ผ่าน audit — รันเฉพาะ loopback เท่านั้น

## วิธีรัน

```bash
# Go
cd go && go mod tidy && go test ./... && go run .
# Rust
cd rust && cargo test && cargo run --release
```
เปิด `http://localhost:5077` (เปลี่ยนพอร์ตด้วย `STUDIO_PORT`)

คู่มือภาษาไทย: [`go/readme_go_v1_0_0_th.md`](go/readme_go_v1_0_0_th.md) และ [`rust/youtube_automation_studio_rust_v1_0_0.html`](rust/youtube_automation_studio_rust_v1_0_0.html)

# คู่มือการติดตั้งและใช้งาน YouTube Automation Studio (Go v1.0.0)

คู่มือฉบับนี้ครอบคลุมการติดตั้ง การตั้งค่า Google Cloud OAuth2 และ YouTube Analytics API การคอมไพล์แบบ Single Binary (Pure Go ไม่ต้องใช้ CGO) การใช้งานฟีเจอร์หลัก และรายการ API ทั้งหมดของ **YouTube Automation Studio — Go v1.0.0**

> หมายเหตุ: ไฟล์โค้ดชุดนี้ถูกออกแบบและแพ็กเกจให้ครบตามสเปก Go v1.0.0 โดยยังไม่ได้รันคำสั่ง `go mod tidy`, `go test ./...` หรือ `go build` ภายในสภาพแวดล้อม sandbox กรุณารันตรวจสอบบนเครื่องของคุณก่อนใช้งานจริง

## 1. สิ่งที่ต้องเตรียม (Prerequisites)

- **Go 1.22 ขึ้นไป** สำหรับคอมไพล์หรือรันโปรเจกต์
- **FFmpeg และ FFprobe** ติดตั้งและเพิ่มไว้ใน `PATH` ของระบบ (สำหรับรวมภาพ/เสียง, ปรับความเร็วเสียง และ burn-in ซับไตเติล)
- **OpenRouter API Key** สำหรับเรียกใช้โมเดลวางแผนบท/ฉาก, สร้างวิดีโอ และ ElevenLabs TTS (`elevenlabs/eleven-v3`)
- **ไฟล์ Google OAuth2 Desktop Client** (`client_secret*.json`) จาก Google Cloud Console พร้อมเปิดใช้งาน:
  - **YouTube Data API v3**
  - **YouTube Analytics API** (จำเป็นสำหรับ `GET /api/analytics`)

## 2. โครงสร้างโปรเจกต์

```text
youtube-automation-go-v1.0.0/
├── go.mod                      # dependencies (uuid, godotenv, modernc.org/sqlite)
├── main.go                     # HTTP server (net/http), //go:embed UI, routes, graceful shutdown
├── studio.go                   # SQLite store, SSE broker, Cost estimator, Worker, Render & Upload
├── providers.go                # OpenRouter, ElevenLabs, OAuth2 PKCE, Chunked Upload, Analytics v2
├── media.go                    # OpenRouter client (allowlist), FFmpeg/FFprobe, SRT & burn-in
├── security.go                 # TRUSTED_HOSTS, constant-time token check, workspace sanitizer
├── main_test.go                # ชุดทดสอบยูนิต 7 รายการ
├── assets/
│   └── index.html              # หน้าเว็บ UI ที่ฝังลงใน binary เดียว
└── .github/workflows/ci.yml    # GitHub Actions: vet, test และ pure-Go cross-compile
```

## 3. การติดตั้งและการรัน

แตกไฟล์ `youtube-automation-go-v1.0.0.zip` แล้วเปิดเทอร์มินัลในโฟลเดอร์โปรเจกต์

### 3.1 ดาวน์โหลดแพ็กเกจและรันทดสอบ

```bash
go mod tidy
go test ./...
```

### 3.2 รันใช้งานทันที

```bash
go run .
```

เปิดเบราว์เซอร์ไปที่ `http://127.0.0.1:5077`

### 3.3 คอมไพล์เป็น Single Binary (Cross-Compile)

เพราะใช้ `modernc.org/sqlite` แบบ pure Go และ `//go:embed assets/*` จึงปิด CGO (`CGO_ENABLED=0`) เพื่อสร้างไบนารีเดียวข้ามระบบปฏิบัติการได้ทันทีโดยไม่ต้องลง C compiler

```bash
# Linux (amd64)
CGO_ENABLED=0 GOOS=linux GOARCH=amd64 go build -o youtube-automation-studio-linux .

# Windows (amd64)
CGO_ENABLED=0 GOOS=windows GOARCH=amd64 go build -o youtube-automation-studio.exe .

# macOS (Apple Silicon / arm64)
CGO_ENABLED=0 GOOS=darwin GOARCH=arm64 go build -o youtube-automation-studio-darwin-arm64 .
```

> หากต้องการปรับแต่งหน้า UI โดยไม่คอมไพล์ใหม่ สามารถวางไฟล์ `templates/index.html` ไว้ข้างไฟล์ binary เพื่อ override UI ที่ฝังมาได้

## 4. การตั้งค่าสภาพแวดล้อม (.env / Environment Variables)

กำหนดค่าผ่านไฟล์ `.env` หรือ environment variable ของระบบก่อนรัน

| ตัวแปร | ค่าเริ่มต้น | คำอธิบาย |
| :--- | :--- | :--- |
| `STUDIO_PORT` | `5077` | พอร์ตสำหรับ HTTP server |
| `STUDIO_DATA` | `studio_data` | โฟลเดอร์เก็บ SQLite, ไฟล์สื่อ และไฟล์ `youtube.json` |
| `TRUSTED_HOSTS` | (local hosts) | รายชื่อ Host เพิ่มเติมที่อนุญาต (คั่นด้วยจุลภาค) |
| `STUDIO_API_TOKEN` | (ว่าง) | ถ้ากำหนดไว้ คำขอ API ที่ป้องกันจะตรวจโทเคนแบบ constant-time |

**ความปลอดภัยฝั่งเครื่อง (Local CSRF Guard):**
คำขอ `POST` ทั้งหมดต้องแนบ Header ดังนี้:
- `Content-Type: application/json`
- `X-Studio: 1`

## 5. การเชื่อมต่อ Google OAuth2 & YouTube Analytics API

1. เข้าไปที่ Google Cloud Console (`https://console.cloud.google.com/`) แล้วสร้างหรือเลือกโปรเจกต์
2. ไปที่ **APIs & Services → Library** แล้วเปิดใช้งาน:
   - **YouTube Data API v3**
   - **YouTube Analytics API**
3. ตั้งค่า **OAuth consent screen** (สำหรับทดสอบให้เพิ่มอีเมลบัญชีช่อง YouTube ใน **Test users**)
4. สร้าง **Credentials → OAuth client ID → Desktop app** แล้วดาวน์โหลดไฟล์ `client_secret*.json`
5. วางไฟล์ `client_secret*.json` ไว้ในโฟลเดอร์ `studio_data` (หรือโฟลเดอร์ workspace ของช่องนั้น ๆ)
6. กดเชื่อมต่อผ่านหน้าเว็บ หรือเรียก `POST /api/connect` ระบบจะใช้ **OAuth2 PKCE (`S256`)** พร้อม CSRF `state` และต่ออายุ token อัตโนมัติก่อนหมดอายุ 60 วินาที

## 6. การใช้งานฟีเจอร์หลัก

### 6.1 จัดการหลายช่อง (Multi-Channel Workspaces)
แยกไฟล์ `youtube.json` และสิทธิ์ OAuth ของแต่ละช่องออกจากกันได้ผ่าน:
- ดูรายการ workspace: `GET /api/workspaces`
- สร้างหรือสลับ workspace: `POST /api/workspaces`

### 6.2 ประเมินค่าใช้จ่ายล่วงหน้า (Cost Estimator)
ก่อนสั่งเรนเดอร์จริง สามารถเรียก `POST /api/estimate` เพื่อดูค่าใช้จ่ายโดยประมาณ (USD) แยกตามส่วนวิดีโอ, LLM และ ElevenLabs TTS

### 6.3 ซับไตเติล `.srt` และ Burn-in
เมื่อเรนเดอร์เสร็จ ระบบจะสร้างไฟล์ `final.srt` ให้อัตโนมัติ (ดาวน์โหลดได้ที่ `/media/{pid}/final/srt`) และหากเปิดตัวเลือก `burn_subtitles: true` FFmpeg จะฝังซับไตเติลลงบนวิดีโอทันที

### 6.4 อัปโหลดแบบ Chunked Resumable (2 MB)
ระบบสตรีมไฟล์ทีละ 2 MB ด้วย `io.SectionReader` รองรับ `308 Resume Incomplete` และ retry สูงสุด 4 รอบ พร้อมส่งความคืบหน้าแบบเรียลไทม์ผ่าน **SSE (`GET /api/events`)**

### 6.5 แก้ไขฉากด้วย Dirty-Flag Invalidation
เมื่อแก้ไข `prompt`, `duration`, `narration` หรือ `voice_id` ของฉากใด ระบบจะล้างแคชเฉพาะฉากนั้นโดยไม่สร้างฉากอื่นใหม่ทั้งหมด

## 7. รายการ API Endpoints

| Method & Path | หน้าที่ |
| :--- | :--- |
| `GET /` | หน้าเว็บ UI (จาก `//go:embed assets/*` หรือ `templates/index.html`) |
| `GET /media/{pid}/{sid}/{field}` | สตรีมไฟล์สื่อแบบ HTTP Range `206` และดาวน์โหลด `.srt` |
| `GET /api/events` | สตรีมสถานะความคืบหน้าแบบเรียลไทม์ (Server-Sent Events) |
| `POST /api/estimate` | คำนวณค่าใช้จ่ายโดยประมาณ (USD) |
| `GET /api/workspaces` | แสดงรายการ workspace ทั้งหมด |
| `POST /api/workspaces` | สร้างหรือสลับ workspace |
| `GET /api/state` | ดึงสถานะโปรเจกต์และการตั้งค่าปัจจุบัน |
| `GET /api/options` / `POST /api/options` | อ่าน/รีเฟรชรายการโมเดลและเสียง |
| `POST /api/settings` | บันทึกการตั้งค่า (API keys, token ฯลฯ) |
| `POST /api/plan` | สร้างแผนวิดีโอและฉากใหม่ด้วย AI |
| `POST /api/project/{pid}` | จัดการโปรเจกต์ (แก้ไขฉาก, เรนเดอร์, อัปโหลด, ยกเลิก) |
| `POST /api/connect` | เริ่มขั้นตอน OAuth2 PKCE เพื่อเชื่อมต่อช่อง YouTube |
| `GET /api/channel` | ดึงข้อมูลช่อง YouTube ที่เชื่อมต่ออยู่ |
| `GET /api/analytics` | ดึงสถิติ YouTube Analytics API v2 (ย้อนหลัง 28 วันหรือรายวิดีโอ) |

## 8. การแก้ปัญหาเบื้องต้น (Troubleshooting)

- **`GET /api/analytics` แจ้งสิทธิ์ไม่พอหรือ API ไม่ทำงาน:** ตรวจสอบว่าเปิด **YouTube Analytics API** ใน Google Cloud Console แล้ว และเชื่อมต่อ OAuth ใหม่เพื่อให้ token มีขอบเขตสิทธิ์ `yt-analytics.readonly`
- **ได้รับ `401 Unauthorized`:** ตรวจสอบค่า `STUDIO_API_TOKEN` ที่ตั้งไว้กับโทเคนที่ส่งมากับคำขอ
- **เรนเดอร์หรือ burn-in ซับไตเติลไม่สำเร็จ:** ตรวจสอบด้วย `ffmpeg -version` และ `ffprobe -version` ว่าติดตั้งและอยู่ใน `PATH` ของระบบเรียบร้อยแล้ว
- **ไม่สามารถเปิดพอร์ต `5077`:** เปลี่ยนพอร์ตผ่านตัวแปร `STUDIO_PORT` หรือปิดโปรเซสเดิมที่ใช้งานพอร์ตนี้อยู่
- **ปิดโปรแกรมระหว่างเรนเดอร์/อัปโหลด:** กด `Ctrl+C` (`SIGINT`) หรือส่ง `SIGTERM` ระบบจะหยุดงานค้างอย่างปลอดภัยผ่าน `signal.NotifyContext`

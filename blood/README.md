# YouTube Automation Studio (Blood v0.0.25) — V1 & V2

ชุดทดลองคู่ขนานกับเวอร์ชัน Go v1.0.0 และ Rust v1.0.0 สำหรับ Nangfa AI Content Automation Platform (V1–V20)

> **ข้อควรระวัง:** Blood `v0.0.25` ยังอยู่ในช่วง early pre-alpha และไลบรารี HTTP/TLS/Crypto ยังไม่ได้ผ่านการ audit แนะนำให้รันเฉพาะบน loopback (`127.0.0.1:5077`) เพื่อทดสอบในเครื่องเท่านั้น และยังไม่ผูกบัญชี YouTube / OAuth2 จริง

## โครงสร้างโปรเจกต์
- `blood.toml` — ตั้งค่าแพ็กเกจและสิทธิ์ `[test_caps]`
- `assets/index.html` — หน้าเว็บ UI แบบง่ายสำหรับกดทดสอบผ่านเบราว์เซอร์
- `src/models.bl` — โครงสร้างข้อมูล `Project`, `Scene`, `ProjectStatus`
- `src/db.bl` — จัดเก็บและโหลดโปรเจกต์ด้วย SQLite
- `src/media.bl` — เรียก FFmpeg รวมซีนเป็นไฟล์ MP4
- `src/security.bl` — `TRUSTED_HOSTS`, `STUDIO_API_TOKEN`, และ `X-Studio: 1` CSRF Guard
- `src/budget.bl` — Atomic Budget Guard ด้วย `BEGIN IMMEDIATE` ของ SQLite
- `src/queue.bl` — คิวงาน Social (`youtube`, `facebook`, `tiktok`) พร้อม `dedup_key` กันงานซ้ำ
- `src/http_api.bl` — REST API Routes และเสิร์ฟไฟล์ `assets/index.html`
- `src/main.bl` — เปิด HTTP Server ที่ `http://127.0.0.1:5077`
- `prep_fixtures.sh` — สคริปต์สร้างไฟล์วิดีโอทดสอบ (`s1.mp4`, `s2.mp4`)
- `run_bench.sh` — สคริปต์รันทดสอบ V1–V2 และวัดผล Benchmark

## วิธีรันทดสอบบน Linux
```bash
export BLOOD_TOOLCHAIN=local
blood check && blood run
```
จากนั้นเปิดเบราว์เซอร์ไปที่ `http://127.0.0.1:5077`

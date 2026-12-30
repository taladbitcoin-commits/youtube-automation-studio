#!/usr/bin/env bash
set -euo pipefail

run_suite() {
  local NAME="$1"
  local BIN="$2"
  local PORT=5077
  local OUT="bench_results/${NAME}.log"
  local MEM="bench_results/${NAME}_mem.txt"

  echo "========================================"
  echo "Testing: ${NAME} (${BIN})"
  echo "========================================"

  if [[ ! -x "${BIN}" ]]; then
    echo "SKIP: ${BIN} not found or not executable"
    return
  fi

  local BIN_SIZE
  BIN_SIZE=$(stat -c%s "${BIN}")
  echo "Binary size: $((BIN_SIZE / 1024)) KiB"

  rm -f studio_data/studio.sqlite3*

  /usr/bin/time -v -o "${MEM}" env STUDIO_PORT="${PORT}" STUDIO_DATA="studio_data" "${BIN}" > "${OUT}" 2>&1 &
  local PID=$!
  sleep 1

  local T0 T1
  T0=$(date +%s%3N)
  curl -sf -X POST "http://127.0.0.1:${PORT}/api/projects" \
    -H "X-Studio: 1" -H "Content-Type: application/json" \
    -d '{"id":"bench_001","topic":"รีวิวไอที","title":"Benchmark","description":"V1-V2","channel_id":"UC_BENCH"}' > /dev/null

  curl -sf -X POST "http://127.0.0.1:${PORT}/api/budget" \
    -H "X-Studio: 1" -H "Content-Type: application/json" \
    -d '{"daily_limit_thb":100}' > /dev/null

  curl -s -o /tmp/r1.json -w "%{http_code}" -X POST "http://127.0.0.1:${PORT}/api/queue" \
    -H "X-Studio: 1" -H "Content-Type: application/json" \
    -d '{"project_id":"bench_001","channel":"youtube","account_id":"acc_1","caption":"YT","estimated_thb":60}' > /tmp/c1.txt &
  local P1=$!

  curl -s -o /tmp/r2.json -w "%{http_code}" -X POST "http://127.0.0.1:${PORT}/api/queue" \
    -H "X-Studio: 1" -H "Content-Type: application/json" \
    -d '{"project_id":"bench_001","channel":"facebook","account_id":"acc_1","caption":"FB","estimated_thb":60}' > /tmp/c2.txt &
  local P2=$!

  wait "${P1}" "${P2}"
  T1=$(date +%s%3N)

  local DUP_CODE
  DUP_CODE=$(curl -s -o /dev/null -w "%{http_code}" -X POST "http://127.0.0.1:${PORT}/api/queue" \
    -H "X-Studio: 1" -H "Content-Type: application/json" \
    -d '{"project_id":"bench_001","channel":"youtube","account_id":"acc_1","caption":"DUP","estimated_thb":10}')

  echo "Parallel 60+60 THB HTTP codes: $(cat /tmp/c1.txt), $(cat /tmp/c2.txt) (expect one 201 and one 409)"
  echo "Duplicate check HTTP code    : ${DUP_CODE} (expect 409)"
  echo "API sequence elapsed         : $((T1 - T0)) ms"

  kill -TERM "${PID}" 2>/dev/null || true
  wait "${PID}" 2>/dev/null || true

  grep "Maximum resident set size" "${MEM}" || true
}

run_suite "go_v2"    "./youtube-automation-go-v2/youtube-automation-studio-linux"
run_suite "rust_v2"  "./youtube-automation-rust-v2/target/release/youtube-automation-studio"
run_suite "blood_v2" "./youtube-automation-blood-v2/target/release/youtube-automation-blood-v2"

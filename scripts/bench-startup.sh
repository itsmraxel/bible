#!/usr/bin/env bash
# Measures GPUI startup (process launch → window ready → background init → first painted frame)
# and scrolling frame times.
#
#   scripts/bench-startup.sh          # 10 launches + one 900-frame scroll run
#   RUNS=20 scripts/bench-startup.sh
#
# On Linux without a display it starts Xvfb; on macOS it opens real Metal windows.
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
BIN="${BIN:-$ROOT/target/release/hephzibah-bible}"
RUNS="${RUNS:-10}"
[[ -x "$BIN" ]] || (cd "$ROOT" && cargo build --release -p hephzibah-bible)
if [[ "$(uname -s)" == "Linux" ]]; then
  export DISPLAY="${DISPLAY:-:98}"
  if ! xdpyinfo >/dev/null 2>&1; then
    Xvfb "$DISPLAY" -screen 0 1600x1000x24 >/dev/null 2>&1 &
    XVFB_PID=$!
    trap 'kill $XVFB_PID 2>/dev/null || true' EXIT
    sleep 1
  fi
fi
HOME_DIR="$(mktemp -d)"
# One warm-up launch creates the database (first run only) and warms the OS file cache.
BIBLE_RS_HOME="$HOME_DIR" BIBLE_RS_STARTUP_PROBE=1 "$BIN" >/dev/null 2>&1 || true

now_ms() { python3 -c 'import time; print(time.time()*1000)'; }
win_ready=() init_ms=() built=() presented=() external=()
for _ in $(seq 1 "$RUNS"); do
  start=$(now_ms)
  line=$(BIBLE_RS_HOME="$HOME_DIR" BIBLE_RS_STARTUP_PROBE=1 "$BIN" 2>/dev/null | tail -1)
  w=$(python3 -c 'import json,sys; print(json.loads(sys.argv[1])["window_ready_ms"])' "$line")
  i=$(python3 -c 'import json,sys; print(json.loads(sys.argv[1])["init_ms"])' "$line")
  b=$(python3 -c 'import json,sys; print(json.loads(sys.argv[1])["first_frame_built_ms"])' "$line")
  p=$(python3 -c 'import json,sys; print(json.loads(sys.argv[1])["first_frame_presented_ms"])' "$line")
  e=$(python3 -c 'import json,sys; print(json.loads(sys.argv[1])["epoch_ms"] - float(sys.argv[2]))' "$line" "$start")
  win_ready+=("$w") init_ms+=("$i") built+=("$b") presented+=("$p") external+=("$e")
done
python3 - "${win_ready[*]}" "${init_ms[*]}" "${built[*]}" "${presented[*]}" "${external[*]}" <<'PY'
import statistics, sys
names = [
    "hephzibah-bible (GPUI): window ready",
    "hephzibah-bible (GPUI): background init applied",
    "hephzibah-bible (GPUI): first frame built",
    "hephzibah-bible (GPUI): first frame presented",
    "hephzibah-bible (GPUI): launch → presented (wall)",
]
for name, arg in zip(names, sys.argv[1:]):
    v = sorted(float(x) for x in arg.split())
    print(f"{name:<52} median {statistics.median(v):7.1f} ms   min {v[0]:7.1f}   max {v[-1]:7.1f}   (n={len(v)})")
PY
echo "scrolling (900 frames through consecutive chapters):"
BIBLE_RS_HOME="$HOME_DIR" BIBLE_RS_SCROLL_PROBE=1 "$BIN" 2>/dev/null | tail -1
rm -rf "$HOME_DIR"

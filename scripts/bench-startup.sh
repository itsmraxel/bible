#!/usr/bin/env bash
# Measures GPUI startup (process launch → window ready → background init → next frame callback)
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
WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"; if [[ -n "${XVFB_PID:-}" ]]; then kill "$XVFB_PID" 2>/dev/null || true; fi' EXIT
HOME_DIR="$WORK/profile"
if [[ "${PROFILE:-fresh}" == populated ]]; then
  (cd "$ROOT" && cargo run --quiet --locked -p bible-core --example seed_profile -- "$HOME_DIR")
fi
# One warm-up launch creates the database (first run only) and warms the OS file cache.
probe() {
  BIBLE_RS_HOME="$HOME_DIR" python3 - "$BIN" "$1" "$2" <<'PYTHON'
import json, os, resource, subprocess, sys
binary, name, count = sys.argv[1:]
env = dict(os.environ, **{f"BIBLE_RS_{name}_PROBE": count})
# Long runs must start at Genesis to distinguish a complete traversal from a stalled list.
if name == "SCROLL" and int(count) > 900:
    import sqlite3
    with sqlite3.connect(os.path.join(env["BIBLE_RS_HOME"], "study.sqlite")) as db:
        row = db.execute("SELECT value FROM settings WHERE key='app'").fetchone()
        settings = json.loads(row[0]) if row else {}
        settings.update(chapter=0, verse=1)
        db.execute("INSERT OR REPLACE INTO settings(key, value) VALUES('app', ?)", (json.dumps(settings),))
    db.close()
out = subprocess.run([binary], env=env, stdout=subprocess.PIPE, text=True, check=True, timeout=max(90, int(count) / 30) if name == "SCROLL" else 90)
report = json.loads(out.stdout.strip().splitlines()[-1])
rss = resource.getrusage(resource.RUSAGE_CHILDREN).ru_maxrss
report["peak_rss_mib"] = round(rss / (1024**2 if sys.platform == "darwin" else 1024), 1)
if name == "SCROLL":
    assert report["frames"] == int(count) or (report.get("reached_end") and report["chapters_crossed"] == 1189), report
    assert report["frame_interval_ms"]["p95"] > 0, report
    if int(count) >= 900:
        assert report["chapters_crossed"] > 2, report
print(json.dumps(report))
PYTHON
}
probe STARTUP 1 >/dev/null

now_ms() { python3 -c 'import time; print(time.time()*1000)'; }
work_ms=() win_ready=() init_ms=() built=() presented=() external=()
for _ in $(seq 1 "$RUNS"); do
  start=$(now_ms)
  line=$(probe STARTUP 1)
  work_ms+=("$(python3 -c 'import json,sys; print(json.loads(sys.argv[1])["init_work_ms"])' "$line")")
  w=$(python3 -c 'import json,sys; print(json.loads(sys.argv[1])["window_ready_ms"])' "$line")
  i=$(python3 -c 'import json,sys; print(json.loads(sys.argv[1])["init_ms"])' "$line")
  b=$(python3 -c 'import json,sys; print(json.loads(sys.argv[1])["first_frame_built_ms"])' "$line")
  p=$(python3 -c 'import json,sys; print(json.loads(sys.argv[1])["next_frame_callback_ms"])' "$line")
  e=$(python3 -c 'import json,sys; print(json.loads(sys.argv[1])["epoch_ms"] - float(sys.argv[2]))' "$line" "$start")
  win_ready+=("$w") init_ms+=("$i") built+=("$b") presented+=("$p") external+=("$e")
done
python3 - "${work_ms[*]}" "${win_ready[*]}" "${init_ms[*]}" "${built[*]}" "${presented[*]}" "${external[*]}" <<'PY'
import statistics, sys
names = [
    "hephzibah-bible (GPUI): backend initialization work",
    "hephzibah-bible (GPUI): window ready",
    "hephzibah-bible (GPUI): background init applied",
    "hephzibah-bible (GPUI): first frame built",
    "hephzibah-bible (GPUI): next frame callback",
    "hephzibah-bible (GPUI): launch → callback (wall)",
]
for name, arg in zip(names, sys.argv[1:]):
    v = sorted(float(x) for x in arg.split())
    print(f"{name:<52} median {statistics.median(v):7.1f} ms   min {v[0]:7.1f}   max {v[-1]:7.1f}   (n={len(v)})")
PY
echo "scrolling through consecutive chapters"
probe SCROLL "${FRAMES:-900}"

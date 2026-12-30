#!/usr/bin/env bash
# kore 0.8.4 P0 baseline measurement harness.
#
# Reproducible, isolated, bounded benchmark for an existing kore binary:
#   - CLI startup latency (`kore version --json`)
#   - local UDS RPC latency (`kore ls --json`)
#   - daemon VmRSS across terminal creation / close
#   - object-model mutation latency proxy (sessions/windows/blocks)
#   - 15-terminal immortal-shim restart soak (SIGTERM daemon + restart)
#   - daemon /metrics deltas (EventBus publish, outbox drops, ModelStore flushes)
#     when the target binary serves GET /metrics?format=json (0.8.7+)
#
# Isolation contract:
#   - All state lives under a fresh mktemp root (0700), with unique HOME,
#     KORE_RUNTIME_DIR, XDG_* dirs and TMPDIR.
#   - KORE_SERVER/KORE_TOKEN/KORE_BLOCK/KORE_HOST/KORE_CLIENT are cleared and
#     KORE_ALLOW_ROOT=1 is set. The daemon listens on a private UDS only.
#   - The cleanup trap terminates only the daemon PID this script spawned plus
#     processes whose cmdline/environ/cwd reference this run's unique temp root.
#     It never scans for or signals existing kore daemons or /tmp/kore-0.
#   - The temp root (and its daemon token file) is removed on exit unless
#     KORE_BENCH_KEEP_TMP=1 is set.
#
# Usage:
#   v2/scripts/bench-baseline.sh [--binary PATH] [--out FILE]
#                                [--latency-runs N] [--mutation-blocks N]
#                                [--soak-blocks N]
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
V2_DIR="$(cd "$SCRIPT_DIR/.." && pwd)"
REPO_ROOT="$(cd "$V2_DIR/.." && pwd)"

BIN=""
OUT=""
LATENCY_RUNS=20
MUTATION_BLOCKS=20
WINDOW_CREATES=5
SOAK_BLOCKS=15

usage() {
  cat <<'EOF'
Usage: bench-baseline.sh [OPTIONS]

Options:
  --binary PATH         kore binary to measure. Default:
                        v2/target/release/kore, then
                        v2/target/x86_64-unknown-linux-musl/release/kore.
  --out FILE            Output JSON path. Default:
                        v2/docs/baselines/baseline-<kore_version>.json.
  --latency-runs N      Samples for version/ls latency (default: 20).
  --mutation-blocks N   Terminal blocks for mutation latency proxy (default: 20).
  --soak-blocks N       Terminal blocks for restart soak (default: 15).
  -h, --help            Show this help.

Environment:
  KORE_BENCH_KEEP_TMP=1 Keep the isolated temp root for debugging (contains the
                        isolated daemon token file; do not share it).
EOF
}

while [[ $# -gt 0 ]]; do
  case "$1" in
    --binary)
      [[ $# -ge 2 ]] || { echo "kore-bench: --binary requires a value" >&2; exit 2; }
      BIN="$2"; shift 2 ;;
    --binary=*)
      BIN="${1#*=}"; shift ;;
    --out)
      [[ $# -ge 2 ]] || { echo "kore-bench: --out requires a value" >&2; exit 2; }
      OUT="$2"; shift 2 ;;
    --out=*)
      OUT="${1#*=}"; shift ;;
    --latency-runs)
      [[ $# -ge 2 ]] || { echo "kore-bench: --latency-runs requires a value" >&2; exit 2; }
      LATENCY_RUNS="$2"; shift 2 ;;
    --mutation-blocks)
      [[ $# -ge 2 ]] || { echo "kore-bench: --mutation-blocks requires a value" >&2; exit 2; }
      MUTATION_BLOCKS="$2"; shift 2 ;;
    --soak-blocks)
      [[ $# -ge 2 ]] || { echo "kore-bench: --soak-blocks requires a value" >&2; exit 2; }
      SOAK_BLOCKS="$2"; shift 2 ;;
    -h|--help)
      usage; exit 0 ;;
    *)
      echo "kore-bench: unknown argument: $1" >&2
      usage >&2
      exit 2 ;;
  esac
done

for n in "$LATENCY_RUNS" "$MUTATION_BLOCKS" "$WINDOW_CREATES" "$SOAK_BLOCKS"; do
  if ! [[ "$n" =~ ^[0-9]+$ ]] || (( n < 1 )); then
    echo "kore-bench: counts must be positive integers (got '$n')" >&2
    exit 2
  fi
done

if [[ -z "$BIN" ]]; then
  if [[ -x "$V2_DIR/target/release/kore" ]]; then
    BIN="$V2_DIR/target/release/kore"
  elif [[ -x "$V2_DIR/target/x86_64-unknown-linux-musl/release/kore" ]]; then
    BIN="$V2_DIR/target/x86_64-unknown-linux-musl/release/kore"
  else
    echo "kore-bench: no kore binary found; pass --binary PATH" >&2
    exit 1
  fi
fi
if [[ "$BIN" != /* ]]; then
  BIN="$(cd "$(dirname "$BIN")" && pwd)/$(basename "$BIN")"
fi
if [[ ! -x "$BIN" ]]; then
  echo "kore-bench: binary is not executable: $BIN" >&2
  exit 1
fi

# --- Isolated environment ---------------------------------------------------

ROOT="$(mktemp -d "${TMPDIR:-/tmp}/kore-bench.XXXXXXXX")"
chmod 700 "$ROOT"
ISOLATED_HOME="$ROOT/home"
ISOLATED_RUNTIME="$ROOT/runtime"
ISOLATED_XDG="$ROOT/xdg"
ISOLATED_CONFIG="$ROOT/config"
ISOLATED_STATE="$ROOT/state"
ISOLATED_DATA="$ROOT/data"
ISOLATED_TMP="$ROOT/tmp"
RESULTS_DIR="$ROOT/results"
METRICS_DIR="$RESULTS_DIR/metrics"

mkdir -p "$ISOLATED_HOME" "$ISOLATED_RUNTIME" "$ISOLATED_XDG" "$ISOLATED_CONFIG" \
         "$ISOLATED_STATE" "$ISOLATED_DATA" "$ISOLATED_TMP" "$RESULTS_DIR"
chmod 700 "$ISOLATED_HOME" "$ISOLATED_RUNTIME" "$ISOLATED_XDG" "$ISOLATED_CONFIG" \
          "$ISOLATED_STATE" "$ISOLATED_DATA" "$ISOLATED_TMP" "$RESULTS_DIR"

export HOME="$ISOLATED_HOME"
export KORE_RUNTIME_DIR="$ISOLATED_RUNTIME"
export XDG_RUNTIME_DIR="$ISOLATED_XDG"
export XDG_CONFIG_HOME="$ISOLATED_CONFIG"
export XDG_STATE_HOME="$ISOLATED_STATE"
export XDG_DATA_HOME="$ISOLATED_DATA"
export TMPDIR="$ISOLATED_TMP"
export KORE_ALLOW_ROOT=1
unset KORE_SERVER KORE_TOKEN KORE_BLOCK KORE_HOST KORE_CLIENT KORE_TLS_FP \
      KORE_HOST_ID KORE_LABEL KORE_RELAY_URL KORE_RELAY_TOKEN KORE_JOIN_URL \
      KORE_BIND KORE_ALLOW_PLAINTEXT 2>/dev/null || true

DAEMON_PID=""
DAEMON_READY_TS=""

collect_target_pids() {
  local p pid cmd cwd
  for p in /proc/[0-9]*; do
    pid="${p#/proc/}"
    [[ "$pid" =~ ^[0-9]+$ ]] || continue
    if [[ "$pid" == "$$" || "$pid" == "$PPID" ]]; then
      continue
    fi
    if [[ ! -r "$p/cmdline" ]]; then
      continue
    fi
    cmd="$(tr '\0' ' ' < "$p/cmdline" 2>/dev/null || true)"
    if [[ "$cmd" == *"$ROOT"* ]]; then
      printf '%s\n' "$pid"
      continue
    fi
    if [[ -r "$p/environ" ]] && tr '\0' '\n' < "$p/environ" 2>/dev/null | grep -qF -- "$ROOT"; then
      printf '%s\n' "$pid"
      continue
    fi
    cwd="$(readlink "$p/cwd" 2>/dev/null || true)"
    if [[ -n "$cwd" && ( "$cwd" == "$ROOT" || "$cwd" == "$ROOT/"* ) ]]; then
      printf '%s\n' "$pid"
    fi
  done
}

kill_target_pids() {
  local pids=()
  mapfile -t pids < <(collect_target_pids)
  if (( ${#pids[@]} > 0 )); then
    kill -TERM "${pids[@]}" 2>/dev/null || true
    sleep 0.2
    pids=()
    mapfile -t pids < <(collect_target_pids)
    if (( ${#pids[@]} > 0 )); then
      kill -KILL "${pids[@]}" 2>/dev/null || true
    fi
  fi
}

cleanup() {
  local rc=$?
  trap - EXIT INT TERM
  set +e
  if [[ -n "${DAEMON_PID:-}" ]] && kill -0 "$DAEMON_PID" 2>/dev/null; then
    kill -TERM "$DAEMON_PID" 2>/dev/null
    for _ in $(seq 1 60); do
      kill -0 "$DAEMON_PID" 2>/dev/null || break
      sleep 0.05
    done
    kill -KILL "$DAEMON_PID" 2>/dev/null
  fi
  kill_target_pids
  if [[ "${KORE_BENCH_KEEP_TMP:-0}" == "1" ]]; then
    echo "kore-bench: kept temp root $ROOT (KORE_BENCH_KEEP_TMP=1)" >&2
  else
    rm -rf "$ROOT"
  fi
  exit "$rc"
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

# --- Helpers ----------------------------------------------------------------

TIMINGS_TSV="$RESULTS_DIR/timings.tsv"
SCALARS_TSV="$RESULTS_DIR/scalars.tsv"
FAILURES_TXT="$RESULTS_DIR/failures.txt"
PHASES_TXT="$RESULTS_DIR/phases.txt"
: > "$TIMINGS_TSV"
: > "$SCALARS_TSV"
: > "$FAILURES_TXT"
: > "$PHASES_TXT"

scalar() { printf '%s\t%s\n' "$1" "$2" >> "$SCALARS_TSV"; }
record_timing() { printf '%s\t%s\t%s\n' "$1" "$2" "$3" >> "$TIMINGS_TSV"; }
add_failure() {
  printf '%s\n' "$1" >> "$FAILURES_TXT"
  echo "kore-bench: FAIL: $1" >&2
}
add_phase() { printf '%s\n' "$1" >> "$PHASES_TXT"; }
fatal() { echo "kore-bench: ERROR: $*" >&2; exit 1; }

if [[ -n "${EPOCHREALTIME:-}" ]]; then
  get_ts() { NOW_TS="$EPOCHREALTIME"; }
else
  get_ts() { NOW_TS="$(date +%s.%N)"; }
fi

# Always talk to the isolated daemon only; never autostart a hidden daemon.
kc() { "$BIN" --autostart=false "$@"; }

LAST_START=""
LAST_END=""
LAST_RC=0
LAST_OUT=""
timed_cmd() {
  get_ts
  LAST_START="$NOW_TS"
  set +e
  LAST_OUT="$("$@" 2>"$RESULTS_DIR/last_cmd.err")"
  LAST_RC=$?
  set -e
  get_ts
  LAST_END="$NOW_TS"
}

pick_session_id() {
  python3 -c 'import json,sys; print(json.loads(sys.argv[1])["session_id"])' "$1"
}
pick_initial_block() {
  python3 -c 'import json,sys; d=json.loads(sys.argv[1]); w=d.get("initial_windows") or []; print((w[0].get("block_ids") or [""])[0] if w else "")' "$1"
}
pick_window_block() {
  python3 -c 'import json,sys; d=json.loads(sys.argv[1]); b=d.get("block_ids") or [""]; print(b[0])' "$1"
}
pick_block_id() {
  python3 -c 'import json,sys; d=json.loads(sys.argv[1]); print(d.get("block_id") or (d.get("block") or {}).get("block_id") or "")' "$1"
}

daemon_rss_kb() {
  local pid="${1:-$DAEMON_PID}"
  if [[ -r "/proc/$pid/status" ]]; then
    awk '/^VmRSS:/ {print $2; found=1} END {if (!found) exit 1}' "/proc/$pid/status" || echo "__NULL__"
  else
    echo "__NULL__"
  fi
}

file_exists_bool() {
  if [[ -f "$1" ]]; then echo true; else echo false; fi
}

file_size_or_null() {
  if [[ -f "$1" ]]; then
    stat -c %s "$1" 2>/dev/null || echo "__NULL__"
  else
    echo "__NULL__"
  fi
}

# Snapshot GET /metrics?format=json from the isolated daemon via the CLI's
# local-UDS client (no token is read, passed on a command line, or printed).
# Returns non-zero when the endpoint is absent (pre-0.8.7 binaries) or the
# response is not the expected metrics JSON object.
validate_metrics_json() {
  python3 - "$1" <<'PY'
import json
import sys

try:
    with open(sys.argv[1], encoding="utf-8") as fh:
        data = json.load(fh)
except Exception:
    sys.exit(1)
if not isinstance(data, dict):
    sys.exit(1)
for key in ("counters", "histograms", "gauges", "info"):
    if not isinstance(data.get(key), dict):
        sys.exit(1)
PY
}

snapshot_metrics() {
  local label="$1" dest="$METRICS_DIR/$1.json" err="$METRICS_DIR/$1.err"
  mkdir -p "$METRICS_DIR"
  if kc api raw GET "/metrics?format=json" >"$dest" 2>"$err" \
     && validate_metrics_json "$dest"; then
    return 0
  fi
  rm -f "$dest"
  return 1
}

start_daemon() {
  "$BIN" daemon --runtime-dir "$KORE_RUNTIME_DIR" --allow-root >>"$ROOT/daemon.log" 2>&1 &
  DAEMON_PID=$!
  local i
  for i in $(seq 1 300); do
    if [[ -S "$KORE_RUNTIME_DIR/daemon.sock" ]] && kc server status --json >/dev/null 2>&1; then
      get_ts
      DAEMON_READY_TS="$NOW_TS"
      return 0
    fi
    if ! kill -0 "$DAEMON_PID" 2>/dev/null; then
      echo "kore-bench: daemon exited during startup; log tail:" >&2
      tail -n 20 "$ROOT/daemon.log" >&2 || true
      return 1
    fi
    sleep 0.05
  done
  echo "kore-bench: timed out waiting for isolated daemon" >&2
  return 1
}

session_shim_pids() {
  local sid="$1"
  python3 - "$sid" <<'PY'
import os
import sys

sid = sys.argv[1].encode()
for name in os.listdir("/proc"):
    if not name.isdigit():
        continue
    try:
        with open(f"/proc/{name}/cmdline", "rb") as fh:
            raw = fh.read()
    except OSError:
        continue
    if b"kore-pty-shim" in raw and sid in raw:
        print(name)
PY
}

count_shims_for_session() {
  local -a pids=()
  mapfile -t pids < <(session_shim_pids "$1")
  printf '%s\n' "${#pids[@]}"
}

count_alive_pids() {
  local pid count=0
  for pid in "$@"; do
    if [[ "$pid" =~ ^[0-9]+$ ]] && kill -0 "$pid" 2>/dev/null; then
      count=$((count + 1))
    fi
  done
  printf '%s\n' "$count"
}

wait_shims_gone() {
  local sid="$1" max="$2" i count
  for i in $(seq 1 "$max"); do
    count="$(count_shims_for_session "$sid")"
    if [[ "$count" == "0" ]]; then
      return 0
    fi
    sleep 0.1
  done
  return 1
}

count_blocks_present() {
  local sid="$1" expected_file="$2" json
  json="$(kc block ls --session "$sid" --json 2>/dev/null)" || { echo 0; return 0; }
  python3 - "$json" "$expected_file" <<'PY'
import json, sys
data = json.loads(sys.argv[1])
have = {b.get("block_id") for b in data.get("blocks", [])}
want = [line.strip() for line in open(sys.argv[2], encoding="utf-8") if line.strip()]
print(sum(1 for w in want if w in have))
PY
}

write_latency_helper() {
  cat > "$RESULTS_DIR/latency.py" <<'PY'
import json
import os
import statistics
import subprocess
import sys
import time

out_path = sys.argv[1]
runs = int(sys.argv[2])
label = sys.argv[3]
cmd = sys.argv[4:]

samples = []
failures = 0
first_error = None

for _ in range(runs):
    t0 = time.perf_counter_ns()
    try:
        proc = subprocess.run(cmd, capture_output=True, text=True)
        elapsed_ms = (time.perf_counter_ns() - t0) / 1_000_000.0
    except OSError as exc:
        failures += 1
        first_error = first_error or f"spawn error: {exc}"
        continue
    if proc.returncode != 0:
        failures += 1
        detail = (proc.stderr or proc.stdout or "").strip().replace("\n", " ")
        for key in ("KORE_RUNTIME_DIR", "HOME"):
            val = os.environ.get(key, "")
            if val:
                detail = detail.replace(val, f"<{key.lower()}>")
        first_error = first_error or f"rc={proc.returncode}: {detail[:200]}"
        continue
    try:
        json.loads(proc.stdout)
    except Exception as exc:
        failures += 1
        first_error = first_error or f"invalid json output: {exc}"
        continue
    samples.append(round(elapsed_ms, 3))

ordered = sorted(samples)


def percentile(values, pct):
    if not values:
        return None
    rank = (pct / 100.0) * (len(values) - 1)
    lo = int(rank)
    hi = min(lo + 1, len(values) - 1)
    frac = rank - lo
    return values[lo] + (values[hi] - values[lo]) * frac


result = {
    "command": label,
    "runs": runs,
    "failures": failures,
    "samples_ms": samples,
    "median_ms": round(statistics.median(ordered), 3) if ordered else None,
    "p95_ms": round(percentile(ordered, 95), 3) if ordered else None,
    "min_ms": round(ordered[0], 3) if ordered else None,
    "max_ms": round(ordered[-1], 3) if ordered else None,
    "mean_ms": round(sum(ordered) / len(ordered), 3) if ordered else None,
    "p95_method": "linear interpolation between sorted samples",
}
if first_error is not None:
    result["first_error"] = first_error

with open(out_path, "w", encoding="utf-8") as fh:
    json.dump(result, fh, indent=2, sort_keys=True)
    fh.write("\n")
PY
}

# --- Meta snapshot ----------------------------------------------------------

get_ts
HOST_TS="$(date -u +%Y-%m-%dT%H:%M:%SZ)"
HOSTNAME_VAL="<redacted>"
UNAME_VAL="$(uname -srm 2>/dev/null || echo "__NULL__")"
CPU_COUNT="$(nproc 2>/dev/null || python3 -c 'import os; print(os.cpu_count() or 0)')"
RUSTC_VERSION=""
if command -v rustc >/dev/null 2>&1; then
  RUSTC_VERSION="$(cd "$V2_DIR" && rustc --version 2>/dev/null || true)"
fi
if [[ -z "$RUSTC_VERSION" ]]; then
  RUSTC_VERSION="__NULL__"
fi
BIN_SHA="$(sha256sum "$BIN" | awk '{print $1}')"
case "$BIN" in
  "$REPO_ROOT"/*) BIN_DISPLAY="${BIN#"$REPO_ROOT"/}" ;;
  *) BIN_DISPLAY="$BIN" ;;
esac

if ! VERSION_JSON="$("$BIN" version --json 2>"$RESULTS_DIR/version.err")"; then
  fatal "failed to run '$BIN version --json' (see version.err)"
fi
if ! KORE_VERSION="$(python3 - "$VERSION_JSON" "$RESULTS_DIR/version.json" <<'PY'
import json
import sys
data = json.loads(sys.argv[1])
with open(sys.argv[2], "w", encoding="utf-8") as fh:
    json.dump(data, fh, indent=2, sort_keys=True)
    fh.write("\n")
print(data.get("kore_version") or "")
PY
)"; then
  fatal "invalid version JSON from binary (empty output or malformed JSON)"
fi
if [[ -z "$KORE_VERSION" ]]; then
  fatal "binary did not report kore_version"
fi

if [[ -z "$OUT" ]]; then
  OUT="$V2_DIR/docs/baselines/baseline-${KORE_VERSION}.json"
else
  if [[ "$OUT" != /* ]]; then
    OUT="$(pwd)/$OUT"
  fi
fi
mkdir -p "$(dirname "$OUT")"

scalar host_timestamp_utc "$HOST_TS"
scalar hostname "$HOSTNAME_VAL"
scalar uname "$UNAME_VAL"
scalar cpu_count "$CPU_COUNT"
scalar rustc "$RUSTC_VERSION"
scalar binary_display_path "$BIN_DISPLAY"
scalar binary_sha256 "$BIN_SHA"
scalar kore_version "$KORE_VERSION"

write_latency_helper

# --- Start isolated daemon --------------------------------------------------

if ! start_daemon; then
  fatal "could not start isolated daemon"
fi
scalar rss_startup_kb "$(daemon_rss_kb)"

# --- metrics baseline snapshot ---------------------------------------------

METRICS_AVAILABLE=false
if snapshot_metrics start; then
  METRICS_AVAILABLE=true
else
  echo "kore-bench: GET /metrics?format=json unavailable on this binary; metric fields stay null" >&2
fi

# --- cli_local_latency ------------------------------------------------------

python3 "$RESULTS_DIR/latency.py" \
  "$RESULTS_DIR/cli_local_latency.json" "$LATENCY_RUNS" \
  "kore version --json" "$BIN" version --json
CLI_FAILS="$(python3 -c 'import json,sys; print(json.load(open(sys.argv[1]))["failures"])' "$RESULTS_DIR/cli_local_latency.json")"
if [[ "$CLI_FAILS" != "0" ]]; then
  add_failure "cli_local_latency: $CLI_FAILS/$LATENCY_RUNS run(s) failed"
fi
add_phase "cli_local_latency"

# --- rpc_latency ------------------------------------------------------------

python3 "$RESULTS_DIR/latency.py" \
  "$RESULTS_DIR/rpc_latency.json" "$LATENCY_RUNS" \
  "kore ls --json (isolated UDS daemon)" "$BIN" --autostart=false ls --json
RPC_FAILS="$(python3 -c 'import json,sys; print(json.load(open(sys.argv[1]))["failures"])' "$RESULTS_DIR/rpc_latency.json")"
if [[ "$RPC_FAILS" != "0" ]]; then
  add_failure "rpc_latency: $RPC_FAILS/$LATENCY_RUNS run(s) failed"
fi
add_phase "rpc_latency"

# --- modelstore_write (mutation latency proxy) ------------------------------

OM_PATH="$KORE_RUNTIME_DIR/object_model.json"

timed_cmd "$BIN" --autostart=false session new "bench-ms" --cwd "$ISOLATED_HOME" --json
record_timing session_create "$LAST_START" "$LAST_END"
if (( LAST_RC != 0 )); then
  fatal "session new failed (rc=$LAST_RC)"
fi
MS_SID="$(pick_session_id "$LAST_OUT")"
MS_INITIAL_BID="$(pick_initial_block "$LAST_OUT")"
MS_BIDS=()
MS_EXTRA_BIDS=()
if [[ -n "$MS_INITIAL_BID" ]]; then
  MS_EXTRA_BIDS+=("$MS_INITIAL_BID")
fi

for i in $(seq 1 "$WINDOW_CREATES"); do
  timed_cmd "$BIN" --autostart=false window new "ms-win-$i" --session "$MS_SID" --cwd "$ISOLATED_HOME" --json
  record_timing window_create "$LAST_START" "$LAST_END"
  if (( LAST_RC != 0 )); then
    fatal "window new failed (rc=$LAST_RC)"
  fi
  wbid="$(pick_window_block "$LAST_OUT")"
  if [[ -n "$wbid" ]]; then
    MS_EXTRA_BIDS+=("$wbid")
  fi
done

for i in $(seq -w 1 "$MUTATION_BLOCKS"); do
  timed_cmd "$BIN" --autostart=false block new terminal --session "$MS_SID" --label "ms-block-$i" --cwd "$ISOLATED_HOME" --json
  record_timing block_create "$LAST_START" "$LAST_END"
  if (( LAST_RC != 0 )); then
    fatal "block new failed (rc=$LAST_RC)"
  fi
  bid="$(pick_block_id "$LAST_OUT")"
  [[ -n "$bid" ]] || fatal "block new returned no block_id"
  MS_BIDS+=("$bid")
done

sleep 0.2
scalar rss_after_modelstore_blocks_kb "$(daemon_rss_kb)"
scalar om_exists_after_mutations "$(file_exists_bool "$OM_PATH")"
scalar om_size_after_mutations "$(file_size_or_null "$OM_PATH")"

for bid in "${MS_BIDS[@]}"; do
  timed_cmd "$BIN" --autostart=false block close --session "$MS_SID" "$bid"
  record_timing block_close "$LAST_START" "$LAST_END"
  if (( LAST_RC != 0 )); then
    fatal "block close failed (rc=$LAST_RC)"
  fi
done

if (( ${#MS_EXTRA_BIDS[@]} > 0 )); then
  if ! kc block close --session "$MS_SID" "${MS_EXTRA_BIDS[@]}" >/dev/null 2>"$RESULTS_DIR/last_cmd.err"; then
    add_failure "modelstore_write: closing session initial/window blocks failed"
  fi
fi

# Verify all modelstore blocks are gone from the session listing.
MS_ALL_BIDS="$RESULTS_DIR/ms_all_bids.txt"
: > "$MS_ALL_BIDS"
for bid in "${MS_BIDS[@]}" "${MS_EXTRA_BIDS[@]}"; do
  printf '%s\n' "$bid" >> "$MS_ALL_BIDS"
done
if ! wait_shims_gone "$MS_SID" 50; then
  add_failure "modelstore_write: one or more terminal shims still alive after closing blocks"
fi
MS_REMAINING="$(count_blocks_present "$MS_SID" "$MS_ALL_BIDS")"
if [[ "$MS_REMAINING" != "0" ]]; then
  add_failure "modelstore_write: blocks still listed after close ($MS_REMAINING remain)"
fi

sleep 0.3
scalar rss_after_modelstore_close_kb "$(daemon_rss_kb)"
scalar om_exists_after_close "$(file_exists_bool "$OM_PATH")"
scalar om_size_after_close "$(file_size_or_null "$OM_PATH")"
if [[ "$METRICS_AVAILABLE" == "true" ]] && ! snapshot_metrics after_modelstore; then
  add_failure "metrics: GET /metrics?format=json failed after modelstore_write"
fi
add_phase "modelstore_write"

# --- soak_15_shims ----------------------------------------------------------

timed_cmd "$BIN" --autostart=false session new "bench-soak" --cwd "$ISOLATED_HOME" --json
if (( LAST_RC != 0 )); then
  fatal "session new for soak failed (rc=$LAST_RC)"
fi
SOAK_SID="$(pick_session_id "$LAST_OUT")"
SOAK_INITIAL_BID="$(pick_initial_block "$LAST_OUT")"
if [[ -n "$SOAK_INITIAL_BID" ]]; then
  if ! kc block close --session "$SOAK_SID" "$SOAK_INITIAL_BID" >/dev/null 2>"$RESULTS_DIR/last_cmd.err"; then
    add_failure "soak: could not close session initial block before soak"
  fi
  wait_shims_gone "$SOAK_SID" 30 || add_failure "soak: initial block shim did not exit before soak"
fi

SOAK_BIDS=()
SOAK_MARKERS=()
declare -A SOAK_OK=()
SOAK_MARKERS_WRITTEN=0

send_marker() {
  local idx="$1" bid="$2" suffix cmd
  suffix="$(printf 'SOAK_%02d_OK' "$idx")"
  cmd="printf '%s%s\\n' 'BENCH_' '$suffix'"
  kc send -b "$bid" --enter "$cmd" >/dev/null 2>>"$RESULTS_DIR/last_cmd.err"
}

for i in $(seq 1 "$SOAK_BLOCKS"); do
  if ! BK_JSON="$(kc block new terminal --session "$SOAK_SID" --label "soak-$i" --cwd "$ISOLATED_HOME" --json 2>"$RESULTS_DIR/last_cmd.err")"; then
    fatal "soak block new failed for index $i"
  fi
  bid="$(pick_block_id "$BK_JSON")"
  [[ -n "$bid" ]] || fatal "soak block new returned no block_id for index $i"
  SOAK_BIDS+=("$bid")
  SOAK_MARKERS+=("$(printf 'BENCH_SOAK_%02d_OK' "$i")")
  if send_marker "$i" "$bid"; then
    SOAK_MARKERS_WRITTEN=$((SOAK_MARKERS_WRITTEN + 1))
  else
    add_failure "soak: kore send failed for block index $i"
  fi
done

SOAK_RESENT=0
SOAK_VERIFIED_COUNT="${#SOAK_OK[@]}"
for pass in $(seq 1 75); do
  SOAK_VERIFIED_COUNT=0
  for i in $(seq 1 "$SOAK_BLOCKS"); do
    if [[ -n "${SOAK_OK[$i]:-}" ]]; then
      SOAK_VERIFIED_COUNT=$((SOAK_VERIFIED_COUNT + 1))
      continue
    fi
    bid="${SOAK_BIDS[$((i - 1))]}"
    marker="${SOAK_MARKERS[$((i - 1))]}"
    cap="$(kc capture -b "$bid" --format text --trim 2>/dev/null || true)"
    if grep -Fq "$marker" <<< "$cap"; then
      SOAK_OK[$i]=1
      SOAK_VERIFIED_COUNT=$((SOAK_VERIFIED_COUNT + 1))
    fi
  done
  if [[ "$SOAK_VERIFIED_COUNT" == "$SOAK_BLOCKS" ]]; then
    break
  fi
  if (( pass == 25 && SOAK_RESENT == 0 )); then
    SOAK_RESENT=1
    for i in $(seq 1 "$SOAK_BLOCKS"); do
      if [[ -z "${SOAK_OK[$i]:-}" ]]; then
        send_marker "$i" "${SOAK_BIDS[$((i - 1))]}" || true
      fi
    done
  fi
  sleep 0.2
done

# Let shells settle back at their prompts before snapshotting the screen bytes.
sleep 0.3

SOAK_MARKERS_BEFORE=0
SOAK_BYTES_BEFORE_TOTAL=0
for i in $(seq 1 "$SOAK_BLOCKS"); do
  bid="${SOAK_BIDS[$((i - 1))]}"
  marker="${SOAK_MARKERS[$((i - 1))]}"
  pre_file="$RESULTS_DIR/pre_$i.txt"
  if ! kc capture -b "$bid" --format text --trim >"$pre_file" 2>/dev/null; then
    add_failure "soak: capture before restart failed for block index $i"
    : > "$pre_file"
  fi
  if grep -Fq "$marker" "$pre_file"; then
    SOAK_MARKERS_BEFORE=$((SOAK_MARKERS_BEFORE + 1))
  fi
  SOAK_BYTES_BEFORE_TOTAL=$((SOAK_BYTES_BEFORE_TOTAL + $(wc -c < "$pre_file")))
done

SOAK_EXPECTED="$RESULTS_DIR/soak_expected.txt"
: > "$SOAK_EXPECTED"
for bid in "${SOAK_BIDS[@]}"; do
  printf '%s\n' "$bid" >> "$SOAK_EXPECTED"
done
SOAK_BLOCKS_BEFORE="$(count_blocks_present "$SOAK_SID" "$SOAK_EXPECTED")"

sleep 0.2
scalar rss_after_15_terminals_kb "$(daemon_rss_kb)"
scalar soak_blocks_created "${#SOAK_BIDS[@]}"
scalar soak_markers_written "$SOAK_MARKERS_WRITTEN"
scalar soak_markers_verified_before "$SOAK_MARKERS_BEFORE"
scalar soak_blocks_existing_before "$SOAK_BLOCKS_BEFORE"
scalar soak_markers_resent "$(if [[ "$SOAK_RESENT" == "1" ]]; then echo true; else echo false; fi)"

SOAK_SHIM_PIDS=()
mapfile -t SOAK_SHIM_PIDS < <(session_shim_pids "$SOAK_SID")
scalar soak_shims_before_restart "${#SOAK_SHIM_PIDS[@]}"

# Process-wide counters reset when the daemon restarts below, so the full
# initial-daemon metrics window ends here.
if [[ "$METRICS_AVAILABLE" == "true" ]] && ! snapshot_metrics before_restart; then
  add_failure "metrics: GET /metrics?format=json failed before restart"
fi

# --- soak restart: SIGTERM daemon, restart with same runtime dir -------------

get_ts
RESTART_T0="$NOW_TS"
kill -TERM "$DAEMON_PID" 2>/dev/null || fatal "failed to SIGTERM isolated daemon"
for _ in $(seq 1 100); do
  kill -0 "$DAEMON_PID" 2>/dev/null || break
  sleep 0.05
done
RESTART_EXIT_USED_KILL=false
if kill -0 "$DAEMON_PID" 2>/dev/null; then
  kill -KILL "$DAEMON_PID" 2>/dev/null || true
  RESTART_EXIT_USED_KILL=true
  add_failure "soak: daemon did not exit within 5s of SIGTERM (SIGKILL used)"
fi
get_ts
RESTART_EXIT_TS="$NOW_TS"
record_timing restart_sigterm_exit "$RESTART_T0" "$RESTART_EXIT_TS"
if (( ${#SOAK_SHIM_PIDS[@]} > 0 )); then
  scalar soak_shims_after_sigterm "$(count_alive_pids "${SOAK_SHIM_PIDS[@]}")"
else
  scalar soak_shims_after_sigterm 0
fi
scalar soak_restart_exit_used_kill "$RESTART_EXIT_USED_KILL"

DAEMON_READY_TS=""
if ! start_daemon; then
  add_failure "soak: failed to restart isolated daemon"
fi
RESTART_SOCKET_TS="$DAEMON_READY_TS"
if [[ -n "$RESTART_SOCKET_TS" ]]; then
  record_timing restart_socket_ready "$RESTART_T0" "$RESTART_SOCKET_TS"
fi

SOAK_BLOCKS_AFTER=0
for _ in $(seq 1 100); do
  SOAK_BLOCKS_AFTER="$(count_blocks_present "$SOAK_SID" "$SOAK_EXPECTED")"
  if [[ "$SOAK_BLOCKS_AFTER" == "$SOAK_BLOCKS" ]]; then
    break
  fi
  sleep 0.05
done
get_ts
RESTART_READY_TS="$NOW_TS"
record_timing restart_total "$RESTART_T0" "$RESTART_READY_TS"
if (( ${#SOAK_SHIM_PIDS[@]} > 0 )); then
  scalar soak_shims_after_restart "$(count_alive_pids "${SOAK_SHIM_PIDS[@]}")"
else
  scalar soak_shims_after_restart 0
fi

SOAK_MARKERS_AFTER=0
SOAK_BYTES_AFTER_TOTAL=0
SOAK_BYTES_INTACT=true
for i in $(seq 1 "$SOAK_BLOCKS"); do
  bid="${SOAK_BIDS[$((i - 1))]}"
  marker="${SOAK_MARKERS[$((i - 1))]}"
  pre_file="$RESULTS_DIR/pre_$i.txt"
  post_file="$RESULTS_DIR/post_$i.txt"
  for _ in $(seq 1 30); do
    if kc capture -b "$bid" --format text --trim >"$post_file" 2>/dev/null && grep -Fq "$marker" "$post_file"; then
      break
    fi
    sleep 0.1
  done
  if [[ -f "$post_file" ]]; then
    SOAK_BYTES_AFTER_TOTAL=$((SOAK_BYTES_AFTER_TOTAL + $(wc -c < "$post_file")))
  else
    : > "$post_file"
    SOAK_BYTES_INTACT=false
  fi
  if grep -Fq "$marker" "$post_file"; then
    SOAK_MARKERS_AFTER=$((SOAK_MARKERS_AFTER + 1))
  else
    SOAK_BYTES_INTACT=false
  fi
  if ! cmp -s "$pre_file" "$post_file"; then
    SOAK_BYTES_INTACT=false
  fi
done

[[ "$SOAK_BLOCKS_AFTER" == "$SOAK_BLOCKS" ]] || add_failure "soak: blocks after restart $SOAK_BLOCKS_AFTER/$SOAK_BLOCKS"
[[ "$SOAK_MARKERS_BEFORE" == "$SOAK_BLOCKS" ]] || add_failure "soak: markers before restart $SOAK_MARKERS_BEFORE/$SOAK_BLOCKS"
[[ "$SOAK_MARKERS_AFTER" == "$SOAK_BLOCKS" ]] || add_failure "soak: markers after restart $SOAK_MARKERS_AFTER/$SOAK_BLOCKS"
[[ "$SOAK_BYTES_INTACT" == "true" ]] || add_failure "soak: captured screen bytes not intact after restart"

scalar soak_blocks_existing_after "$SOAK_BLOCKS_AFTER"
scalar soak_markers_verified_after "$SOAK_MARKERS_AFTER"
scalar soak_bytes_before_total "$SOAK_BYTES_BEFORE_TOTAL"
scalar soak_bytes_after_total "$SOAK_BYTES_AFTER_TOTAL"
scalar soak_bytes_intact "$SOAK_BYTES_INTACT"

# Close the 15 soak blocks and sample RSS after close.
if ! kc block close --session "$SOAK_SID" "${SOAK_BIDS[@]}" >/dev/null 2>"$RESULTS_DIR/last_cmd.err"; then
  add_failure "soak: closing terminal blocks failed"
fi
if ! wait_shims_gone "$SOAK_SID" 50; then
  add_failure "soak: one or more terminal shims still alive after closing blocks"
fi
SOAK_REMAINING="$(count_blocks_present "$SOAK_SID" "$SOAK_EXPECTED")"
if [[ "$SOAK_REMAINING" != "0" ]]; then
  add_failure "soak: blocks still listed after close ($SOAK_REMAINING remain)"
fi
sleep 0.3
scalar rss_after_15_terminals_closed_kb "$(daemon_rss_kb)"
add_phase "soak_15_shims"

# --- Assemble JSON ----------------------------------------------------------

python3 - "$RESULTS_DIR" "$OUT" <<'PY'
import json
import os
import statistics
import sys

results_dir, out_path = sys.argv[1], sys.argv[2]

with open(os.path.join(results_dir, "version.json"), encoding="utf-8") as fh:
    version_json = json.load(fh)

scalars = {}
with open(os.path.join(results_dir, "scalars.tsv"), encoding="utf-8") as fh:
    for line in fh:
        line = line.rstrip("\n")
        if not line:
            continue
        key, _, value = line.partition("\t")
        scalars[key] = value

groups = {}
with open(os.path.join(results_dir, "timings.tsv"), encoding="utf-8") as fh:
    for line in fh:
        parts = line.rstrip("\n").split("\t")
        if len(parts) != 3:
            continue
        name, start, end = parts
        try:
            duration_ms = (float(end) - float(start)) * 1000.0
        except ValueError:
            continue
        groups.setdefault(name, []).append(round(duration_ms, 3))


def get_str(key):
    value = scalars.get(key)
    if value is None or value == "__NULL__":
        return None
    return value


def get_num(key):
    value = get_str(key)
    if value is None:
        return None
    try:
        return int(value)
    except ValueError:
        try:
            return float(value)
        except ValueError:
            return None


def get_bool(key):
    value = get_str(key)
    if value == "true":
        return True
    if value == "false":
        return False
    return None


def percentile(values, pct):
    if not values:
        return None
    rank = (pct / 100.0) * (len(values) - 1)
    lo = int(rank)
    hi = min(lo + 1, len(values) - 1)
    frac = rank - lo
    return values[lo] + (values[hi] - values[lo]) * frac


def group_stats(values):
    ordered = sorted(values)
    if not ordered:
        return {
            "count": 0,
            "total_ms": 0.0,
            "median_ms": None,
            "p95_ms": None,
            "min_ms": None,
            "max_ms": None,
            "samples_ms": [],
        }
    return {
        "count": len(ordered),
        "total_ms": round(sum(ordered), 3),
        "median_ms": round(statistics.median(ordered), 3),
        "p95_ms": round(percentile(ordered, 95), 3),
        "min_ms": round(ordered[0], 3),
        "max_ms": round(ordered[-1], 3),
        "samples_ms": values,
    }


def single_timing_ms(name):
    values = groups.get(name) or []
    return round(values[-1], 3) if values else None


with open(os.path.join(results_dir, "cli_local_latency.json"), encoding="utf-8") as fh:
    cli_latency = json.load(fh)
with open(os.path.join(results_dir, "rpc_latency.json"), encoding="utf-8") as fh:
    rpc_latency = json.load(fh)
rpc_latency["transport"] = "unix"

with open(os.path.join(results_dir, "failures.txt"), encoding="utf-8") as fh:
    failures = [line.strip() for line in fh if line.strip()]
with open(os.path.join(results_dir, "phases.txt"), encoding="utf-8") as fh:
    phases = [line.strip() for line in fh if line.strip()]

# --- /metrics deltas (0.8.7+) -----------------------------------------------

METRICS_UNAVAILABLE_NOTE = (
    "no /metrics endpoint in 0.8.3; instrumentation tracked for 0.8.7"
)


def load_metrics_snapshot(label):
    path = os.path.join(results_dir, "metrics", label + ".json")
    try:
        with open(path, encoding="utf-8") as fh:
            data = json.load(fh)
    except Exception:
        return None
    if not isinstance(data, dict):
        return None
    if not isinstance(data.get("counters"), dict):
        return None
    if not isinstance(data.get("histograms"), dict):
        return None
    return data


def counter_value(snapshot, name):
    if snapshot is None:
        return None
    value = snapshot["counters"].get(name)
    if isinstance(value, bool) or not isinstance(value, (int, float)):
        return None
    return int(value)


def counter_delta(before, after, name):
    a = counter_value(before, name)
    b = counter_value(after, name)
    if a is None or b is None:
        return None
    return max(0, b - a)


def labeled_series(snapshot, name):
    if snapshot is None:
        return None
    spec = snapshot["counters"].get(name)
    if not isinstance(spec, dict):
        return None
    for label in ("reason", "kind"):
        series = spec.get(label)
        if isinstance(series, dict):
            return {
                str(key): int(value)
                for key, value in series.items()
                if isinstance(value, (int, float)) and not isinstance(value, bool)
            }
    return None


def labeled_delta(before, after, name, preseeded=()):
    a = labeled_series(before, name)
    b = labeled_series(after, name)
    if a is None or b is None:
        return None
    keys = sorted(set(a) | set(b) | set(preseeded))
    return {key: max(0, b.get(key, 0) - a.get(key, 0)) for key in keys}


def histogram_delta(before, after, name):
    if before is None or after is None:
        return None
    ha = before["histograms"].get(name)
    hb = after["histograms"].get(name)
    if not isinstance(ha, dict) or not isinstance(hb, dict):
        return None
    try:
        count = max(0, int(hb["count"]) - int(ha["count"]))
        sum_seconds = max(0.0, float(hb["sum"]) - float(ha["sum"]))
    except (KeyError, TypeError, ValueError):
        return None
    ba = ha.get("buckets")
    bb = hb.get("buckets")
    if not isinstance(ba, list) or not isinstance(bb, list) or len(ba) != len(bb):
        return None
    buckets = []
    for x, y in zip(ba, bb):
        if not isinstance(x, dict) or not isinstance(y, dict):
            return None
        try:
            le = float(x["le"])
            other_le = float(y.get("le", le))
            delta = max(0, int(y["count"]) - int(x["count"]))
        except (KeyError, TypeError, ValueError):
            return None
        if abs(other_le - le) > 1e-12:
            return None
        buckets.append({"le_seconds": le, "count": delta})
    for i in range(1, len(buckets)):
        if buckets[i]["count"] < buckets[i - 1]["count"]:
            buckets[i]["count"] = buckets[i - 1]["count"]
    return {"count": count, "sum_seconds": sum_seconds, "buckets": buckets}


def histogram_quantile_ms(hist, q):
    """Prometheus histogram_quantile-style estimate from cumulative buckets."""
    if hist is None or hist["count"] <= 0 or not hist["buckets"]:
        return None
    total = hist["count"]
    rank = q * total
    prev_bound = 0.0
    prev_count = 0
    for bucket in hist["buckets"]:
        cumulative = bucket["count"]
        if cumulative >= rank:
            in_bucket = cumulative - prev_count
            if in_bucket <= 0:
                return round(prev_bound * 1000.0, 4)
            frac = (rank - prev_count) / in_bucket
            value = prev_bound + (bucket["le_seconds"] - prev_bound) * frac
            return round(value * 1000.0, 4)
        prev_bound = bucket["le_seconds"]
        prev_count = cumulative
    # Rank lies in the implicit +Inf bucket: report the last finite bound.
    return round(prev_bound * 1000.0, 4)


def histogram_summary(hist):
    if hist is None:
        return None
    count = hist["count"]
    sum_seconds = hist["sum_seconds"]
    return {
        "count": count,
        "sum_seconds": round(sum_seconds, 9),
        "total_ms": round(sum_seconds * 1000.0, 3),
        "avg_ms": round(sum_seconds * 1000.0 / count, 4) if count > 0 else None,
        "histogram_quantile_estimate_ms": {
            "p50_ms": histogram_quantile_ms(hist, 0.50),
            "p95_ms": histogram_quantile_ms(hist, 0.95),
            "method": (
                "linear interpolation inside cumulative Prometheus histogram "
                "buckets (histogram_quantile style); approximate bucket bounds, "
                "not per-event percentiles"
            ),
        },
        "buckets": hist["buckets"],
    }


m_start = load_metrics_snapshot("start")
m_after_modelstore = load_metrics_snapshot("after_modelstore")
m_before_restart = load_metrics_snapshot("before_restart")
METRICS_WINDOW_UNAVAILABLE_NOTE = (
    METRICS_UNAVAILABLE_NOTE
    if m_start is None
    else "GET /metrics?format=json snapshot missing for this window; see failures"
)


def build_eventbus_publish(start, end):
    if start is None or end is None:
        return {
            "available": False,
            "count": None,
            "median_ms": None,
            "p95_ms": None,
            "notes": METRICS_WINDOW_UNAVAILABLE_NOTE,
        }
    count = counter_delta(start, end, "kore_eventbus_publish_total")
    recipients = counter_delta(start, end, "kore_eventbus_publish_recipients_total")
    hist = histogram_delta(start, end, "kore_eventbus_publish_duration_seconds")
    if count is None or hist is None:
        return {
            "available": False,
            "count": None,
            "median_ms": None,
            "p95_ms": None,
            "notes": METRICS_WINDOW_UNAVAILABLE_NOTE,
        }
    duration = histogram_summary(hist)
    return {
        "available": True,
        "count": count,
        "recipients_total": recipients,
        "total_ms": duration["total_ms"],
        "avg_ms": duration["avg_ms"],
        "median_ms": None,
        "p95_ms": None,
        "duration_histogram": duration,
        "notes": (
            "Measured from GET /metrics?format=json deltas: "
            "kore_eventbus_publish_total, kore_eventbus_publish_recipients_total, "
            "and kore_eventbus_publish_duration_seconds {count,sum,buckets} on the "
            "initial daemon (start snapshot -> snapshot immediately before SIGTERM "
            "restart). publish_batch counts as one publish operation whose "
            "recipients total sums deliveries across its events; recipients include "
            "internal client_* notifications emitted on overflow. median_ms and "
            "p95_ms stay null because per-event percentiles are not observable from "
            "a Prometheus histogram; see duration_histogram."
            "histogram_quantile_estimate_ms for clearly labeled bucket "
            "approximations."
        ),
    }


def build_outbox_drops(start, end):
    if start is None or end is None:
        return {
            "available": False,
            "drops": None,
            "notes": METRICS_WINDOW_UNAVAILABLE_NOTE,
        }
    outbox = labeled_delta(start, end, "kore_outbox_dropped_total", ("overflow", "evict"))
    eventbus = labeled_delta(
        start, end, "kore_eventbus_dropped_total",
        ("oversize", "backlog_overflow", "queue_overflow"),
    )
    longpoll = counter_delta(start, end, "kore_longpoll_overflow_total")
    if outbox is None or eventbus is None or longpoll is None:
        return {
            "available": False,
            "drops": None,
            "notes": METRICS_WINDOW_UNAVAILABLE_NOTE,
        }
    return {
        "available": True,
        "drops": {
            "kore_outbox_dropped_total": outbox,
            "kore_eventbus_dropped_total": eventbus,
            "kore_longpoll_overflow_total": longpoll,
        },
        "notes": (
            "Measured from GET /metrics?format=json deltas on the initial daemon "
            "(start snapshot -> snapshot immediately before SIGTERM restart). "
            "kore_outbox_dropped_total and kore_eventbus_dropped_total are keyed by "
            "their reason label; 'closed' can appear under kore_outbox_dropped_total "
            "when frames are rejected after a session closed. "
            "kore_longpoll_overflow_total counts HTTP long-poll queues that "
            "overflowed their byte budget. 0 means measured zero."
        ),
    }


def build_flush_stats(start, end):
    if start is None or end is None:
        return {
            "available": False,
            "flushes_by_kind": None,
            "flush_count": None,
            "flush_duration": None,
            "bytes_total": None,
            "revisions_total": None,
            "coalesced_total": None,
            "mutations_by_kind": None,
            "notes": METRICS_WINDOW_UNAVAILABLE_NOTE,
        }
    flushes = labeled_delta(
        start, end, "kore_modelstore_flushes_total", ("sync", "background", "shutdown")
    )
    mutations = labeled_delta(start, end, "kore_modelstore_mutations_total")
    hist = histogram_delta(start, end, "kore_modelstore_flush_duration_seconds")
    bytes_total = counter_delta(start, end, "kore_modelstore_flush_bytes_total")
    revisions_total = counter_delta(start, end, "kore_modelstore_flush_revisions_total")
    coalesced_total = counter_delta(start, end, "kore_modelstore_flush_coalesced_total")
    if (
        flushes is None
        or mutations is None
        or hist is None
        or bytes_total is None
        or revisions_total is None
        or coalesced_total is None
    ):
        return {
            "available": False,
            "flushes_by_kind": None,
            "flush_count": None,
            "flush_duration": None,
            "bytes_total": None,
            "revisions_total": None,
            "coalesced_total": None,
            "mutations_by_kind": None,
            "notes": METRICS_WINDOW_UNAVAILABLE_NOTE,
        }
    return {
        "available": True,
        "flushes_by_kind": flushes,
        "flush_count": sum(flushes.values()),
        "flush_duration": histogram_summary(hist),
        "bytes_total": bytes_total,
        "revisions_total": revisions_total,
        "coalesced_total": coalesced_total,
        "mutations_by_kind": mutations,
        "notes": (
            "Measured from GET /metrics?format=json deltas over the "
            "modelstore_write window (start snapshot -> snapshot after the phase). "
            "kore_modelstore_flushes_total{kind} covers sync, background, and "
            "shutdown; shutdown flushes are recorded during graceful process exit "
            "after this snapshot, so their delta is 0 here. "
            "kore_modelstore_flush_duration_seconds is an aggregate histogram across "
            "all flush kinds (not per kind). mutations_by_kind uses "
            "kore_modelstore_mutations_total{kind}: revision, sync_revision, "
            "unrevisioned, plus 'grouped' for background flush requests folded into "
            "an in-flight background flush."
        ),
    }


eventbus_publish = build_eventbus_publish(m_start, m_before_restart)
outbox_drops = build_outbox_drops(m_start, m_before_restart)
modelstore_flush_stats = build_flush_stats(m_start, m_after_modelstore)

meta = {
    "host_timestamp_utc": get_str("host_timestamp_utc"),
    "hostname": get_str("hostname"),
    "uname": get_str("uname"),
    "cpu_count": get_num("cpu_count"),
    "rustc": get_str("rustc"),
    "binary": {
        "path": get_str("binary_display_path"),
        "sha256": get_str("binary_sha256"),
        "version_json": version_json,
    },
    "kore_version": get_str("kore_version"),
    "commit": version_json.get("commit"),
    "isolation": {
        "transport": "unix",
        "runtime_dir": "<isolated mktemp dir>/runtime (removed on exit)",
        "home": "<isolated mktemp dir>/home (removed on exit)",
        "daemon_args": [
            "daemon",
            "--runtime-dir",
            "<isolated mktemp dir>/runtime",
            "--allow-root",
        ],
        "kore_allow_root": True,
        "cleared_env": [
            "KORE_SERVER",
            "KORE_TOKEN",
            "KORE_BLOCK",
            "KORE_HOST",
            "KORE_CLIENT",
            "KORE_TLS_FP",
        ],
    },
}

daemon_rss_kb = {
    "startup_kb": get_num("rss_startup_kb"),
    "after_modelstore_blocks_kb": get_num("rss_after_modelstore_blocks_kb"),
    "after_modelstore_close_kb": get_num("rss_after_modelstore_close_kb"),
    "after_15_terminals_kb": get_num("rss_after_15_terminals_kb"),
    "after_15_terminals_closed_kb": get_num("rss_after_15_terminals_closed_kb"),
    "notes": (
        "VmRSS sampled from /proc/<daemon pid>/status after 0.2-0.3s settle. "
        "startup/modelstore/after_15_terminals values are from the initial daemon "
        "process; after_15_terminals_closed_kb is sampled on the restarted daemon "
        "after closing all soak blocks. A fresh isolated daemon includes its "
        "bootstrap default session/block."
    ),
}

modelstore_write = {
    "mutation_latency_proxy": {
        "session_create": group_stats(groups.get("session_create", [])),
        "window_create": group_stats(groups.get("window_create", [])),
        "block_create": group_stats(groups.get("block_create", [])),
        "block_close": group_stats(groups.get("block_close", [])),
        "notes": (
            "CLI round-trip mutation latency proxy: includes local process spawn, "
            "UDS RPC, and terminal/PTY shim creation for terminal blocks. It is NOT "
            "a direct flush/fsync latency measurement."
        ),
    },
    "object_model_json": {
        "path": "<isolated runtime_dir>/object_model.json",
        "exists_after_mutations": get_bool("om_exists_after_mutations"),
        "size_bytes_after_mutations": get_num("om_size_after_mutations"),
        "exists_after_close": get_bool("om_exists_after_close"),
        "size_bytes_after_close": get_num("om_size_after_close"),
        "notes": (
            "Observed file metadata only. object_model.json uses atomic temp-write "
            "+ fsync + rename on synchronous/unrevisioned changes and background "
            "flushes at revision thresholds; per-flush/fsync duration and count "
            "are not instrumented in 0.8.3 (tracked for 0.8.7)."
        ),
    },
    "flush_stats": modelstore_flush_stats,
    "notes": (
        "Mutation latency is a proxy only; flush_stats records per-flush metrics "
        "measured from GET /metrics?format=json over the modelstore_write window."
        if modelstore_flush_stats["available"]
        else "Mutation latency is a proxy only; actual flush/fsync instrumentation "
        "lands in 0.8.7."
    ),
}

soak_15_shims = {
    "blocks_created": get_num("soak_blocks_created"),
    "markers_written": get_num("soak_markers_written"),
    "markers_verified_before_restart": get_num("soak_markers_verified_before"),
    "blocks_existing_before_restart": get_num("soak_blocks_existing_before"),
    "blocks_existing_after_restart": get_num("soak_blocks_existing_after"),
    "markers_verified_after_restart": get_num("soak_markers_verified_after"),
    "bytes_before_total": get_num("soak_bytes_before_total"),
    "bytes_after_total": get_num("soak_bytes_after_total"),
    "bytes_intact": get_bool("soak_bytes_intact"),
    "shims_alive_before_sigterm": get_num("soak_shims_before_restart"),
    "shims_alive_after_sigterm": get_num("soak_shims_after_sigterm"),
    "shims_alive_after_restart": get_num("soak_shims_after_restart"),
    "markers_resent": get_bool("soak_markers_resent"),
    "restart_ms": single_timing_ms("restart_total"),
    "restart_detail": {
        "sigterm_to_exit_ms": single_timing_ms("restart_sigterm_exit"),
        "socket_ready_ms": single_timing_ms("restart_socket_ready"),
        "sigkill_used": get_bool("soak_restart_exit_used_kill"),
    },
    "restart_mode": (
        "graceful SIGTERM to the isolated daemon pid, then a fresh daemon process "
        "on the same runtime dir; immortal kore-pty-shim PTYs reattach"
    ),
    "notes": (
        "restart_ms is measured from SIGTERM until the restarted daemon accepts "
        "server.status and lists all soak block ids in block ls. This is the "
        "standalone process-level hot restart path used by install-v2.sh; "
        "`kore server reload` only reloads configuration and does not restart "
        "the daemon process. bytes_intact requires byte-identical trimmed text "
        "captures (and marker presence) for all soak blocks before/after restart."
    ),
}

pass_all = len(failures) == 0
unresolved_instrumented_items = []
if m_start is None:
    unresolved_instrumented_items = [
        "eventbus_publish: no /metrics endpoint in 0.8.3; instrumentation tracked for 0.8.7",
        "outbox_drops: no /metrics endpoint in 0.8.3; instrumentation tracked for 0.8.7",
        "modelstore flush/fsync latency and flush counts: mutation latency proxy only "
        "in 0.8.3; direct instrumentation tracked for 0.8.7",
    ]
else:
    if not eventbus_publish["available"]:
        unresolved_instrumented_items.append(
            "eventbus_publish: GET /metrics?format=json snapshot missing for this window"
        )
    if not outbox_drops["available"]:
        unresolved_instrumented_items.append(
            "outbox_drops: GET /metrics?format=json snapshot missing for this window"
        )
    if not modelstore_flush_stats["available"]:
        unresolved_instrumented_items.append(
            "modelstore flush/fsync latency and flush counts: "
            "GET /metrics?format=json snapshot missing for this window"
        )
summary = {
    "pass": pass_all,
    "failures": failures,
    "phases_completed": phases,
    "unresolved_instrumented_items": unresolved_instrumented_items,
}

document = {
    "schema": "kore-bench-baseline/1",
    "meta": meta,
    "cli_local_latency": cli_latency,
    "rpc_latency": rpc_latency,
    "daemon_rss_kb": daemon_rss_kb,
    "modelstore_write": modelstore_write,
    "eventbus_publish": eventbus_publish,
    "outbox_drops": outbox_drops,
    "soak_15_shims": soak_15_shims,
    "summary": summary,
}

tmp_out = out_path + ".tmp"
with open(tmp_out, "w", encoding="utf-8") as fh:
    json.dump(document, fh, indent=2, sort_keys=True)
    fh.write("\n")
os.replace(tmp_out, out_path)
PY

if [[ -s "$FAILURES_TXT" ]]; then
  echo "kore-bench: completed with failures; wrote $OUT" >&2
  exit 1
fi
echo "kore-bench: pass; wrote $OUT"
exit 0

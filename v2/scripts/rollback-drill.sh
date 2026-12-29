#!/usr/bin/env bash
# Isolated rollback drill for v2/scripts/install-v2.sh.
#
# Runs entirely inside a fresh private temp directory with synthetic `kore`
# binaries and a fake `systemctl`; it never touches live kore daemons, runtime
# directories, ports, or the host's system services. No root required.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
INSTALL="$SCRIPT_DIR/install-v2.sh"
[[ -f "$INSTALL" ]] || { echo "error: install-v2.sh not found at $INSTALL" >&2; exit 1; }

usage() {
    cat <<'EOF'
Usage: rollback-drill.sh [-h|--help]

Simulate: install vN -> install vN+1 -> failed health probe -> rollback, plus
dry-run, mode preservation, idempotency, missing-prev error, and concurrent
reader atomicity checks. Everything happens in a private temp directory.
EOF
}
for arg in "$@"; do
    case "$arg" in
        -h|--help) usage; exit 0 ;;
        *) echo "error: unknown argument: $arg" >&2; usage >&2; exit 2 ;;
    esac
done

ROOT="$(mktemp -d "${TMPDIR:-/tmp}/kore-rollback-drill.XXXXXX")"
chmod 0700 "$ROOT"
cleanup() {
    rm -rf "$ROOT"
}
trap cleanup EXIT

HOME_DIR="$ROOT/home"
BIN_DIR="$ROOT/bin"
RUNTIME_DIR="$ROOT/runtime"
FAKE_BIN="$ROOT/fakebin"
SRC_DIR="$ROOT/src"
mkdir -p "$HOME_DIR" "$BIN_DIR" "$RUNTIME_DIR" "$FAKE_BIN" "$SRC_DIR"
chmod 0700 "$HOME_DIR" "$RUNTIME_DIR"

BASE_PATH="$FAKE_BIN:/usr/local/bin:/usr/bin:/bin"

fail() {
    echo "[rollback-drill] FAIL: $*" >&2
    for f in "$ROOT"/*.log; do
        [[ -f "$f" ]] || continue
        echo "----- $f (tail) -----" >&2
        tail -n 40 "$f" >&2 || true
    done
    exit 1
}
pass() { echo "[rollback-drill] ok: $*"; }
sha() { sha256sum "$1" | awk '{print $1}'; }
mode_of() { stat -c '%a' "$1"; }

# Clean, isolated environment for every child invocation.
run_isolated() {
    local extra_env=()
    while [[ "${1:-}" == *=* ]]; do
        extra_env+=("$1")
        shift
    done
    env -i \
        PATH="$BASE_PATH" \
        HOME="$HOME_DIR" \
        TMPDIR="${TMPDIR:-/tmp}" \
        KORE_RUNTIME_DIR="$RUNTIME_DIR" \
        "${extra_env[@]}" \
        "$@"
}

make_fake_kore() {
    local path="$1" label="$2" healthy="$3"
    cat > "$path" <<EOF
#!/usr/bin/env bash
set -u
case "\${1:-}" in
  version)
    if [[ "\${2:-}" == "--json" ]]; then
      printf '{\\n  "kore_version": "$label",\\n  "commit": "drill"\\n}\\n'
    else
      echo "kore $label"
    fi
    exit 0
    ;;
  server)
    if [[ "\${2:-}" == "status" ]]; then
      if [[ "$healthy" == "1" ]]; then
        echo '{"kore_version":"$label","ok":true}'
        exit 0
      fi
      echo "fake daemon unhealthy ($label)" >&2
      exit 1
    fi
    ;;
  skill)
    exit 0
    ;;
esac
exit 0
EOF
    chmod 0755 "$path"
}

cat > "$FAKE_BIN/systemctl" <<'EOF'
#!/usr/bin/env bash
# Fake systemctl for rollback-drill.sh. Reports kore-daemon active and accepts
# restart requests without touching any real service.
cmd="${1:-}"
shift || true
case "$cmd" in
  --user)
    cmd="${1:-}"
    shift || true
    ;;
esac
case "$cmd" in
  is-active)
    exit 0
    ;;
  restart)
    echo "[fake systemctl] restart $*" >&2
    exit 0
    ;;
  --no-pager)
    echo "[fake systemctl] kore-daemon.service active (fake)"
    exit 0
    ;;
  *)
    exit 0
    ;;
esac
EOF
chmod 0755 "$FAKE_BIN/systemctl"

SRC_V1="$SRC_DIR/kore-v1"
SRC_V2="$SRC_DIR/kore-v2"
make_fake_kore "$SRC_V1" "0.8.4-drill-v1" 1
make_fake_kore "$SRC_V2" "0.8.4-drill-v2" 0
SHA_V1="$(sha "$SRC_V1")"
SHA_V2="$(sha "$SRC_V2")"
[[ "$SHA_V1" != "$SHA_V2" ]] || fail "synthetic binaries must differ"

TARGET="$BIN_DIR/kore"
PREV="$BIN_DIR/kore.prev"

# 1. --help works and --dry-run touches nothing.
if ! run_isolated bash "$INSTALL" --help > "$ROOT/help.log" 2>&1; then
    fail "--help exited non-zero"
fi
grep -q -- "--rollback" "$ROOT/help.log" || fail "--help missing --rollback"
grep -q -- "--dry-run" "$ROOT/help.log" || fail "--help missing --dry-run"
grep -q -- "--no-probe" "$ROOT/help.log" || fail "--help missing --no-probe"

if ! run_isolated bash "$INSTALL" --binary "$SRC_V1" --bin-dir "$BIN_DIR" \
        --runtime-dir "$RUNTIME_DIR" --bind 127.0.0.1:1 --skip-skill \
        --dry-run --no-restart > "$ROOT/dry.log" 2>&1; then
    fail "--dry-run exited non-zero"
fi
[[ ! -e "$TARGET" ]] || fail "--dry-run created $TARGET"
[[ ! -e "$PREV" ]] || fail "--dry-run created $PREV"
[[ -z "$(ls -A "$BIN_DIR")" ]] || fail "--dry-run modified $BIN_DIR"
grep -q "dry-run" "$ROOT/dry.log" || fail "--dry-run output missing plan header"
grep -q "$TARGET" "$ROOT/dry.log" || fail "--dry-run output missing target"
pass "dry-run prints plan and modifies nothing"

# 2. Install v1 (no previous binary).
if ! run_isolated bash "$INSTALL" --binary "$SRC_V1" --bin-dir "$BIN_DIR" \
        --runtime-dir "$RUNTIME_DIR" --bind 127.0.0.1:1 --skip-skill \
        --no-restart > "$ROOT/install-v1.log" 2>&1; then
    fail "install v1 failed"
fi
[[ "$(sha "$TARGET")" == "$SHA_V1" ]] || fail "install v1: target checksum mismatch"
[[ ! -e "$PREV" ]] || fail "install v1: unexpected prev created with no existing binary"
[[ "$(mode_of "$TARGET")" == "755" ]] || fail "install v1: target mode is $(mode_of "$TARGET"), want 755"
pass "install v1 with no prior binary"

# 3. Install v2 over v1 with a distinctive previous mode; verify backup + modes.
chmod 0750 "$TARGET"
if ! run_isolated bash "$INSTALL" --binary "$SRC_V2" --bin-dir "$BIN_DIR" \
        --runtime-dir "$RUNTIME_DIR" --bind 127.0.0.1:1 --skip-skill \
        --no-restart > "$ROOT/install-v2.log" 2>&1; then
    fail "install v2 failed"
fi
[[ "$(sha "$TARGET")" == "$SHA_V2" ]] || fail "install v2: target checksum mismatch"
[[ "$(sha "$PREV")" == "$SHA_V1" ]] || fail "install v2: prev checksum mismatch"
[[ "$(mode_of "$PREV")" == "750" ]] || fail "install v2: prev mode is $(mode_of "$PREV"), want 750"
[[ "$(mode_of "$TARGET")" == "755" ]] || fail "install v2: target mode is $(mode_of "$TARGET"), want 755"
pass "install v2 backs up v1 to kore.prev preserving mode 750"

# Reinstalling the identical binary must not clobber the existing kore.prev.
if ! run_isolated bash "$INSTALL" --binary "$SRC_V2" --bin-dir "$BIN_DIR" \
        --runtime-dir "$RUNTIME_DIR" --bind 127.0.0.1:1 --skip-skill \
        --no-restart > "$ROOT/install-v2-again.log" 2>&1; then
    fail "reinstall identical v2 failed"
fi
[[ "$(sha "$TARGET")" == "$SHA_V2" ]] || fail "reinstall v2: target changed"
[[ "$(sha "$PREV")" == "$SHA_V1" ]] || fail "reinstall v2: prev backup was clobbered"
pass "reinstall identical binary preserves kore.prev"

# 4. Manual --rollback restores v1 atomically, preserving prev mode; idempotent.
if ! run_isolated bash "$INSTALL" --bin-dir "$BIN_DIR" \
        --runtime-dir "$RUNTIME_DIR" --bind 127.0.0.1:1 \
        --rollback --no-restart > "$ROOT/rollback-1.log" 2>&1; then
    fail "manual --rollback failed"
fi
[[ "$(sha "$TARGET")" == "$SHA_V1" ]] || fail "rollback: target checksum mismatch"
[[ "$(sha "$PREV")" == "$SHA_V1" ]] || fail "rollback: prev checksum changed"
[[ "$(mode_of "$TARGET")" == "750" ]] || fail "rollback: target mode is $(mode_of "$TARGET"), want 750"
if ! run_isolated bash "$INSTALL" --bin-dir "$BIN_DIR" \
        --runtime-dir "$RUNTIME_DIR" --bind 127.0.0.1:1 \
        --rollback --no-restart > "$ROOT/rollback-2.log" 2>&1; then
    fail "second (idempotent) --rollback failed"
fi
[[ "$(sha "$TARGET")" == "$SHA_V1" ]] || fail "idempotent rollback changed target"
pass "manual rollback restores v1 and is idempotent"

# 5. Rollback with no kore.prev must fail and leave the target untouched.
BIN2="$ROOT/bin2"
mkdir -p "$BIN2"
cp -p "$SRC_V1" "$BIN2/kore"
SHA_BEFORE="$(sha "$BIN2/kore")"
if run_isolated bash "$INSTALL" --bin-dir "$BIN2" --runtime-dir "$RUNTIME_DIR" \
        --bind 127.0.0.1:1 --rollback --no-restart > "$ROOT/rollback-missing.log" 2>&1; then
    fail "rollback without kore.prev unexpectedly succeeded"
fi
[[ "$(sha "$BIN2/kore")" == "$SHA_BEFORE" ]] || fail "failed rollback modified target"
grep -q "previous binary not found" "$ROOT/rollback-missing.log" || fail "missing-prev error message absent"
pass "rollback without kore.prev errors safely"

# 6. Install v2 -> failed post-restart probe -> automatic rollback to v1.
# Uses the fake systemctl so no real daemon is signalled or restarted.
if run_isolated PATH="$BASE_PATH" KORE_HEALTH_TIMEOUT=1 KORE_HEALTH_INTERVAL=0.1 \
        KORE_HEALTH_HTTP=0 \
        bash "$INSTALL" --binary "$SRC_V2" --bin-dir "$BIN_DIR" \
        --runtime-dir "$RUNTIME_DIR" --bind 127.0.0.1:1 --skip-skill \
        > "$ROOT/auto-rollback.log" 2>&1; then
    fail "install with failing health probe unexpectedly exited 0"
fi
[[ "$(sha "$TARGET")" == "$SHA_V1" ]] || fail "auto-rollback: target is not v1"
[[ "$(sha "$PREV")" == "$SHA_V1" ]] || fail "auto-rollback: prev is not v1"
grep -q "restored previous binary" "$ROOT/auto-rollback.log" || fail "auto-rollback log missing restore line"
grep -q "rollback complete" "$ROOT/auto-rollback.log" || fail "auto-rollback log missing completion line"
grep -q "fake systemctl" "$ROOT/auto-rollback.log" || fail "fake systemctl was not invoked"
pass "failed health probe auto-restores kore.prev and reports rollback"

# 7. Concurrent reader atomicity stress: target sha is always exactly v1 or v2,
# and no temp files are left behind.
READER_OUT="$ROOT/reader.log"
READER_STOP="$ROOT/stop-reader"
: > "$READER_OUT"
(
    while [[ ! -e "$READER_STOP" ]]; do
        if [[ -f "$TARGET" ]]; then
            h="$(sha256sum "$TARGET" 2>/dev/null | awk '{print $1}')"
            if [[ -z "$h" ]]; then
                echo "READ_EMPTY" >> "$READER_OUT"
            elif [[ "$h" != "$SHA_V1" && "$h" != "$SHA_V2" ]]; then
                echo "READ_BAD:$h" >> "$READER_OUT"
            else
                echo "OK" >> "$READER_OUT"
            fi
        fi
    done
) &
READER_PID=$!

for i in $(seq 1 8); do
    if ! run_isolated bash "$INSTALL" --binary "$SRC_V2" --bin-dir "$BIN_DIR" \
            --runtime-dir "$RUNTIME_DIR" --bind 127.0.0.1:1 --skip-skill \
            --no-restart > "$ROOT/stress-install-$i.log" 2>&1; then
        touch "$READER_STOP"
        wait "$READER_PID" || true
        fail "stress install cycle $i failed"
    fi
    if [[ "$(sha "$TARGET")" != "$SHA_V2" ]]; then
        touch "$READER_STOP"
        wait "$READER_PID" || true
        fail "stress cycle $i: target is not v2 after install"
    fi
    if ! run_isolated bash "$INSTALL" --bin-dir "$BIN_DIR" \
            --runtime-dir "$RUNTIME_DIR" --bind 127.0.0.1:1 \
            --rollback --no-restart > "$ROOT/stress-rollback-$i.log" 2>&1; then
        touch "$READER_STOP"
        wait "$READER_PID" || true
        fail "stress rollback cycle $i failed"
    fi
    if [[ "$(sha "$TARGET")" != "$SHA_V1" ]]; then
        touch "$READER_STOP"
        wait "$READER_PID" || true
        fail "stress cycle $i: target is not v1 after rollback"
    fi
done
touch "$READER_STOP"
wait "$READER_PID"

if grep -qE 'READ_BAD|READ_EMPTY' "$READER_OUT"; then
    fail "concurrent reader observed torn/empty binary: $(grep -m1 -E 'READ_BAD|READ_EMPTY' "$READER_OUT")"
fi
OK_COUNT="$(grep -c '^OK$' "$READER_OUT" || true)"
[[ "$OK_COUNT" -gt 0 ]] || fail "concurrent reader made no observations"
LEFTOVERS="$(find "$BIN_DIR" -maxdepth 1 -type f \
    \( -name '*.new.*' -o -name '*.rollback.*' -o -name '*.tmp.*' \) -print)"
[[ -z "$LEFTOVERS" ]] || fail "temp files left behind: $LEFTOVERS"
[[ "$(sha "$TARGET")" == "$SHA_V1" ]] || fail "final target is not v1"
[[ "$(sha "$PREV")" == "$SHA_V1" ]] || fail "final prev is not v1"
pass "atomic swaps held under $OK_COUNT concurrent reads with no leftover temp files"

echo "[rollback-drill] PASS: all rollback drill checks succeeded (isolated root: $ROOT)"

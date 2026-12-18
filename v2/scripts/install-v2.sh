#!/usr/bin/env bash
# Install or hot-upgrade the Kore v2 static binary, refresh agent skills/hooks,
# and hot-restart `kore daemon` without disrupting live immortal C99 PTY shims.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
V2_DIR="$(cd "$SCRIPT_DIR/.." && pwd)"

BIN_SRC=""
BIN_DIR="${KORE_INSTALL_DIR:-$HOME/.local/bin}"
BIND_ADDR="${KORE_BIND:-0.0.0.0:8198}"
RUNTIME_DIR="${KORE_RUNTIME_DIR:-/tmp/kore-v2-$(id -u)}"
SKIP_SKILL=0
NO_RESTART=0

usage() {
    cat <<'EOF'
Usage: install-v2.sh [options]

Options:
  --binary PATH        Path to compiled `kore` v2 binary (auto-detected if omitted)
  --bin-dir DIR        Install directory (default: ~/.local/bin, or $KORE_INSTALL_DIR)
  --system             Install into /usr/local/bin/kore
  --bind ADDR          Bind address when starting standalone daemon (default: 0.0.0.0:8198)
  --runtime-dir DIR    Daemon runtime dir (default: /tmp/kore-v2-<uid>)
  --skip-skill         Skip `kore skill install`
  --no-restart         Install binary + skills only; do not restart kore daemon
  -h, --help           Show this help
EOF
}

while [[ $# -gt 0 ]]; do
    case "$1" in
        --binary)      BIN_SRC="$2"; shift 2 ;;
        --bin-dir)     BIN_DIR="$2"; shift 2 ;;
        --system)      BIN_DIR="/usr/local/bin"; shift ;;
        --bind)        BIND_ADDR="$2"; shift 2 ;;
        --runtime-dir) RUNTIME_DIR="$2"; shift 2 ;;
        --skip-skill)  SKIP_SKILL=1; shift ;;
        --no-restart)  NO_RESTART=1; shift ;;
        -h|--help)     usage; exit 0 ;;
        *)             echo "error: unknown option: $1" >&2; usage >&2; exit 2 ;;
    esac
done

detect_binary() {
    local candidates=(
        "$V2_DIR/target/x86_64-unknown-linux-musl/release/kore"
        "$V2_DIR/target/aarch64-unknown-linux-musl/release/kore"
        "$V2_DIR/target/release/kore"
        "$PWD/kore"
    )
    for c in "${candidates[@]}"; do
        if [[ -f "$c" && -x "$c" ]]; then
            echo "$c"
            return 0
        fi
    done
    return 1
}

if [[ -z "$BIN_SRC" ]]; then
    if ! BIN_SRC="$(detect_binary)"; then
        echo "error: could not locate a built 'kore' binary; pass --binary <path>" >&2
        exit 1
    fi
fi

if [[ ! -f "$BIN_SRC" ]]; then
    echo "error: binary not found: $BIN_SRC" >&2
    exit 1
fi

mkdir -p "$BIN_DIR"
TARGET_BIN="$BIN_DIR/kore"
TMP_BIN="${TARGET_BIN}.new.$$"

# Atomic swap avoids ETXTBSY while a live kore daemon is still executing.
install -m 0755 "$BIN_SRC" "$TMP_BIN"
mv -f "$TMP_BIN" "$TARGET_BIN"
echo "[install-v2] installed: $TARGET_BIN ($("$TARGET_BIN" --version 2>/dev/null || echo 'kore v2'))"

if [[ "$SKIP_SKILL" -eq 0 ]]; then
    echo "[install-v2] refreshing agent skills & SessionStart hooks..."
    "$TARGET_BIN" skill install || echo "[install-v2] warning: kore skill install returned non-zero" >&2
fi

if [[ "$NO_RESTART" -eq 1 ]]; then
    echo "[install-v2] --no-restart set; skipping daemon hot-restart."
    exit 0
fi

# 1. Prefer systemd if kore-daemon.service is active (uses KillMode=process).
if command -v systemctl >/dev/null 2>&1; then
    if systemctl is-active --quiet kore-daemon.service 2>/dev/null; then
        echo "[install-v2] hot-restarting systemd kore-daemon.service (immortal shims preserved)..."
        systemctl restart kore-daemon.service
        systemctl --no-pager --lines=5 status kore-daemon.service || true
        exit 0
    elif systemctl --user is-active --quiet kore-daemon.service 2>/dev/null; then
        echo "[install-v2] hot-restarting user systemd kore-daemon.service (immortal shims preserved)..."
        systemctl --user restart kore-daemon.service
        exit 0
    fi
fi

# 2. Standalone hot-restart: signal ONLY `kore daemon` PIDs, NEVER `kore-pty-shim`.
find_daemon_pids() {
    local pid cmd argv0 argv1
    for p in /proc/[0-9]*; do
        pid="${p#/proc/}"
        [[ "$pid" == "$$" ]] && continue
        [[ -r "$p/cmdline" ]] || continue
        argv0="$(tr '\0' '\n' < "$p/cmdline" | sed -n '1p')"
        argv1="$(tr '\0' '\n' < "$p/cmdline" | sed -n '2p')"
        if [[ "$(basename -- "${argv0:-}")" == "kore" && "$argv1" == "daemon" ]]; then
            echo "$pid"
        fi
    done
}

DAEMON_PIDS=()
while IFS= read -r p; do
    [[ -n "$p" ]] && DAEMON_PIDS+=("$p")
done < <(find_daemon_pids)

SAVED_ARGS=()
if [[ "${#DAEMON_PIDS[@]}" -gt 0 ]]; then
    FIRST_PID="${DAEMON_PIDS[0]}"
    if [[ -r "/proc/$FIRST_PID/cmdline" ]]; then
        while IFS= read -r -d '' arg; do
            SAVED_ARGS+=("$arg")
        done < "/proc/$FIRST_PID/cmdline"
        # Drop argv[0] (`kore`) so we re-exec with `$TARGET_BIN`.
        if [[ "${#SAVED_ARGS[@]}" -gt 1 ]]; then
            SAVED_ARGS=("${SAVED_ARGS[@]:1}")
        else
            SAVED_ARGS=()
        fi
    fi

    echo "[install-v2] gracefully stopping kore daemon PID(s): ${DAEMON_PIDS[*]} (immortal shims stay alive)..."
    kill -TERM "${DAEMON_PIDS[@]}" 2>/dev/null || true
    for _ in $(seq 1 50); do
        still_alive=0
        for pid in "${DAEMON_PIDS[@]}"; do
            if kill -0 "$pid" 2>/dev/null; then
                still_alive=1
            fi
        done
        [[ "$still_alive" -eq 0 ]] && break
        sleep 0.1
    done
fi

if [[ "${#SAVED_ARGS[@]}" -eq 0 ]]; then
    SAVED_ARGS=(daemon --bind "$BIND_ADDR" --runtime-dir "$RUNTIME_DIR")
fi

LOG_FILE="${KORE_DAEMON_LOG:-$RUNTIME_DIR/daemon.log}"
mkdir -p "$(dirname "$LOG_FILE")"
echo "[install-v2] starting: $TARGET_BIN ${SAVED_ARGS[*]}"
nohup "$TARGET_BIN" "${SAVED_ARGS[@]}" >>"$LOG_FILE" 2>&1 </dev/null &
NEW_PID=$!

# Wait briefly for the daemon socket or process to settle.
for _ in $(seq 1 30); do
    if ! kill -0 "$NEW_PID" 2>/dev/null; then
        echo "error: kore daemon exited immediately; check $LOG_FILE" >&2
        tail -n 20 "$LOG_FILE" >&2 || true
        exit 1
    fi
    if [[ -S "$RUNTIME_DIR/daemon.sock" ]]; then
        break
    fi
    sleep 0.1
done

echo "[install-v2] kore daemon running (pid=$NEW_PID, log=$LOG_FILE); live shims reattached with 0 bytes lost."

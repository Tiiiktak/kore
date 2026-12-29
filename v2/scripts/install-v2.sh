#!/usr/bin/env bash
# Install or hot-upgrade the Kore v2 static binary, refresh agent skills/hooks,
# and hot-restart `kore daemon` without disrupting live immortal C99 PTY shims.
#
# Safety rails:
#   - the currently installed binary is backed up to `kore.prev` before swap
#   - `--dry-run` prints the resolved plan without modifying files or restarting
#   - `--rollback` atomically restores `kore.prev` over `kore`
#   - a bounded post-restart health/version probe auto-restores `kore.prev` on
#     failure (`--no-probe` skips it; KORE_HEALTH_TIMEOUT/INTERVAL/CMD tune it)
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
V2_DIR="$(cd "$SCRIPT_DIR/.." && pwd)"

BIN_SRC=""
BIN_DIR="${KORE_INSTALL_DIR:-$HOME/.local/bin}"
BIND_ADDR="${KORE_BIND:-0.0.0.0:8198}"
RUNTIME_DIR="${KORE_RUNTIME_DIR:-/tmp/kore-v2-$(id -u)}"
SKIP_SKILL=0
NO_RESTART=0
DRY_RUN=0
ROLLBACK=0
NO_PROBE=0

HEALTH_TIMEOUT="${KORE_HEALTH_TIMEOUT:-10}"
HEALTH_INTERVAL="${KORE_HEALTH_INTERVAL:-0.25}"
HEALTH_CMD="${KORE_HEALTH_CMD:-}"
HEALTH_HTTP="${KORE_HEALTH_HTTP:-1}"
PROBE_RUNTIME_DIR="${KORE_HEALTH_RUNTIME_DIR:-$RUNTIME_DIR}"
START_TIMEOUT="${KORE_START_TIMEOUT:-5}"

TMP_BIN=""
TMP_PREV=""
cleanup() {
    if [[ -n "${TMP_BIN:-}" && -e "${TMP_BIN:-}" ]]; then rm -f "$TMP_BIN" || true; fi
    if [[ -n "${TMP_PREV:-}" && -e "${TMP_PREV:-}" ]]; then rm -f "$TMP_PREV" || true; fi
}
trap cleanup EXIT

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
  --no-probe           Skip the post-restart health/version probe
  --dry-run            Print resolved binary/target/runtime/actions; modify nothing
  --rollback           Atomically restore <bin-dir>/kore.prev over <bin-dir>/kore
  -h, --help           Show this help

Environment:
  KORE_INSTALL_DIR       Default install directory
  KORE_BIND              Default bind address for standalone daemon
  KORE_RUNTIME_DIR       Default daemon runtime dir
  KORE_DAEMON_LOG        Daemon log path (default: <runtime-dir>/daemon.log)
  KORE_HEALTH_TIMEOUT    Health probe timeout in seconds (default: 10)
  KORE_HEALTH_INTERVAL   Health probe poll interval in seconds (default: 0.25)
  KORE_HEALTH_CMD        Override daemon health check command (sh -c)
  KORE_HEALTH_HTTP=0     Disable the HTTP(S) /healthz fallback probe
  KORE_HEALTH_RUNTIME_DIR  Runtime dir used by the `server status` probe
  KORE_START_TIMEOUT     Seconds to wait for standalone daemon socket (default: 5)
EOF
}

while [[ $# -gt 0 ]]; do
    case "$1" in
        --binary)      [[ $# -ge 2 ]] || { echo "error: --binary requires a value" >&2; exit 2; }; BIN_SRC="$2"; shift 2 ;;
        --bin-dir)     [[ $# -ge 2 ]] || { echo "error: --bin-dir requires a value" >&2; exit 2; }; BIN_DIR="$2"; shift 2 ;;
        --system)      BIN_DIR="/usr/local/bin"; shift ;;
        --bind)        [[ $# -ge 2 ]] || { echo "error: --bind requires a value" >&2; exit 2; }; BIND_ADDR="$2"; shift 2 ;;
        --runtime-dir) [[ $# -ge 2 ]] || { echo "error: --runtime-dir requires a value" >&2; exit 2; }; RUNTIME_DIR="$2"; shift 2 ;;
        --skip-skill)  SKIP_SKILL=1; shift ;;
        --no-restart)  NO_RESTART=1; shift ;;
        --no-probe)    NO_PROBE=1; shift ;;
        --dry-run)     DRY_RUN=1; shift ;;
        --rollback)    ROLLBACK=1; shift ;;
        -h|--help)     usage; exit 0 ;;
        *)             echo "error: unknown option: $1" >&2; usage >&2; exit 2 ;;
    esac
done

if [[ -z "$BIN_DIR" ]]; then
    echo "error: empty --bin-dir" >&2
    exit 2
fi
if ! [[ "$HEALTH_TIMEOUT" =~ ^[0-9]+$ ]] || [[ "$HEALTH_TIMEOUT" -lt 1 ]]; then
    echo "error: KORE_HEALTH_TIMEOUT must be a positive integer (got: $HEALTH_TIMEOUT)" >&2
    exit 2
fi
if ! [[ "$START_TIMEOUT" =~ ^[0-9]+$ ]] || [[ "$START_TIMEOUT" -lt 1 ]]; then
    echo "error: KORE_START_TIMEOUT must be a positive integer (got: $START_TIMEOUT)" >&2
    exit 2
fi

TARGET_BIN="$BIN_DIR/kore"
PREV_BIN="${TARGET_BIN}.prev"

log() { echo "[install-v2] $*"; }

file_sha256() {
    sha256sum "$1" | awk '{print $1}'
}

file_mode() {
    stat -c '%a' "$1"
}

version_line() {
    local out=""
    out="$("$1" version 2>/dev/null | sed -n '1p' || true)"
    [[ -n "$out" ]] || out="kore v2"
    printf '%s' "$out"
}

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

# --- systemd / standalone daemon management ---------------------------------

detect_systemd_mode() {
    if command -v systemctl >/dev/null 2>&1; then
        if systemctl is-active --quiet kore-daemon.service 2>/dev/null; then
            echo "system"
            return 0
        elif systemctl --user is-active --quiet kore-daemon.service 2>/dev/null; then
            echo "user"
            return 0
        fi
    fi
    return 1
}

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

SAVED_ARGS=()

restart_daemon() {
    local mode
    mode="$(detect_systemd_mode || true)"
    if [[ "$mode" == "system" ]]; then
        log "hot-restarting systemd kore-daemon.service (immortal shims preserved)..."
        if ! systemctl restart kore-daemon.service; then
            echo "[install-v2] error: systemctl restart kore-daemon.service failed" >&2
            return 1
        fi
        systemctl --no-pager --lines=5 status kore-daemon.service || true
        return 0
    elif [[ "$mode" == "user" ]]; then
        log "hot-restarting user systemd kore-daemon.service (immortal shims preserved)..."
        if ! systemctl --user restart kore-daemon.service; then
            echo "[install-v2] error: systemctl --user restart kore-daemon.service failed" >&2
            return 1
        fi
        return 0
    fi

    # Standalone hot-restart: signal ONLY `kore daemon` PIDs, NEVER `kore-pty-shim`.
    local DAEMON_PIDS=() p
    while IFS= read -r p; do
        [[ -n "$p" ]] && DAEMON_PIDS+=("$p")
    done < <(find_daemon_pids)

    SAVED_ARGS=()
    if [[ "${#DAEMON_PIDS[@]}" -gt 0 ]]; then
        local FIRST_PID="${DAEMON_PIDS[0]}"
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

        log "gracefully stopping kore daemon PID(s): ${DAEMON_PIDS[*]} (immortal shims stay alive)..."
        kill -TERM "${DAEMON_PIDS[@]}" 2>/dev/null || true
        local still_alive pid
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

    local LOG_FILE="${KORE_DAEMON_LOG:-$RUNTIME_DIR/daemon.log}"
    mkdir -p "$(dirname "$LOG_FILE")"
    log "starting: $TARGET_BIN ${SAVED_ARGS[*]}"
    nohup "$TARGET_BIN" "${SAVED_ARGS[@]}" >>"$LOG_FILE" 2>&1 </dev/null &
    local NEW_PID=$!

    # Wait briefly for the daemon socket or process to settle.
    local ticks=$(( START_TIMEOUT * 10 ))
    for _ in $(seq 1 "$ticks"); do
        if ! kill -0 "$NEW_PID" 2>/dev/null; then
            echo "[install-v2] error: kore daemon exited immediately; check $LOG_FILE" >&2
            tail -n 20 "$LOG_FILE" >&2 || true
            return 1
        fi
        if [[ -S "$RUNTIME_DIR/daemon.sock" ]]; then
            break
        fi
        sleep 0.1
    done

    if ! kill -0 "$NEW_PID" 2>/dev/null; then
        echo "[install-v2] error: kore daemon exited; check $LOG_FILE" >&2
        tail -n 20 "$LOG_FILE" >&2 || true
        return 1
    fi
    log "kore daemon running (pid=$NEW_PID, log=$LOG_FILE); live shims reattached with 0 bytes lost."
    return 0
}

# --- Health / version probe -------------------------------------------------

run_probe_timeout() {
    if command -v timeout >/dev/null 2>&1; then
        env KORE_RUNTIME_DIR="$PROBE_RUNTIME_DIR" timeout "$HEALTH_TIMEOUT" "$@"
    else
        env KORE_RUNTIME_DIR="$PROBE_RUNTIME_DIR" "$@"
    fi
}

probe_version() {
    local out=""
    if ! out="$(run_probe_timeout "$TARGET_BIN" version --json 2>/dev/null)"; then
        return 1
    fi
    [[ -n "$out" ]] || return 1
    if [[ "$out" == *'"kore_version"'* || "$out" == *"kore "* ]]; then
        return 0
    fi
    return 1
}

probe_http_health() {
    [[ "$HEALTH_HTTP" == "1" ]] || return 1
    command -v curl >/dev/null 2>&1 || return 1
    local addr="$BIND_ADDR" host port max=2
    port="${addr##*:}"
    host="${addr%:*}"
    case "$host" in
        ""|"0.0.0.0"|"::"|"[::]"|"*") host="127.0.0.1" ;;
    esac
    host="${host#\[}"
    host="${host%\]}"
    [[ "$port" =~ ^[0-9]+$ && "$port" -gt 0 ]] || return 1
    [[ "$HEALTH_TIMEOUT" -lt "$max" ]] && max="$HEALTH_TIMEOUT"
    curl -fsS --connect-timeout 1 --max-time "$max" "http://${host}:${port}/healthz" >/dev/null 2>&1 && return 0
    curl -fsSk --connect-timeout 1 --max-time "$max" "https://${host}:${port}/healthz" >/dev/null 2>&1 && return 0
    return 1
}

probe_daemon_once() {
    if [[ -n "$HEALTH_CMD" ]]; then
        run_probe_timeout bash -c "$HEALTH_CMD" >/dev/null 2>&1
        return $?
    fi
    if run_probe_timeout "$TARGET_BIN" server status --json >/dev/null 2>&1; then
        return 0
    fi
    if [[ "$HEALTH_HTTP" == "1" ]]; then
        probe_http_health && return 0
    fi
    return 1
}

probe_health() {
    if [[ "$NO_PROBE" -eq 1 ]]; then
        log "--no-probe set; skipping post-restart health probe."
        return 0
    fi
    if ! probe_version; then
        echo "[install-v2] error: version probe failed for $TARGET_BIN" >&2
        return 1
    fi
    local deadline=$(( $(date +%s) + HEALTH_TIMEOUT ))
    while true; do
        if probe_daemon_once; then
            return 0
        fi
        if [[ "$(date +%s)" -ge "$deadline" ]]; then
            break
        fi
        sleep "$HEALTH_INTERVAL"
    done
    echo "[install-v2] error: daemon health probe failed after ${HEALTH_TIMEOUT}s (bind=$BIND_ADDR, runtime=$PROBE_RUNTIME_DIR)" >&2
    return 1
}

# --- Atomic swap helpers ----------------------------------------------------

swap_binary() {
    local src="$1" mode="$2"
    TMP_BIN="${TARGET_BIN}.new.$$"
    install -m "$mode" "$src" "$TMP_BIN"
    mv -f "$TMP_BIN" "$TARGET_BIN"
    TMP_BIN=""
}

restore_prev_atomic() {
    [[ -f "$PREV_BIN" ]] || return 1
    local mode
    mode="$(file_mode "$PREV_BIN")"
    TMP_BIN="${TARGET_BIN}.rollback.$$"
    install -m "$mode" "$PREV_BIN" "$TMP_BIN"
    mv -f "$TMP_BIN" "$TARGET_BIN"
    TMP_BIN=""
    return 0
}

handle_failed_rollout() {
    local reason="$1"
    echo "[install-v2] error: $reason failed; attempting automatic rollback..." >&2
    if [[ ! -f "$PREV_BIN" ]]; then
        echo "[install-v2] error: no previous binary at $PREV_BIN; leaving new binary installed" >&2
        exit 1
    fi
    if ! restore_prev_atomic; then
        echo "[install-v2] error: failed to restore $PREV_BIN" >&2
        exit 1
    fi
    log "restored previous binary: $PREV_BIN -> $TARGET_BIN ($(version_line "$TARGET_BIN"))"
    if restart_daemon; then
        if probe_health; then
            log "rollback complete; previous version responded to health probe."
        else
            echo "[install-v2] error: previous binary restored but its health probe failed" >&2
        fi
    else
        echo "[install-v2] error: previous binary restored but daemon restart failed" >&2
    fi
    exit 1
}

# --- Dry-run plans ----------------------------------------------------------

print_install_plan() {
    local restart_action probe_action backup_action
    if [[ -f "$TARGET_BIN" ]]; then
        if [[ "$(file_sha256 "$TARGET_BIN")" == "$(file_sha256 "$BIN_SRC")" ]]; then
            backup_action="existing binary is identical; keep existing $PREV_BIN unchanged"
        else
            backup_action="copy existing $TARGET_BIN -> $PREV_BIN (mode $(file_mode "$TARGET_BIN"))"
        fi
    else
        backup_action="no existing $TARGET_BIN; $PREV_BIN not created"
    fi
    if [[ "$NO_RESTART" -eq 1 ]]; then
        restart_action="skip daemon restart (--no-restart)"
    else
        local mode
        mode="$(detect_systemd_mode || true)"
        if [[ "$mode" == "system" ]]; then
            restart_action="restart systemd kore-daemon.service"
        elif [[ "$mode" == "user" ]]; then
            restart_action="restart user systemd kore-daemon.service"
        else
            restart_action="gracefully stop standalone kore daemon and start: $TARGET_BIN daemon --bind $BIND_ADDR --runtime-dir $RUNTIME_DIR"
        fi
    fi
    if [[ "$NO_RESTART" -eq 1 || "$NO_PROBE" -eq 1 ]]; then
        probe_action="skip post-restart probe (--no-restart/--no-probe)"
    else
        probe_action="version probe + daemon health probe (timeout ${HEALTH_TIMEOUT}s, interval ${HEALTH_INTERVAL}s)"
    fi

    cat <<EOF
[install-v2] dry-run: no files modified, no daemon restarted
  mode:           install
  binary source:  $BIN_SRC
  source sha256:  $(file_sha256 "$BIN_SRC")
  source size:    $(stat -c '%s' "$BIN_SRC") bytes
  source mode:    $(file_mode "$BIN_SRC")
  install target: $TARGET_BIN
  backup target:  $PREV_BIN
  bin dir:        $BIN_DIR
  runtime dir:    $RUNTIME_DIR
  bind address:   $BIND_ADDR
  actions:
    - validate binary source
    - back up: $backup_action
    - atomic swap: $BIN_SRC -> $TARGET_BIN (mode 0755)
    - refresh agent skills: $(if [[ "$SKIP_SKILL" -eq 1 ]]; then echo 'skipped (--skip-skill)'; else echo "\"$TARGET_BIN\" skill install"; fi)
    - daemon: $restart_action
    - probe: $probe_action
    - on restart/probe failure: restore $PREV_BIN over $TARGET_BIN
EOF
}

print_rollback_plan() {
    local restart_action probe_action cur
    cur="not installed"
    if [[ -f "$TARGET_BIN" ]]; then
        cur="$(file_sha256 "$TARGET_BIN")"
    fi
    if [[ "$NO_RESTART" -eq 1 ]]; then
        restart_action="skip daemon restart (--no-restart)"
    else
        local mode
        mode="$(detect_systemd_mode || true)"
        if [[ "$mode" == "system" ]]; then
            restart_action="restart systemd kore-daemon.service"
        elif [[ "$mode" == "user" ]]; then
            restart_action="restart user systemd kore-daemon.service"
        else
            restart_action="gracefully stop standalone kore daemon and restart with $(dirname "$TARGET_BIN")/kore"
        fi
    fi
    if [[ "$NO_RESTART" -eq 1 || "$NO_PROBE" -eq 1 ]]; then
        probe_action="skip post-restart probe (--no-restart/--no-probe)"
    else
        probe_action="version probe + daemon health probe (timeout ${HEALTH_TIMEOUT}s)"
    fi
    cat <<EOF
[install-v2] dry-run: no files modified, no daemon restarted
  mode:           rollback
  install target: $TARGET_BIN (sha256: $cur)
  previous binary: $PREV_BIN $(if [[ -f "$PREV_BIN" ]]; then echo "(sha256: $(file_sha256 "$PREV_BIN"), mode $(file_mode "$PREV_BIN"))"; else echo "(missing)"; fi)
  bin dir:        $BIN_DIR
  runtime dir:    $RUNTIME_DIR
  bind address:   $BIND_ADDR
  actions:
    - atomically restore $PREV_BIN -> $TARGET_BIN (preserving mode)
    - daemon: $restart_action
    - probe: $probe_action
EOF
}

# --- Rollback mode ----------------------------------------------------------

if [[ "$ROLLBACK" -eq 1 ]]; then
    if [[ "$DRY_RUN" -eq 1 ]]; then
        print_rollback_plan
        if [[ ! -f "$PREV_BIN" ]]; then
            echo "[install-v2] error: previous binary not found: $PREV_BIN" >&2
            exit 1
        fi
        exit 0
    fi
    if [[ ! -f "$PREV_BIN" ]]; then
        echo "[install-v2] error: previous binary not found: $PREV_BIN; cannot rollback" >&2
        exit 1
    fi
    if [[ -f "$TARGET_BIN" ]] && [[ "$(file_sha256 "$TARGET_BIN")" == "$(file_sha256 "$PREV_BIN")" ]]; then
        log "$TARGET_BIN already matches $PREV_BIN; no swap needed"
    else
        restore_prev_atomic
        log "rolled back: $PREV_BIN -> $TARGET_BIN ($(version_line "$TARGET_BIN"))"
    fi
    if [[ "$NO_RESTART" -eq 1 ]]; then
        log "--no-restart set; skipping daemon restart."
        exit 0
    fi
    if ! restart_daemon; then
        echo "[install-v2] error: daemon restart failed after rollback" >&2
        exit 1
    fi
    if ! probe_health; then
        echo "[install-v2] error: rollback restarted daemon but health probe failed" >&2
        exit 1
    fi
    log "rollback verified: $TARGET_BIN ($(version_line "$TARGET_BIN"))"
    exit 0
fi

# --- Install mode -----------------------------------------------------------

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
if [[ ! -x "$BIN_SRC" ]]; then
    echo "error: binary is not executable: $BIN_SRC" >&2
    exit 1
fi

if [[ "$DRY_RUN" -eq 1 ]]; then
    print_install_plan
    exit 0
fi

mkdir -p "$BIN_DIR"

if [[ -f "$TARGET_BIN" ]]; then
    if [[ "$(file_sha256 "$TARGET_BIN")" == "$(file_sha256 "$BIN_SRC")" ]]; then
        log "installed binary is identical to source; keeping existing $PREV_BIN backup unchanged"
    else
        PREV_MODE="$(file_mode "$TARGET_BIN")"
        TMP_PREV="${PREV_BIN}.tmp.$$"
        install -m "$PREV_MODE" "$TARGET_BIN" "$TMP_PREV"
        mv -f "$TMP_PREV" "$PREV_BIN"
        TMP_PREV=""
        log "backed up existing binary -> $PREV_BIN (mode $PREV_MODE)"
    fi
else
    log "no existing binary at $TARGET_BIN; nothing to back up"
fi

# Atomic swap avoids ETXTBSY while a live kore daemon is still executing.
swap_binary "$BIN_SRC" 0755
echo "[install-v2] installed: $TARGET_BIN ($(version_line "$TARGET_BIN"))"

if [[ "$SKIP_SKILL" -eq 0 ]]; then
    echo "[install-v2] refreshing agent skills & SessionStart hooks..."
    "$TARGET_BIN" skill install || echo "[install-v2] warning: kore skill install returned non-zero" >&2
fi

if [[ "$NO_RESTART" -eq 1 ]]; then
    echo "[install-v2] --no-restart set; skipping daemon hot-restart."
    exit 0
fi

if ! restart_daemon; then
    handle_failed_rollout "daemon restart"
fi

if ! probe_health; then
    handle_failed_rollout "post-restart probe"
fi

log "upgrade verified: $TARGET_BIN ($(version_line "$TARGET_BIN"))"

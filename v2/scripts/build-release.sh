#!/usr/bin/env bash
# Build a reproducible, statically linked musl release of the Kore v2 CLI
# (`kore-cli` -> `kore`) and emit a JSON manifest next to the binary.
#
# Host-specific paths are never hardcoded: zig is discovered via $ZIG_BIN or
# PATH, libghostty-vt via LIBGHOSTTY_VT_LIB_DIR / LIBGHOSTTY_VT_MUSL_LIB_DIR,
# pkg-config or (unless --skip-ghostty) built for x86_64-linux-musl by
# v2/scripts/build-libghostty-vt.sh.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
V2_DIR="$(cd "$SCRIPT_DIR/.." && pwd)"
REPO_DIR="$(cd "$V2_DIR/.." && pwd)"
TARGET="x86_64-unknown-linux-musl"
ZIG_TARGET="x86_64-linux-musl"
WEB_HTML_REL="src/kore/workbench/index.html"

OUT_DIR=""
SKIP_GHOSTTY=0
CHECK_REPRO=0
ALLOW_DIRTY=0

log() { echo "[build-release] $*"; }
die() { echo "[build-release] error: $*" >&2; exit 1; }

usage() {
    cat <<'EOF'
Usage: build-release.sh [options]

Build a reproducible static musl `kore` binary and a JSON manifest.

Options:
  --out DIR         Output directory (default: v2/target/release-artifacts/<version>)
  --skip-ghostty    Do not build libghostty-vt; use a prebuilt static archive from
                    LIBGHOSTTY_VT_LIB_DIR, LIBGHOSTTY_VT_MUSL_LIB_DIR or
                    $HOME/.local/lib[/libghostty-vt-musl]
  --allow-dirty     Acknowledge building from a dirty git tree (dirty=true is
                    still recorded in the manifest; without this flag a dirty
                    tree only emits a warning)
  --check-repro     After the release build, rebuild into a fresh temporary
                    CARGO_TARGET_DIR and assert identical sha256 (slow: full
                    second compilation)
  -h, --help        Show this help

Environment:
  ZIG_BIN                        Path to the zig binary (else `zig` on PATH)
  LIBGHOSTTY_VT_LIB_DIR          Directory containing libghostty-vt.a
  LIBGHOSTTY_VT_MUSL_LIB_DIR     Musl-specific libghostty-vt.a directory
  LIBGHOSTTY_VT_VERSION          ghostty version recorded in the manifest (default: 1.1.0)
  LIBGHOSTTY_VT_PREFIX           Build prefix when building libghostty-vt
  SOURCE_DATE_EPOCH              Unix seconds for KORE_BUILD_TIME (default: commit time)
  CARGO_TARGET_DIR               Cargo target directory (default: v2/target)

Determinism:
  KORE_BUILD_COMMIT = git rev-parse HEAD
  KORE_BUILD_DIRTY  = git status --porcelain (recorded as "true"/"false")
  KORE_BUILD_TIME   = SOURCE_DATE_EPOCH or the HEAD commit timestamp (never wall clock)
  KORE_V2_WEB_HTML  = committed src/kore/workbench/index.html (absolute path)
  RUSTFLAGS includes -C strip=symbols and --remap-path-prefix for repo, cargo
  home and target directories.

Manual reproducibility check:
  build-release.sh --out /tmp/rel-a && build-release.sh --out /tmp/rel-b
  cmp /tmp/rel-a/kore /tmp/rel-b/kore   # or compare manifest sha256
  (--check-repro automates this with a fresh CARGO_TARGET_DIR.)
EOF
}

while [[ $# -gt 0 ]]; do
    case "$1" in
        --out)
            [[ $# -ge 2 && -n "$2" ]] || die "--out requires a directory"
            OUT_DIR="$2"; shift 2 ;;
        --out=*)
            OUT_DIR="${1#*=}"
            [[ -n "$OUT_DIR" ]] || die "--out requires a directory"
            shift ;;
        --skip-ghostty) SKIP_GHOSTTY=1; shift ;;
        --allow-dirty)  ALLOW_DIRTY=1; shift ;;
        --check-repro)  CHECK_REPRO=1; shift ;;
        -h|--help)      usage; exit 0 ;;
        *)              echo "error: unknown option: $1" >&2; usage >&2; exit 2 ;;
    esac
done

# --- Toolchain discovery ----------------------------------------------------
CARGO="$(command -v cargo || true)"
[[ -n "$CARGO" ]] || die "cargo not found on PATH"
RUSTC="$(command -v rustc || true)"
[[ -n "$RUSTC" ]] || die "rustc not found on PATH"
RUSTC_VERSION="$("$RUSTC" --version | awk '{print $2}')"
[[ -n "$RUSTC_VERSION" ]] || RUSTC_VERSION="$("$RUSTC" --version)"

if [[ -n "${ZIG_BIN:-}" ]]; then
    ZIG="$ZIG_BIN"
else
    ZIG="$(command -v zig || true)"
fi
[[ -n "$ZIG" && -x "$ZIG" ]] || die "zig not found; set ZIG_BIN=/path/to/zig or add zig to PATH"
ZIG_VERSION="$("$ZIG" version)"

# --- Version ----------------------------------------------------------------
read_workspace_version() {
    local v=""
    if [[ -f "$V2_DIR/Cargo.toml" ]]; then
        v="$(awk '
            /^\[workspace\.package\]/ { insec = 1; next }
            /^\[/ { insec = 0 }
            insec && $1 == "version" {
                gsub(/"/, "", $3);
                print $3;
                exit
            }
        ' "$V2_DIR/Cargo.toml")"
    fi
    if [[ -z "$v" ]]; then
        v="$(sed -n 's/^version *= *"\([^"]*\)".*/\1/p' "$V2_DIR/Cargo.toml" 2>/dev/null | head -1)"
    fi
    [[ -n "$v" ]] || v="0.0.0"
    printf '%s' "$v"
}
CARGO_VERSION="$(read_workspace_version)"

# --- Deterministic source metadata -----------------------------------------
COMMIT="$(git -C "$REPO_DIR" rev-parse HEAD 2>/dev/null || true)"
[[ -n "$COMMIT" ]] || COMMIT="unknown"

DIRTY="false"
if [[ -n "$(git -C "$REPO_DIR" status --porcelain 2>/dev/null || true)" ]]; then
    DIRTY="true"
fi
if [[ "$DIRTY" == "true" ]]; then
    if [[ "$ALLOW_DIRTY" -eq 1 || "${KORE_BUILD_ALLOW_DIRTY:-0}" == "1" ]]; then
        log "building from a dirty tree (--allow-dirty); recording dirty=true (HEAD=$COMMIT)"
    else
        echo "[build-release] warning: working tree has uncommitted changes; recording dirty=true" >&2
    fi
fi

if [[ -n "${SOURCE_DATE_EPOCH:-}" ]]; then
    BUILD_EPOCH="$SOURCE_DATE_EPOCH"
else
    BUILD_EPOCH="$(git -C "$REPO_DIR" show -s --format=%ct HEAD 2>/dev/null || true)"
    [[ -n "$BUILD_EPOCH" ]] || BUILD_EPOCH="0"
fi
[[ "$BUILD_EPOCH" =~ ^[0-9]+$ ]] || die "SOURCE_DATE_EPOCH must be an integer number of seconds, got: $BUILD_EPOCH"
BUILT_AT="$(date -u -d "@$BUILD_EPOCH" +%Y-%m-%dT%H:%M:%SZ)"
[[ -n "$BUILT_AT" ]] || die "failed to format build timestamp from epoch $BUILD_EPOCH"

# --- Committed workbench UI ------------------------------------------------
WEB_HTML="$REPO_DIR/$WEB_HTML_REL"
[[ -f "$WEB_HTML" ]] || die "committed workbench bundle not found: $WEB_HTML"
WEB_HTML="$(cd "$(dirname "$WEB_HTML")" && pwd)/$(basename "$WEB_HTML")"
UI_SHA256="$(sha256sum "$WEB_HTML" | awk '{print $1}')"

if [[ -z "$OUT_DIR" ]]; then
    OUT_DIR="$V2_DIR/target/release-artifacts/$CARGO_VERSION"
fi

# --- Output / target directory resolution ----------------------------------
if [[ -n "${CARGO_TARGET_DIR:-}" ]]; then
    case "$CARGO_TARGET_DIR" in
        /*) TARGET_DIR="$CARGO_TARGET_DIR" ;;
        *)  TARGET_DIR="$V2_DIR/$CARGO_TARGET_DIR" ;;
    esac
else
    TARGET_DIR="$V2_DIR/target"
fi

BUILD_TMP="$(mktemp -d "${TMPDIR:-/tmp}/kore-release-build.XXXXXX")"
REPRO_TARGET_DIR="$BUILD_TMP/repro-target"
cleanup() { rm -rf "$BUILD_TMP"; }
trap cleanup EXIT

WRAP_DIR="$BUILD_TMP/bin"
mkdir -p "$WRAP_DIR"

# --- libghostty-vt resolution ----------------------------------------------
GHOSTTY_VERSION="${LIBGHOSTTY_VT_VERSION:-1.1.0}"
GHOSTTY_LIB_DIR=""
if [[ -n "${LIBGHOSTTY_VT_LIB_DIR:-}" ]]; then
    GHOSTTY_LIB_DIR="$LIBGHOSTTY_VT_LIB_DIR"
elif [[ -n "${LIBGHOSTTY_VT_MUSL_LIB_DIR:-}" ]]; then
    GHOSTTY_LIB_DIR="$LIBGHOSTTY_VT_MUSL_LIB_DIR"
fi

if [[ -z "$GHOSTTY_LIB_DIR" ]]; then
    if [[ "$SKIP_GHOSTTY" -eq 1 ]]; then
        candidates=()
        if [[ -n "${HOME:-}" ]]; then
            candidates+=("$HOME/.local/lib/libghostty-vt-musl" "$HOME/.local/lib")
        fi
        candidates+=("/usr/local/lib")
        for cand in "${candidates[@]}"; do
            if [[ -f "$cand/libghostty-vt.a" ]]; then
                GHOSTTY_LIB_DIR="$cand"
                break
            fi
        done
        [[ -n "$GHOSTTY_LIB_DIR" ]] || die "--skip-ghostty set but no prebuilt libghostty-vt.a was found (set LIBGHOSTTY_VT_LIB_DIR)"
    else
        GHOSTTY_PREFIX="${LIBGHOSTTY_VT_PREFIX:-$V2_DIR/target/libghostty-vt-$TARGET-$GHOSTTY_VERSION}"
        if [[ -f "$GHOSTTY_PREFIX/lib/libghostty-vt.a" ]]; then
            log "reusing libghostty-vt $GHOSTTY_VERSION at $GHOSTTY_PREFIX/lib"
        else
            log "building libghostty-vt $GHOSTTY_VERSION for $ZIG_TARGET -> $GHOSTTY_PREFIX"
            ZIG_BIN="$ZIG" LIBGHOSTTY_VT_VERSION="$GHOSTTY_VERSION" \
                bash "$V2_DIR/scripts/build-libghostty-vt.sh" "$ZIG_TARGET" "$GHOSTTY_PREFIX"
        fi
        GHOSTTY_LIB_DIR="$GHOSTTY_PREFIX/lib"
    fi
fi
[[ -f "$GHOSTTY_LIB_DIR/libghostty-vt.a" ]] || die "libghostty-vt.a not found in $GHOSTTY_LIB_DIR"
GHOSTTY_LIB_DIR="$(cd "$GHOSTTY_LIB_DIR" && pwd)"
export LIBGHOSTTY_VT_LIB_DIR="$GHOSTTY_LIB_DIR"
export LIBGHOSTTY_VT_MUSL_LIB_DIR="$GHOSTTY_LIB_DIR"

# --- Thin zig wrappers (strip rustc's --target args) -----------------------
zig_quoted="$(printf '%q' "$ZIG")"

cat > "$WRAP_DIR/zigcc" <<EOF
#!/usr/bin/env bash
# Generated by v2/scripts/build-release.sh: strip rustc/cargo --target args
# and forward to zig cc with the fixed musl target.
set -euo pipefail
ZIG=$zig_quoted
args=()
skip=0
for a in "\$@"; do
    if [[ "\$skip" -eq 1 ]]; then
        skip=0
        continue
    fi
    case "\$a" in
        --target|-target) skip=1 ;;
        --target=*|-target=*) ;;
        *) args+=("\$a") ;;
    esac
done
exec "\$ZIG" cc -target $ZIG_TARGET \${args[@]+"\${args[@]}"}
EOF

cat > "$WRAP_DIR/zigar" <<EOF
#!/usr/bin/env bash
# Generated by v2/scripts/build-release.sh: forward to zig ar.
set -euo pipefail
ZIG=$zig_quoted
exec "\$ZIG" ar "\$@"
EOF

chmod 0755 "$WRAP_DIR/zigcc" "$WRAP_DIR/zigar"
cp "$WRAP_DIR/zigcc" "$WRAP_DIR/zigld"
chmod 0755 "$WRAP_DIR/zigld"

export CC_x86_64_unknown_linux_musl="$WRAP_DIR/zigcc"
export AR_x86_64_unknown_linux_musl="$WRAP_DIR/zigar"
export CARGO_TARGET_X86_64_UNKNOWN_LINUX_MUSL_LINKER="$WRAP_DIR/zigld"

# --- Deterministic build environment ---------------------------------------
RUSTFLAGS_EXTRA="-C strip=symbols"
add_remap() {
    local from="$1" to="$2"
    [[ -n "$from" ]] || return 0
    case "$from" in
        *" "*) echo "[build-release] warning: skipping remap for path with spaces: $from" >&2; return 0 ;;
    esac
    RUSTFLAGS_EXTRA+=" --remap-path-prefix=${from}=${to}"
}
add_remap "$TARGET_DIR" "/target"
add_remap "$REPRO_TARGET_DIR" "/target"
add_remap "$V2_DIR" "/kore/v2"
add_remap "$REPO_DIR" "/kore"
if [[ -n "${CARGO_HOME:-}" ]]; then
    add_remap "$CARGO_HOME" "/cargo"
fi
if [[ -n "${RUSTFLAGS:-}" ]]; then
    export RUSTFLAGS="${RUSTFLAGS} ${RUSTFLAGS_EXTRA}"
else
    export RUSTFLAGS="${RUSTFLAGS_EXTRA}"
fi

export KORE_BUILD_COMMIT="$COMMIT"
export KORE_BUILD_DIRTY="$DIRTY"
export KORE_BUILD_TIME="$BUILT_AT"
export SOURCE_DATE_EPOCH="$BUILD_EPOCH"
export KORE_V2_WEB_HTML="$WEB_HTML"
export CARGO_TERM_COLOR="${CARGO_TERM_COLOR:-never}"

log "version=$CARGO_VERSION commit=$COMMIT dirty=$DIRTY built_at=$BUILT_AT target=$TARGET"
log "web_html=$WEB_HTML (sha256=$UI_SHA256)"
log "ghostty=$GHOSTTY_VERSION at $GHOSTTY_LIB_DIR"
log "rustc=$RUSTC_VERSION zig=$ZIG_VERSION"
log "zig=$ZIG"

run_cargo_build() {
    local target_dir="$1"
    (
        cd "$V2_DIR"
        CARGO_TARGET_DIR="$target_dir" "$CARGO" rustc \
            --release \
            -p kore-cli \
            --target "$TARGET" \
            --bin kore \
            -- -C link-self-contained=no
    )
}

log "building kore-cli for $TARGET..."
run_cargo_build "$TARGET_DIR"

BIN_BUILT="$TARGET_DIR/$TARGET/release/kore"
[[ -f "$BIN_BUILT" && -x "$BIN_BUILT" ]] || die "expected build artifact not found: $BIN_BUILT"

# --- Assert static ELF ------------------------------------------------------
assert_static_elf() {
    local bin="$1" failed=0 checked=0 desc=""
    if command -v file >/dev/null 2>&1; then
        checked=1
        desc="$(file -b "$bin")"
        if [[ "$desc" != *"statically linked"* ]]; then
            echo "[build-release] error: not statically linked: $desc" >&2
            failed=1
        fi
        if [[ "$desc" == *"interpreter"* ]]; then
            echo "[build-release] error: binary has a dynamic interpreter: $desc" >&2
            failed=1
        fi
    fi
    if command -v readelf >/dev/null 2>&1; then
        checked=1
        if readelf -l "$bin" 2>/dev/null | grep -qE 'INTERP|Requesting program interpreter'; then
            echo "[build-release] error: ELF program headers contain PT_INTERP" >&2
            failed=1
        fi
        if readelf -d "$bin" 2>/dev/null | grep -q '(NEEDED)'; then
            echo "[build-release] error: ELF has dynamic NEEDED entries" >&2
            failed=1
        fi
    fi
    if [[ "$checked" -eq 0 ]]; then
        echo "[build-release] error: neither file nor readelf is available to assert static linking" >&2
        failed=1
    fi
    return "$failed"
}
assert_static_elf "$BIN_BUILT"

# --- Validate the built binary runs without a daemon ------------------------
BIN_VERSION_JSON="$("$BIN_BUILT" version --json 2>/dev/null || true)"
[[ -n "$BIN_VERSION_JSON" ]] || die "built binary failed to run 'version --json'"
BIN_VERSION="$(printf '%s\n' "$BIN_VERSION_JSON" | sed -n 's/.*"kore_version"[[:space:]]*:[[:space:]]*"\([^"]*\)".*/\1/p' | head -1)"
if [[ -z "$BIN_VERSION" ]]; then
    BIN_VERSION="$CARGO_VERSION"
fi
if [[ "$BIN_VERSION" != "$CARGO_VERSION" ]]; then
    echo "[build-release] warning: built binary version ($BIN_VERSION) differs from v2/Cargo.toml ($CARGO_VERSION)" >&2
fi

# --- Emit artifacts ---------------------------------------------------------
mkdir -p "$OUT_DIR"
OUT_DIR="$(cd "$OUT_DIR" && pwd)"
OUT_BIN="$OUT_DIR/kore"
install -m 0755 "$BIN_BUILT" "$OUT_BIN"

SHA256="$(sha256sum "$OUT_BIN" | awk '{print $1}')"
SIZE="$(stat -c '%s' "$OUT_BIN")"

json_escape() {
    printf '%s' "$1" | sed -e 's/\\/\\\\/g' -e 's/"/\\"/g'
}

MANIFEST="$OUT_DIR/manifest.json"
cat > "$MANIFEST" <<EOF
{
  "schema": 1,
  "name": "kore",
  "version": "$(json_escape "$BIN_VERSION")",
  "commit": "$(json_escape "$COMMIT")",
  "dirty": $DIRTY,
  "built_at": "$(json_escape "$BUILT_AT")",
  "source_date_epoch": $BUILD_EPOCH,
  "target": "$TARGET",
  "binary": "kore",
  "sha256": "$SHA256",
  "size": $SIZE,
  "embedded_ui_path": "$(json_escape "$WEB_HTML_REL")",
  "embedded_ui_sha256": "$UI_SHA256",
  "ghostty": {
    "version": "$(json_escape "$GHOSTTY_VERSION")",
    "path": "$(json_escape "$GHOSTTY_LIB_DIR")"
  },
  "rustc": "$(json_escape "$RUSTC_VERSION")",
  "zig": "$(json_escape "$ZIG_VERSION")"
}
EOF

log "emitted binary: $OUT_BIN ($SIZE bytes, sha256=$SHA256)"
log "emitted manifest: $MANIFEST"

# --- Optional reproducibility check ----------------------------------------
if [[ "$CHECK_REPRO" -eq 1 ]]; then
    log "--check-repro: rebuilding into fresh CARGO_TARGET_DIR=$REPRO_TARGET_DIR (full rebuild)"
    run_cargo_build "$REPRO_TARGET_DIR"
    REPRO_BIN="$REPRO_TARGET_DIR/$TARGET/release/kore"
    [[ -f "$REPRO_BIN" ]] || die "repro build artifact not found: $REPRO_BIN"
    REPRO_SHA256="$(sha256sum "$REPRO_BIN" | awk '{print $1}')"
    if [[ "$REPRO_SHA256" == "$SHA256" ]]; then
        log "reproducible: second build sha256 matches ($SHA256)"
    else
        die "non-reproducible build: first=$SHA256 second=$REPRO_SHA256"
    fi
fi

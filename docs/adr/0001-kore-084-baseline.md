# ADR 0001 — Kore 0.8.4 baseline, canonical UI and upgrade rails

- Status: Accepted
- Date: 2026-12-29
- Scope: Kore 0.8.4 (first step of the incremental 0.8.x core + CLI upgrade wave)

## Context

The live product is the Rust workspace under `v2/` (crates `kore-proto`, `kore-vt`,
`kore-pty`, `kore-daemon`, `kore-relay`, `kore-cli`). Before changing runtime behaviour we
need a stable baseline, a reproducible static-musl release build, and explicit decisions on
the long-lived seams that otherwise cause drift:

- Two web workbenches exist (`src/kore/workbench/web` and `v2/web`), while the served daemon
  embedded whichever `dist/index.html` happened to exist and silently fell back to placeholder
  HTML.
- Version labels disagree across artifacts (`v2/Cargo.toml`, web package manifests, Apple
  `MARKETING_VERSION`, `README.md`, `CHANGELOG.md`).
- Two revision namespaces are both reported as `api_revision`: the control handshake uses
  `KORE_API_REVISION = 1` (`kore.control.v2`), while `kore version` prints the Rex
  `API_REVISION = 31`.
- Release/install automation lacks health probes, a previous-binary backup and rollback; the
  repo has no pinned toolchain and no checked-in static-musl build script.
- Production fleets include old kernels and hosts where the account uid is absent from
  `/etc/passwd`; static glibc binaries crash in NSS lookup there, so shipped binaries must be
  static musl and must not add post-4.14 syscalls without a fallback.

## Decisions

1. **Version line stays on 0.8.x.** `0.8.4` is the baseline/build-safety release; subsequent
   steps are `0.8.5` (contract spine + grouped CLI), `0.8.6` (daemon convergence), `0.8.7`
   (hot-path hardening), `0.8.8` (semantic terminal), `0.8.9` (mesh/transport parity), and
   `0.8.10` (canonical workbench + ship/E2E). Single version source: `v2/Cargo.toml`
   (`[workspace.package].version`) mirrored into web manifests, Apple `MARKETING_VERSION`,
   `README.md` badge and `CHANGELOG.md`.
2. **Canonical UI is `src/kore/workbench/web`.** The daemon embeds the committed
   `src/kore/workbench/index.html` by default (`v2/crates/kore-daemon/build.rs`); an explicit
   `KORE_V2_WEB_HTML` path overrides it, and a missing/empty bundle fails the build instead of
   silently serving placeholder HTML. `v2/web` is frozen: its unique capabilities (bilingual
   i18n, PWA assets, profiles/pairing, ACP launcher, BrowserView telemetry) are ported to the
   canonical UI before any deletion is considered.
3. **Wire, shim and snapshot formats stay frozen during 0.8.x.** `kore.control.v2` handshake,
   `!BBHQ` binary frames, `KORESNP1`/`GHOSTSNP` checkpoints, 8 MiB replay, seq/seq_gap
   semantics and the C99 PTY shim IPC/ABI (8-byte header, 40-byte meta, frame IDs) are not
   changed. New methods/fields are additive and negotiated. `object_model.json` schema v1
   remains the authoritative on-disk snapshot so an older binary can roll back.
4. **Revision names are split explicitly.** The control handshake keeps reporting
   `control_api_revision` (`KORE_API_REVISION = 1` today; additive minor revision 2 is gated
   in 0.8.5). Rex compatibility is reported separately as `rex_api_revision` (today
   `API_REVISION = 31`); the legacy `api_revision` key remains temporarily as a documented
   alias. No breaking protocol cut is planned in 0.8.x.
5. **Static-musl release is scripted and deterministic.** `v2/scripts/build-release.sh`
   builds `libghostty-vt` for `x86_64-linux-musl` (unless a lib dir is supplied), builds the
   CLI with `x86_64-unknown-linux-musl`, pins `KORE_V2_WEB_HTML` to the committed
   `src/kore/workbench/index.html`, derives `KORE_BUILD_COMMIT`/`KORE_BUILD_TIME`/
   `KORE_BUILD_DIRTY` deterministically (commit + commit time or `SOURCE_DATE_EPOCH`), strips
   symbols, asserts a static ELF, and emits a JSON manifest with sha256, size, version,
   embedded-UI hash and tool versions. Host-specific library paths are removed; discovery uses
   `LIBGHOSTTY_VT_LIB_DIR`, `ZIG_BIN`/`PATH`, `$HOME/.local/lib` and `pkg-config`.
6. **Baseline before promises.** 0.8.4 changes no CLI/daemon/wire behaviour. It adds golden
   snapshot tests for CLI help/JSON/exit shapes and daemon wire/object-model v1 shapes, plus a
   bounded, isolated `v2/scripts/bench-baseline.sh` whose JSON output lives under
   `v2/docs/baselines/`. Metrics that need new instrumentation (EventBus publish cost, outbox
   drops, fsync latency) are recorded as `null` with a reason rather than guessed.
7. **Rollout order is hub-first, then nodes, with per-node rollback.** `install-v2.sh` backs up
   the current binary to `kore.prev`, supports `--dry-run`, `--rollback` and a bounded
   post-restart health/version probe that restores `kore.prev` on failure. Live immortal PTY
   shims are never restarted or killed; only the daemon binary is swapped. Rollout scripts must
   never print or commit bearer tokens.
8. **Hot state stays host-local.** `KORE_RUNTIME_DIR`, PTY sockets, `object_model.json`,
   checkpoints and workspace undo journals live on local disk, never on network mounts.

## Consequences

- Builds fail loudly if the committed workbench bundle is missing or an explicit override path
  is wrong; `src/kore/workbench/index.html` is the deterministic embed source.
- CI must run the canonical web lint/test/build with a byte-equality check against the
  committed `index.html`, keep the frozen `v2/web` build green during transition, and build a
  static-musl release artifact.
- 0.8.4 deliberately does not fix the stale skill guide, flat help, CLI exit-code split or
  daemon/PTY bottlenecks; those are sequenced in 0.8.5–0.8.10 with the compatibility gates
  (existing commands/aliases remain resolvable; exit-code changes behind
  `KORE_LEGACY_EXIT_CODES=1`; `--json='<json>'` accepted as deprecated alias for one release).

# Kore P0 performance baselines

`v2/scripts/bench-baseline.sh` measures the P0 performance baseline of an
existing `kore` binary in a fully isolated daemon. It writes a single
machine-readable JSON document that later releases (0.8.4+) compare against with
no-regression bands.

The committed reference for the 0.8.4 hardening work is:

- `v2/docs/baselines/baseline-0.8.3-p0.json` — generated from the 0.8.3 release
  binary (`v2/target/release/kore`, commit `0240f7482ba9`, `dirty: false`).

## How to run

From the repository root:

```bash
v2/scripts/bench-baseline.sh \
  --binary v2/target/release/kore \
  --out v2/docs/baselines/baseline-0.8.3-p0.json
```

The script takes about 10 to 20 seconds with default settings. Options:

- `--binary PATH` — binary to measure. Defaults to `v2/target/release/kore`,
  then `v2/target/x86_64-unknown-linux-musl/release/kore`. The binary must
  produce valid JSON from `kore version --json`.
- `--out FILE` — output JSON. Defaults to
  `v2/docs/baselines/baseline-<kore_version>.json`.
- `--latency-runs N` — samples per latency loop (default `20`).
- `--mutation-blocks N` — terminal blocks for the mutation latency proxy
  (default `20`).
- `--soak-blocks N` — terminal blocks for the restart soak (default `15`).
  The JSON section is always named `soak_15_shims`; its fields report the
  actual count.
- `KORE_BENCH_KEEP_TMP=1` — keep the isolated temp root for debugging. The temp
  root contains the isolated daemon's token file, so do not share it.

`meta.rustc` is captured from `rustc --version` when a toolchain is on `PATH`
(with the script's `v2/` directory as cwd so `rust-toolchain.toml` applies).
Export `CARGO_HOME`, `RUSTUP_HOME`, and `PATH` first if needed; otherwise the
field is recorded as `null`.

## Isolation and cleanup

The harness never connects to or signals an existing Kore daemon or runtime
directory (including `/tmp/kore-0`):

- Creates a fresh `mktemp -d` root (mode `0700`) with unique `HOME`,
  `KORE_RUNTIME_DIR`, `XDG_*` directories, and `TMPDIR`.
- Clears `KORE_SERVER`, `KORE_TOKEN`, `KORE_BLOCK`, `KORE_HOST`,
  `KORE_CLIENT`, `KORE_TLS_FP`, and related `KORE_*` routing variables, and
  sets `KORE_ALLOW_ROOT=1` for the isolated daemon.
- Starts the daemon with `--runtime-dir <isolated>` and `--allow-root`. It
  listens on the private `0600` Unix domain socket only; no TCP port is bound.
- Passes `--autostart=false` to every client command so a failed daemon cannot
  silently spawn an untracked daemon.
- On exit (success, failure, or signal), the cleanup trap kills only the daemon
  PID this run spawned and processes whose cmdline, environment, or cwd
  references the run's unique temp root. It then removes the temp root unless
  `KORE_BENCH_KEEP_TMP=1`.
- The isolated daemon writes tokens only inside the temp root and the script
  never prints them.

Output is normalized for diffing: temporary paths are replaced with
placeholders, and session/block IDs and PIDs are omitted. Timestamps and
timings vary naturally between runs.

## Metrics

All fields live in the output JSON. Latency percentiles (`p95_ms`) use linear
interpolation between sorted samples.

### `meta`

Host and binary identity: UTC timestamp, hostname, `uname -srm`, CPU count,
`rustc`, normalized binary path and SHA-256, the full `kore version --json`
object, commit, version, and isolation settings.

### `cli_local_latency`

`N` runs of `kore version --json` (process spawn plus version output, no daemon
connection). Reports `samples_ms`, `median_ms`, `p95_ms`, `min_ms`, `max_ms`,
`mean_ms`, and `failures`.

### `rpc_latency`

`N` runs of `kore ls --json` against the isolated daemon over the private UDS.
Reports the same statistics plus `transport: "unix"`. This includes CLI process
spawn and one local RPC round trip.

### `daemon_rss_kb`

Daemon `VmRSS` in KiB from `/proc/<daemon pid>/status`, sampled after a short
settle delay:

- `startup_kb` — after isolated daemon startup (includes the bootstrap default
  session/block).
- `after_modelstore_blocks_kb` — after the modelstore phase created its
  windows and blocks.
- `after_modelstore_close_kb` — after closing those blocks.
- `after_15_terminals_kb` — after creating the soak terminals and verifying
  their markers.
- `after_15_terminals_closed_kb` — after closing the soak terminals (sampled on
  the restarted daemon).

### `modelstore_write`

`mutation_latency_proxy` records per-mutation CLI round-trip timings for
`session_create`, `window_create`, `block_create`, and `block_close` with
`count`, `total_ms`, `median_ms`, `p95_ms`, `min_ms`, `max_ms`, and
`samples_ms`. Each sample includes local process spawn, the UDS RPC, and for
terminal blocks the PTY shim/shell setup. This is a mutation latency proxy, not
an fsync measurement.

`object_model_json` records whether `<isolated runtime_dir>/object_model.json`
exists and its byte size after mutations and after closing the modelstore
blocks. That file is written with atomic temp-write + fsync + rename on
synchronous/unrevisioned changes and background flushes at revision thresholds,
but direct per-flush/fsync duration and count are not instrumented in 0.8.3.

### `eventbus_publish` and `outbox_drops`

Recorded as `null` fields with a `notes` reason: there is no `/metrics` endpoint
in 0.8.3. Instrumentation is tracked for 0.8.7. Do not treat `null` as zero.

### `soak_15_shims`

Creates 15 detached terminal blocks in a fresh isolated session (after closing
the session's initial block), sends each a unique marker via
`kore send --enter`, and verifies the marker through `kore capture`. It then
performs a process-level hot restart:

1. Sends `SIGTERM` to the isolated daemon PID and waits for exit.
2. Starts a fresh `kore daemon` on the same runtime dir (no new temp dir).
3. Waits until `server.status` succeeds and `block ls` lists all soak block IDs.
4. Verifies the same immortal `kore-pty-shim` PIDs survived, all markers are
   readable, and trimmed text captures are byte-identical before/after.

This mirrors the standalone hot-restart path in `v2/scripts/install-v2.sh`.
`kore server reload` only reloads configuration and does not restart the
daemon process, so it is not used.

Fields:

- `blocks_created`, `markers_written`, `markers_verified_before_restart`,
  `blocks_existing_before_restart`.
- `blocks_existing_after_restart`, `markers_verified_after_restart`.
- `bytes_before_total`, `bytes_after_total`, `bytes_intact`.
- `shims_alive_before_sigterm`, `shims_alive_after_sigterm`,
  `shims_alive_after_restart` (tracked by pre-restart shim PID identity).
- `restart_ms` — SIGTERM sent until `server.status` succeeds and all soak block
  IDs are listed in `block ls`.
- `restart_detail.sigterm_to_exit_ms`, `restart_detail.socket_ready_ms`,
  `restart_detail.sigkill_used`.

### `summary`

`pass` is true only when no phase recorded a failure, all soak markers are
15/15 before and after restart, all 15 blocks exist after restart, and
`bytes_intact` is true. `failures` lists any failed checks,
`phases_completed` lists completed phases, and `unresolved_instrumented_items`
lists metrics blocked on 0.8.7 instrumentation. The script exits `0` on pass
and `1` when failures were recorded (the JSON is still written).

## Instrumentation pending (0.8.7)

These metrics are deliberately `null` in 0.8.3 baselines rather than estimated:

- EventBus publish latency/count (`eventbus_publish`).
- Outbox drops (`outbox_drops`).
- Object-model per-flush/fsync latency and flush counts (`modelstore_write`).

When those counters land in 0.8.7, extend the same JSON keys with measured
medians/p95/counts and start tracking them in regression bands. Until then,
`null` means "not observable", not "zero".

## Comparing future versions

Run the same script with the same options on the same host class and diff the
JSON against `baseline-0.8.3-p0.json`. Proposed no-regression bands for 0.8.4+:

| Metric group | No-regression band |
| --- | --- |
| `cli_local_latency`, `rpc_latency` median/p95 | at most baseline × 1.20 + 2 ms |
| `modelstore_write.mutation_latency_proxy` median/p95 | at most baseline × 1.20 + 5 ms |
| `daemon_rss_kb` samples | at most baseline × 1.15 + 2048 KiB |
| `soak_15_shims.restart_ms` | at most baseline × 1.25 + 25 ms |
| Correctness and soak gates | `failures: []`, CLI/RPC failures 0, 15/15 blocks, 15/15 markers before and after, `bytes_intact: true`, 15 shims alive after SIGTERM/restart, `sigkill_used: false` |

Absolute floors absorb scheduler noise on millisecond-scale metrics and KiB
scale RSS sampling. Compare runs from the same host class (`meta.uname`,
`meta.cpu_count`); cross-host comparisons are informational only. Keep the same
`--latency-runs`, `--mutation-blocks`, and `--soak-blocks` values when comparing
sampled fields.

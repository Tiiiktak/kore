# Developing kore

A change is done when `scripts/ship` (or the full CI gate matrix) is green—not when it merely looks right.

## The Ship Loop

```text
edit on `dev`  ->  git commit  ->  scripts/ship
```

`scripts/ship` runs every gate sequentially and halts on the first failure:

| Gate | Checks | Hard Stop On |
|---|---|---|
| **G0** | Clean git tree, on `dev`, git hooks installed | Dirty working tree |
| **G1** | `tsc -b` + `vite build`; committed `src/kore/workbench/index.html` must match fresh build | Stale or mismatched bundle |
| **G2** | Contract sync (`gen_contracts.py --check`), unit tests, isolated E2E + fault injection, headless browser E2E | Any test or contract failure |
| **G3** | `scripts/leakscan` across the tree and the exact diff to be published | Any finding |
| **G4** | `scripts/deploy`: canary export → isolated probe → atomic symlink swap → live probe → auto-rollback on failure | Canary or live probe failure |
| **G5** | Fast-forward `dev` → `main`, tag new versions matching `src/kore/__init__.py`, push | Non-ancestor `main` or missing `CHANGELOG.md` entry |

Use `--dry-run` to run G0–G3 without deploying or pushing, or `--no-deploy` / `--no-push` to skip G4 / G5.

---

## Engineering Principles

1. **Convergence before branching**: Before adding a new `if/elif` special case, check whether the behavior belongs in a shared wire contract (`src/kore/contracts/schema.py`), capability flag (`ProviderCapabilities`), or provider adapter (`src/kore/providers/`, `src/kore/chat/runtime/`). Run `python3 scripts/gen_contracts.py --check` after any schema edit (regenerate with `python3 scripts/gen_contracts.py`).
2. **Multi-Agent Runtime E2E gate**: Every functional or architectural change must pass real end-to-end tests across multiple runtimes (`claude`, `codex`, `agy`, generic `acp`, and `shell` across `native-pty`, `tmux`, and `structured` backends)—never single-provider mocks alone.
3. **Mutation-check regression tests**: When fixing a bug, run the new regression test against the **pre-fix** code first and watch it fail, then verify it passes with the fix. A test that was never red proves nothing.
4. **Test-backed lessons**: Document production incidents in [docs/LESSONS.md](LESSONS.md) with a `**Test:** path/to/test.py::test_name` pointer. `tests/test_lessons.py` enforces in CI that every entry resolves to a real test function.

---

## Test Layers

| Layer | Location | What It Covers |
|---|---|---|
| **Unit & Contract** | `tests/` (excluding `tests/e2e`) | Wire contracts, C99 `kore-pty-shim` & `ShimTransport`, `VtEngine`, `VtStore`, `WsOutbox`, `SessionBinder`, 6-group multiplexer CLI, `ReverseAgentHub`, `DevicePolicy`, file sandbox, registry cache, share links, `leakscan`, `test_lessons.py` |
| **Isolated E2E & Fault Injection** | `tests/e2e/` | Spawns a real workbench server on an OS-allocated port (`bind(0)`) with throwaway `HOME` / `KORE_STATE_HOME` / `KORE_RUNTIME_DIR`, isolated `PtyDaemon` + private `tmux` server (with `TMUX`/`TMUX_PANE` stripped), and fake agent harnesses. Covers multi-runtime orchestration, HTTP/WS APIs, immortal PTY hot-reload & dormant wake, and fault injection (hung FIFO mount, `SIGSTOP`ed read agent, killed tap, stream caps) |
| **Headless Browser E2E** | `tests/e2e/test_browser.py` | Real Chromium via Playwright: live terminal typing, split-pane layout, mobile viewport, and subpath reverse-proxy verification |
| **Canary Smoke** | `tests/e2e/test_canary.py` | Runs against the exact `git archive` export inside `scripts/deploy` before cutting live traffic over |

Run commands:

```bash
# Fast backend suite
python3 scripts/gen_contracts.py --check
python3 -m pytest -q tests --ignore=tests/e2e

# Isolated E2E + multi-runtime + fault injection
python3 -m pytest -q tests/e2e --ignore=tests/e2e/test_browser.py

# Frontend lint & single-file bundle
cd src/kore/workbench/web && npm run lint && npm run build
command cp -f dist/index.html ../index.html
```

---

## Leak Prevention (`scripts/leakscan`)

`scripts/leakscan` runs in `pre-commit` (`--staged`), `pre-push` (`--push`), `scripts/ship`, and CI (`--tree HEAD --no-local`). It blocks private IPv4 ranges, `user:pass@` URLs, local home and network-mount paths, private-key blocks, and token literals.

- **Environment-specific words** (company, host, or user names) belong only in an untracked local file: `~/.config/kore/leak-patterns`, `$KORE_LEAK_PATTERNS`, or `.git/leakscan.local` (one regex per line).
- **Allowlisted placeholders** (such as `10.0.0.x` documentation IPs) live in `scripts/leakscan.allow` with a mandatory reason column.
- **Test fixtures** construct synthetic sensitive values dynamically at runtime so tracked test files stay clean.

---

## Canary Deploy, Hot-Reload & Release

### Local Production Deploy (`scripts/deploy`)

`scripts/deploy` exports the committed tree via `git archive` (never dirty working-copy files), verifies it as a throwaway canary on a spare port with all `KORE_*` / `WB_*` env vars scrubbed, atomically repoints the `current` symlink, restarts the workbench server, and hot-reloads `PtyDaemon` in place (`kore daemon reload`) so live `kore-pty-shim` terminal sessions continue running with zero interruption. On any probe failure it automatically rolls back to the previous revision (`scripts/deploy --rollback` also restores manually).

### Cutting a Public GitHub Release

1. Update `__version__` in `src/kore/__init__.py` and add a matching `## [X.Y.Z] — YYYY-MM-DD` section to `CHANGELOG.md`.
2. Ensure `scripts/gen_contracts.py --check`, frontend build (`index.html`), full test suites, and `python3 scripts/leakscan --tree HEAD --no-local` all pass.
3. Fast-forward `main` and push tag `vX.Y.Z`:
   ```bash
   git tag vX.Y.Z && git push origin main vX.Y.Z
   ```
   `.github/workflows/release.yml` verifies the tag matches `src/kore/__init__.py`, builds the wheel + sdist via `uv build`, and attaches them to the GitHub Release.

---

## Operational Lessons Learned

Distilled from production incidents (see [docs/LESSONS.md](LESSONS.md) for the test-enforced registry):

- **Never put hot reads or hot writes on NFS/GPFS**: Any file read on a poll path is hot, regardless of name. Keep `KORE_RUNTIME_DIR` (sockets, `VtStore`, SQLite, logs, hook state) on host-local SSD, and serve durable state (`sessions.json`) from memory with off-thread refresh bounded by an age limit so a wedged mount never freezes the server or locks out recovery.
- **Fail closed on security config**: Deny lists (`KORE_FS_DENY`), root lists (`KORE_FS_ROOTS`), and `/etc/kore/device-policy.json[c]` must refuse to operate on malformed, relative, symlinked, or group/world-writable inputs—never silently drop bad entries.
- **Scope widened sandboxes to all deny rules**: Secret directories (`.ssh`, `.aws`, `.gnupg`, `.kore`) are denied independent of which root (`$HOME`, `cwd_roots`, `KORE_FS_ROOTS`) they appear under.
- **Never infer session death from server-wide events**: End a tmux stream only on `%exit`, never on `%unlinked-window-close`, and always log a timestamped server-side reason for every automatic reconnect.
- **Test hygiene**: Bypass roster caches (`roster?force=1`) when asserting fresh engine state, ask the OS for free ports (`bind(0)`), strip `TMUX`/`TMUX_PANE` in isolated tmux tests, scrub `KORE_*`/`WB_*` in canary environments, and use `command cp -f` in scripts where `cp` may be aliased.

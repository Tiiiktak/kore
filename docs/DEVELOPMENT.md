# Developing kore

One rule: **a change is done when `scripts/ship` is green** — not when it looks right.

## The loop

```
edit on `dev`  →  git commit  →  scripts/ship
```

`ship` runs every gate and stops at the first failure. No prompts, no manual steps.

| Gate | What | Hard stop on |
|------|------|--------------|
| G0 | clean tree, on `dev`, hooks installed | dirty tree |
| G1 | `tsc` + `vite build`; committed `index.html` must equal a fresh build | stale bundle |
| G2 | unit tests; e2e + fault injection; real-browser e2e | any failure |
| G3 | `leakscan` over the tree, and over exactly what the push would publish | any finding |
| G4 | `scripts/deploy`: canary → atomic switch → live probe → auto-rollback | canary or probe fails |
| G5 | `dev` → `main` fast-forward, tag if the version is new, push | non-ancestor main, missing changelog |

Deploy runs **before** publish, so the public branch is never ahead of what was proven live.
`--dry-run` runs G0–G3 only. `--no-deploy` / `--no-push` skip G4 / G5.

## Engineering principles (design before coding)

1. **Convergence before branching**: Before writing a feature or bug fix, ask whether the change really warrants a new conditional branch or provider special-case, or whether a small refactor can converge it into a unified model, wire contract (`src/kore/contracts/schema.py`), capability declaration (`ProviderCapabilities`), or runtime adapter (`src/kore/providers/`, `src/kore/chat/runtime/`). Modular boundaries and capability-driven dispatch beat accumulated `if/elif` patches every time.
2. **Multi-Agent Runtime E2E gate**: Every functional or architectural change must be verified end-to-end across **multiple agent runtimes** — covering `claude`, `codex`, `agy`, generic `acp`, and `shell` across `structured`, `tmux`, and `native-pty` runtimes (`tests/e2e/test_architecture_e2e.py`, `tests/e2e/test_board_api.py`, and harness parity suites). Single-provider checks or mock-only tests are insufficient.

## Test layers

- `tests/` — unit: routing, fs sandbox, registry cache, shares, leak gate, lessons. Seconds.
- `tests/e2e/` — a real board on a spare port, its own `HOME` / state / runtime dir, a private
  tmux server and a fake `claude` (`sandbox.py`). It never touches the live board. Covers the
  HTTP/WS surface, the file sandbox, share-link scoping, and **fault injection**: a hung state
  mount (FIFO), a wedged read agent (SIGSTOP), a killed tap, a killed session, the stream cap.
- `tests/e2e/test_browser.py` — real Chrome: open a terminal, type, see it land in tmux, and the
  board behind a prefix-stripping reverse proxy. Skipped when no browser is installed.
- `tests/e2e/test_canary.py` — what `deploy` runs against the exact exported build.

## Writing a regression test (the part people skip)

1. Reproduce the failure in a test.
2. **Run it against the pre-fix code and watch it fail.** Swap the old file in, run, swap back.
   In this repo that caught two tests that passed against the bug they were written for (a 20 s
   response cache sat in front of the code; an unregistered session meant the file was never
   opened).
3. Fix. See it pass.
4. Add the incident to `docs/LESSONS.md` with a `Test:` line. `tests/test_lessons.py` fails if
   the line does not resolve to a real test.

## Never leak (leakscan)

`scripts/leakscan` runs in `pre-commit` (staged lines), `pre-push` (the tree diff to the remote
plus commit author/committer/message) and CI (`--tree`). It blocks private IPs, `user:pass@`
URLs, home and mount paths, token shapes and private-key blocks.

- Words that identify **your** environment (company, host and user names) cannot be in a tracked
  file — that would be the leak. Put one regex per line in `~/.config/kore/leak-patterns` (or
  `$KORE_LEAK_PATTERNS`, or `.git/leakscan.local`). Without it the scan warns loudly.
- A placeholder that must stay (e.g. a documentation IP) goes in `scripts/leakscan.allow` with a
  **mandatory reason**; a line without one is ignored.
- Test fixtures build fake sensitive values at runtime (`".".join([...])`) so the test file
  itself stays clean.
- Proxy credentials are read at run time by `ship` from the proxy skill and handed only to
  `git push`; they are never written to the repo, hooks, git config or logs.
- Tracked history is append-only here: scrubbing fixes new commits; rewriting published history
  and force-pushing is a human decision, never automated.

## Deploying

`scripts/deploy` exports the committed tree (`git archive`, never the working copy), boots it as
a **canary** on a spare port with throwaway state and runs `test_canary.py`, then repoints the
`current` symlink atomically, restarts the live board and probes `/api/health` and a forced
roster. On any failure it repoints to the previous version and restarts again. The last four
versions are kept; `scripts/deploy --rollback` goes back one.
Run the board from local disk, not a network mount — `kore doctor` checks.

## Gotchas learned the hard way

- `roster?force=1` bypasses a 20 s cache; without it e2e tests may never reach the engine.
- `cp` may be aliased to interactive here: use `command cp -f`.
- A canary must run with every `KORE_*` / `WB_*` / `RSI_*` variable scrubbed, or the "throwaway"
  board points at the real state.
- Do not use a port-range guess for a test board: ask the OS (`bind(0)`) — a busy host can have
  a service on any "unused" port.

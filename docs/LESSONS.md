# Lessons

Every production incident or near-miss gets one entry here **and a regression test that
fails without the fix**. `tests/test_lessons.py` enforces it: an entry whose `Test:` line
does not resolve to a real test function fails CI. A lesson with no test is an anecdote.

Format (exactly these fields, one `## ` heading per lesson):

    ## <slug>
    **Symptom:** what the user saw.
    **Cause:** the mechanism, not the blame.
    **Rule:** what to do / never do again.
    **Test:** path/to/test_file.py::test_name

## nfs-hot-read
**Symptom:** sessions flickered out of the board every few minutes; the read agent was
SIGKILLed repeatedly ("read exceeded 20s").
**Cause:** `~/.kore` is on a network mount on some hosts. `sessions.json` was re-opened on
every roster poll; one stalled `open()` parked the resident read agent past its deadline.
An earlier fix moved logs/ledgers off the mount but left this read, filed as "durable, read
rarely" — a claim nobody checked against the call sites.
**Rule:** durable state may live on a network mount only if it is read at start or on change.
A file read on a poll path is hot, whatever its name. Hot reads serve from memory and refresh
off-thread; the caller never waits on the mount.
**Test:** tests/e2e/test_fault_injection.py::test_roster_survives_a_hung_state_mount

## wedged-refresh-never-recovers
**Symptom:** (found in review before it bit) after one hung refresh the registry copy would
never update again, even after the mount healed.
**Cause:** the single-flight guard for the background refresh was released only when the
thread returned; a thread stuck in `open()` never returns, so the slot stayed taken.
**Rule:** any "one at a time" guard around I/O needs an age limit, and a stale holder must not
release its successor's slot.
**Test:** tests/test_registry_cache.py::test_wedged_refresh_is_abandoned_and_later_refresh_recovers

## tap-silent-exit
**Symptom:** terminals "keep disconnecting" and re-attaching; nothing in any log said why.
**Cause:** a tap child that ended sent its reason only to the browser; the server dropped it.
**Rule:** every automatic reconnect must leave a timestamped reason on the server side.
**Test:** tests/e2e/test_fault_injection.py::test_killed_tap_is_reported_and_logged_with_a_reason

## read-agent-wedge
**Symptom:** roster stalls when the resident read agent stops answering.
**Cause:** a stopped/blocked child; the watchdog must replace it without taking the board down.
**Rule:** resident children are replaceable; the board stays up and recovers by itself.
**Test:** tests/e2e/test_fault_injection.py::test_read_agent_is_replaced_after_it_wedges

## cwd-pick-secret-dirs
**Symptom:** (found in review) the new-session directory picker could list `.ssh` / `.aws`
under any `cwd_roots` entry other than the caller's own `$HOME`.
**Cause:** the secret-dir list was built from the caller's home only; a comment claimed the
policy still applied to the wider roots, and no test checked the claim.
**Rule:** when a feature widens a sandbox, test the widened part for every deny rule, and make
the deny rule independent of which root the path is under.
**Test:** tests/test_fs_api.py::test_cwd_pick_still_denies_secrets

## subpath-requests-must-carry-the-prefix
**Symptom:** behind a path-prefix reverse proxy the page loaded but the board was empty.
**Cause:** every request in the app was root-relative.
**Rule:** all URLs the app builds go through one helper that applies the mount prefix.
**Test:** tests/e2e/test_browser.py::test_dashboard_works_behind_a_subpath_proxy

## leak-gate-must-scan-what-leaves
**Symptom:** a proxy host/user and an internal app name reached the public branch in docs
and comments.
**Cause:** nothing scanned outgoing content; the one hook only checked branch names.
**Rule:** the gate scans the thing being published (the diff to the remote, commit metadata,
the built bundle), not the working tree, and its word list of identifying terms is kept out of
the repo — a tracked list of secrets is itself a leak.
**Test:** tests/test_leakscan.py::test_push_scans_the_tree_diff_not_just_commit_messages

## mutation-check-your-tests
**Symptom:** a fault-injection test passed against the code it was written to catch.
**Cause:** the fault never reached the code under test (a 20s response cache sat in front of
it; the "registry" was never registered, so the FIFO was never opened).
**Rule:** after writing a regression test, run it against the pre-fix code and watch it FAIL.
A test that has never been red proves nothing.
**Test:** tests/e2e/test_fault_injection.py::test_roster_survives_a_hung_state_mount

## tap-false-exit
**Symptom:** terminals kept reattaching every minute or two while their session was alive; the
server log showed hundreds of "tmux said %exit — session closed or killed" for live sessions.
**Cause:** the tap treated `%unlinked-window-close` as "my session is gone". tmux sends that to
every control client whenever a window not linked to its session closes anywhere on the server.
**Rule:** end a stream only on the notification that means exactly that (`%exit`). Never infer
death from a server-wide event. And: if you add logging for a mystery, read it the next day —
the 431 log lines already named the culprit.
**Test:** tests/e2e/test_fault_injection.py::test_closing_a_window_in_ANOTHER_session_does_not_end_this_tap

## fs-deny-silent-drop
**Symptom:** (found in review, shipped anyway, fixed in the next release) a mistyped relative
entry in `KORE_FS_DENY` was dropped without a word, leaving the directory fully browsable.
**Cause:** the env parser kept only absolute paths and discarded the rest.
**Rule:** a deny list must fail closed. Never silently ignore part of a security setting; refuse
to operate until it is fixed. And do not merge a known defect with a note to "ask the author".
**Test:** tests/test_fs_api.py::test_relative_entry_in_fs_deny_fails_closed

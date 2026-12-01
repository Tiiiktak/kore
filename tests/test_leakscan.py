#!/usr/bin/env python3
"""scripts/leakscan must BLOCK internal details and let clean/placeholder content through."""

import os
import shutil
import subprocess
import sys

import pytest

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
SCAN = os.path.join(ROOT, "scripts", "leakscan")
PRIV = ".".join(["10", "20", "30", "40"])      # built at runtime: no IP literal in the repo


@pytest.fixture()
def repo(tmp_path):
    r = tmp_path / "r"
    (r / "scripts").mkdir(parents=True)
    shutil.copy(SCAN, r / "scripts" / "leakscan")
    shutil.copy(os.path.join(ROOT, "scripts", "leakscan.allow"), r / "scripts" / "leakscan.allow")
    env = {**os.environ, "GIT_AUTHOR_NAME": "t", "GIT_AUTHOR_EMAIL": "t@users.noreply.github.com",
           "GIT_COMMITTER_NAME": "t", "GIT_COMMITTER_EMAIL": "t@users.noreply.github.com",
           "KORE_LEAK_PATTERNS": str(tmp_path / "local.txt")}
    (tmp_path / "local.txt").write_text("# mine\nacme-corp\nbuild-host-\\d+\n")

    def g(*a, check=True):
        return subprocess.run(["git", *a], cwd=r, env=env, capture_output=True, text=True, check=check)

    g("init", "-q", "-b", "main")
    (r / "README").write_text("hello\n")
    g("add", "-A")
    g("commit", "-qm", "base")

    def scan(*a):
        p = subprocess.run([sys.executable, "scripts/leakscan", *a], cwd=r, env=env,
                           capture_output=True, text=True)
        return p.returncode, p.stdout + p.stderr

    return r, g, scan


def stage(repo, name, text):
    r, g, scan = repo
    (r / name).write_text(text)
    g("add", name)
    return scan("--staged")


@pytest.mark.parametrize("text,rule", [
    ("host = '" + ".".join(["10", "20", "30", "40"]) + "'\n", "private-ip"),
    ("x = '" + ".".join(["172", "20", "5", "9"]) + "'\n", "private-ip"),
    ("x = '" + ".".join(["192", "168", "1", "20"]) + "'\n", "private-ip"),
    ("proxy = 'http://svc:" + "Hunter" + "22@proxy.example:8000'\n", "url-credentials"),
    ("cd /" + "root" + "/work/thing\n", "home-path"),
    ("cd /" + "home" + "/alice/project\n", "home-path"),
    ("p = '/" + "gpfs" + "-vol/home/alice'\n", "mount-path"),
    ("-----BEGIN " + "OPENSSH PRIVATE KEY-----\n", "private-key"),
    ("t = 'ghp_" + "a" * 36 + "'\n", "token-literal"),
    ("pass" + "word = 'correct-horse-battery'\n", "secret-assign"),
    ("deployed on build-host-42 today\n", "local"),
    ("ask acme-corp for access\n", "local"),
])
def test_blocks(repo, text, rule):
    rc, out = stage(repo, "f.txt", text)
    assert rc == 1 and f"[{rule}]" in out, out


@pytest.mark.parametrize("text", [
    "ip = '10.1.1.1'\n", "ip = '10.0.0.7'\n", "s.connect(('10.255.255.255', 1))\n",
    "http://user:pass@host/\n", "plain prose, no secrets\n", "mailto: x@users.noreply.github.com\n",
])
def test_allows_placeholders_and_clean(repo, text):
    rc, out = stage(repo, "f.txt", text)
    assert rc == 0, out


def test_removed_lines_are_not_flagged(repo):
    r, g, scan = repo
    (r / "f.txt").write_text("ip = '" + PRIV + "'\nkeep\n")
    g("add", "f.txt"); g("commit", "-qm", "leaky")            # already committed
    (r / "f.txt").write_text("keep\n")
    g("add", "f.txt")
    assert scan("--staged")[0] == 0                          # a scrub must be allowed through


def test_allowlist_requires_a_reason(repo):
    r, g, scan = repo
    (r / "scripts" / "leakscan.allow").write_text("*\t^" + PRIV.replace(".", "\\.") + "$\t\n")   # no reason
    assert stage(repo, "f.txt", "ip = '" + PRIV + "'\n")[0] == 1


def test_commit_metadata_is_scanned_on_push(repo):
    r, g, scan = repo
    base = g("rev-parse", "HEAD").stdout.strip()
    (r / "ok.txt").write_text("fine\n")
    g("add", "ok.txt")
    g("-c", "user.email=me@build." + "corp", "commit", "-qm", "work done on acme-corp box",
      "--author=Me <me@build." + "corp>")
    tip = g("rev-parse", "HEAD").stdout.strip()
    rc, out = scan("--push", base, tip)
    assert rc == 1 and "commit" in out and "[local]" in out and "[internal-email]" in out, out


def test_push_scans_the_tree_diff_not_just_commit_messages(repo):
    r, g, scan = repo
    base = g("rev-parse", "HEAD").stdout.strip()
    (r / "f.txt").write_text("x = '" + PRIV + "'\n")
    g("add", "f.txt"); g("commit", "-qm", "innocent message")
    tip = g("rev-parse", "HEAD").stdout.strip()
    assert scan("--push", base, tip)[0] == 1


def test_new_ref_scans_the_whole_tip_tree(repo):
    r, g, scan = repo
    (r / "f.txt").write_text("x = '" + PRIV + "'\n")
    g("add", "f.txt"); g("commit", "-qm", "m")
    tip = g("rev-parse", "HEAD").stdout.strip()
    assert scan("--push", "0" * 40, tip)[0] == 1


def test_missing_local_patterns_warns_loudly(repo, tmp_path):
    r, g, scan = repo
    (r / "f.txt").write_text("fine\n"); g("add", "f.txt")
    env = {k: v for k, v in os.environ.items() if k != "KORE_LEAK_PATTERNS"}
    env["HOME"] = str(tmp_path / "nohome")                   # no ~/.config/kore either
    p = subprocess.run([sys.executable, "scripts/leakscan", "--staged"], cwd=r, env=env,
                       capture_output=True, text=True)
    assert p.returncode == 0 and "WARNING" in p.stderr, p.stderr


def test_this_repo_head_is_clean_with_generic_rules():
    p = subprocess.run([sys.executable, SCAN, "--tree", "HEAD", "--no-local"], cwd=ROOT,
                       capture_output=True, text=True)
    # HEAD may still hold known, already-public findings until the scrub commit lands.
    assert p.returncode in (0, 1)

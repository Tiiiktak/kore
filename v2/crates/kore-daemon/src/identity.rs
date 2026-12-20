//! Persistent v2.1 host and node identity (`host_id`, `node_id`, and v2.0 legacy alias).
//!
//! Per `PROTOCOL_V2.md` §"Multi-node federation" & §"Migration step 6":
//! - `host_id` (`HostId`): bare lowercase UUID kept in `$XDG_CONFIG_HOME/kore/host_id`
//!   (default `~/.config/kore/host_id`), created once with exclusive create (`0600`)
//!   so nodes sharing a home filesystem report the same `host_id`.
//! - `node_id` (`NodeId`): bare lowercase UUIDv7 kept in `<runtime_dir>/node_id` (`0600`),
//!   unique per daemon instance on disk.
//! - `legacy_host_name`: the v2.0 `--host-id` / hostname value, preserved as the node's
//!   default host-list label and accepted as an alias of `node_id` wherever a node is named.

use std::fs::{self, OpenOptions};
use std::io::{ErrorKind, Write};
#[cfg(unix)]
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
#[cfg(unix)]
use std::os::unix::io::AsRawFd;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{bail, Context, Result};
use kore_proto::fs_sec::{ensure_private_dir, verify_private_file, write_private_file_new};
use kore_proto::object_model::{format_uuid, uuid_v7, HostId, NodeId};
use uuid::Uuid;

static LAST_UUID_MS: AtomicU64 = AtomicU64::new(0);
static ID_TMP_SEQ: AtomicU64 = AtomicU64::new(1);

/// Mint a fresh UUIDv7 `u128` suitable for `SessionId::from_uuid`, `WindowId`,
/// `BlockId`, `SplitId`, `LayerId`, and `NodeId`.
pub fn mint_uuid_v7() -> u128 {
    let now_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    // Keep timestamps non-decreasing in-process even if wall clock ticks backwards slightly.
    let mut prev = LAST_UUID_MS.load(Ordering::Relaxed);
    let ms = loop {
        let next = now_ms.max(prev);
        match LAST_UUID_MS.compare_exchange_weak(prev, next, Ordering::Relaxed, Ordering::Relaxed) {
            Ok(_) => break next,
            Err(cur) => prev = cur,
        }
    };
    uuid_v7(ms, Uuid::new_v4().as_u128())
}

/// Mint a fresh lowercase hyphenated UUIDv7 string.
pub fn mint_uuid_v7_string() -> String {
    format_uuid(mint_uuid_v7())
}

/// Daemon identity loaded at boot and held immutable for the process lifetime.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NodeIdentity {
    /// Rex-aligned shared-filesystem host UUID (`$XDG_CONFIG_HOME/kore/host_id`).
    pub host_id: HostId,
    /// Per-daemon federation routing UUIDv7 (`<runtime_dir>/node_id`).
    pub node_id: NodeId,
    /// v2.0 `--host-id` / hostname value preserved as default host-list label & alias.
    pub legacy_host_name: String,
}

impl NodeIdentity {
    /// Pure in-memory placeholder identity used by constructors before
    /// `boot_v2_1` installs the authoritative persisted `NodeIdentity` via
    /// `DaemonState::with_v2_1`. Creates zero files on disk.
    pub fn ephemeral(legacy_host_name: String) -> Self {
        Self {
            host_id: HostId(Uuid::new_v4().hyphenated().to_string()),
            node_id: NodeId(mint_uuid_v7_string()),
            legacy_host_name,
        }
    }

    /// Load or create persistent `host_id` and `node_id`.
    ///
    /// When `host_config_dir` is `None`, resolves `$XDG_CONFIG_HOME/kore` →
    /// `$HOME/.config/kore` → `runtime_dir` (fallback when neither env var is set).
    pub fn load_or_init(
        runtime_dir: &Path,
        host_config_dir: Option<&Path>,
        legacy_host_name: String,
    ) -> Result<Self> {
        ensure_private_dir(runtime_dir)
            .with_context(|| format!("verify runtime dir {}", runtime_dir.display()))?;

        let cfg_dir = match host_config_dir {
            Some(p) => p.to_path_buf(),
            None => default_host_config_dir(runtime_dir),
        };
        ensure_owned_config_dir(&cfg_dir)
            .with_context(|| format!("verify host config dir {}", cfg_dir.display()))?;

        let host_id_path = cfg_dir.join("host_id");
        let host_id = HostId(load_or_create_uuid_file(&host_id_path, || {
            Uuid::new_v4().hyphenated().to_string()
        })?);

        let node_id_path = runtime_dir.join("node_id");
        let node_id = NodeId(load_or_create_uuid_file(&node_id_path, mint_uuid_v7_string)?);

        Ok(Self {
            host_id,
            node_id,
            legacy_host_name,
        })
    }

    /// True if `query` names this node by its `node_id` or legacy v2.0 host name.
    pub fn matches_node_or_legacy(&self, query: &str) -> bool {
        let q = query.trim();
        !q.is_empty()
            && (q == self.node_id.0.as_str()
                || (!self.legacy_host_name.is_empty() && q == self.legacy_host_name))
    }
}

fn default_host_config_dir(runtime_dir: &Path) -> PathBuf {
    if let Ok(xdg) = std::env::var("XDG_CONFIG_HOME") {
        let trimmed = xdg.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed).join("kore");
        }
    }
    if let Ok(home) = std::env::var("HOME") {
        let trimmed = home.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed).join(".config").join("kore");
        }
    }
    runtime_dir.to_path_buf()
}

/// Ensure the host config directory (`~/.config/kore`) exists, is not a symlink,
/// and is owned by `euid`. Tolerates pre-existing `0755` `~/.config/kore` created
/// by `kore hosts` while creating new directories with `0700` and enforcing `0600`
/// on `host_id` itself.
fn ensure_owned_config_dir(dir: &Path) -> Result<()> {
    if !dir.exists() {
        fs::create_dir_all(dir)
            .with_context(|| format!("create config dir {}", dir.display()))?;
        #[cfg(unix)]
        let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o700));
    }
    let meta = fs::symlink_metadata(dir)
        .with_context(|| format!("lstat config dir {}", dir.display()))?;
    if meta.file_type().is_symlink() || !meta.is_dir() {
        bail!("config dir {} must be a real directory (not a symlink)", dir.display());
    }
    #[cfg(unix)]
    {
        let euid = unsafe { libc::geteuid() };
        if meta.uid() != euid {
            bail!(
                "config dir {} owned by uid {} (expected {euid})",
                dir.display(),
                meta.uid()
            );
        }
        if (meta.mode() & 0o002) != 0 {
            bail!(
                "config dir {} is world-writable (mode {:o})",
                dir.display(),
                meta.mode() & 0o7777
            );
        }
    }
    Ok(())
}

/// Write `content` to a private `0600` temp file in `path`'s parent directory,
/// fsync it, and publish it into `path` atomically via `hard_link` so a crash
/// can never leave a zero-byte identity file on disk.
fn publish_private_file_atomic_new(path: &Path, content: &[u8]) -> std::io::Result<()> {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let seq = ID_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = parent.join(format!(
        ".{}.tmp.{}.{seq}",
        path.file_name().and_then(|n| n.to_str()).unwrap_or("id"),
        std::process::id()
    ));
    let write_res = (|| -> std::io::Result<()> {
        let mut opts = OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        opts.mode(0o600);
        let mut f = opts.open(&tmp)?;
        f.write_all(content)?;
        f.sync_data()?;
        Ok(())
    })();
    if let Err(e) = write_res {
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }
    let link_res = fs::hard_link(&tmp, path);
    let _ = fs::remove_file(&tmp);
    match link_res {
        Ok(()) => {
            if let Ok(dir) = fs::File::open(parent) {
                let _ = dir.sync_all();
            }
            Ok(())
        }
        Err(e) if e.kind() == ErrorKind::Unsupported => {
            // Take the same advisory lock used by `recover_empty_uuid_file` so
            // a non-atomic fallback writer can never be overwritten mid-write (L4).
            let lock_path = parent.join(format!(
                ".{}.lock",
                path.file_name().and_then(|n| n.to_str()).unwrap_or("id")
            ));
            let mut lock_opts = OpenOptions::new();
            lock_opts.read(true).write(true).create(true);
            #[cfg(unix)]
            lock_opts.mode(0o600).custom_flags(libc::O_NOFOLLOW);
            let _guard = lock_opts.open(&lock_path)?;
            #[cfg(unix)]
            {
                let rc = unsafe { libc::flock(_guard.as_raw_fd(), libc::LOCK_EX) };
                if rc != 0 {
                    return Err(std::io::Error::last_os_error());
                }
            }
            write_private_file_new(path, content)
        }
        Err(e) => Err(e),
    }
}

/// Atomically replace a verified empty identity file (left behind by an older
/// binary crashing between `O_EXCL` create and write) under a short advisory
/// lock so concurrent boots agree on one UUID. Tolerates pre-existing `0755`
/// `~/.config/kore` directories (already verified by `ensure_owned_config_dir`).
fn recover_empty_uuid_file(path: &Path, fresh: &str) -> Result<String> {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let lock_path = parent.join(format!(
        ".{}.lock",
        path.file_name().and_then(|n| n.to_str()).unwrap_or("id")
    ));
    let mut lock_opts = OpenOptions::new();
    lock_opts.read(true).write(true).create(true);
    #[cfg(unix)]
    lock_opts.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    let _guard = lock_opts
        .open(&lock_path)
        .with_context(|| format!("open identity recovery lock {}", lock_path.display()))?;
    #[cfg(unix)]
    {
        let rc = unsafe { libc::flock(_guard.as_raw_fd(), libc::LOCK_EX) };
        if rc != 0 {
            return Err(std::io::Error::last_os_error())
                .with_context(|| format!("flock identity recovery {}", lock_path.display()));
        }
    }
    verify_private_file(path)
        .with_context(|| format!("verify identity file {}", path.display()))?;
    let existing = fs::read_to_string(path)
        .with_context(|| format!("read identity file {}", path.display()))?;
    let trimmed = existing.trim();
    if !trimmed.is_empty() {
        if Uuid::parse_str(trimmed).is_err() {
            bail!(
                "identity file {} contains invalid UUID {:?}",
                path.display(),
                trimmed
            );
        }
        return Ok(trimmed.to_ascii_lowercase());
    }
    let seq = ID_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = parent.join(format!(
        ".{}.recover.{}.{seq}",
        path.file_name().and_then(|n| n.to_str()).unwrap_or("id"),
        std::process::id()
    ));
    let payload = format!("{fresh}\n");
    let res = (|| -> Result<()> {
        let mut opts = OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        opts.mode(0o600);
        let mut f = opts.open(&tmp)?;
        f.write_all(payload.as_bytes())?;
        f.sync_data()?;
        fs::rename(&tmp, path)?;
        if let Ok(dir) = fs::File::open(parent) {
            let _ = dir.sync_all();
        }
        Ok(())
    })();
    if res.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    res?;
    Ok(fresh.to_ascii_lowercase())
}

/// Race-safe exclusive-create (`0600`) loader for a single-line UUID identity file.
fn load_or_create_uuid_file(path: &Path, make_uuid: impl Fn() -> String) -> Result<String> {
    let mut cached_fresh: Option<String> = None;
    if !path.exists() {
        let fresh = make_uuid();
        match publish_private_file_atomic_new(path, format!("{fresh}\n").as_bytes()) {
            Ok(()) => return Ok(fresh),
            Err(e) if e.kind() == ErrorKind::AlreadyExists => {
                // Concurrent first boot on a shared filesystem (e.g. NFS/GPFS host_id):
                // fall through and read the winner's value.
                cached_fresh = Some(fresh);
            }
            Err(e) => {
                return Err(anyhow::Error::new(e)
                    .context(format!("create identity file {}", path.display())));
            }
        }
    }

    for attempt in 0..25 {
        verify_private_file(path)
            .with_context(|| format!("verify identity file {}", path.display()))?;
        let raw = fs::read_to_string(path)
            .with_context(|| format!("read identity file {}", path.display()))?;
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            if Uuid::parse_str(trimmed).is_err() {
                bail!(
                    "identity file {} contains invalid UUID {:?}",
                    path.display(),
                    trimmed
                );
            }
            return Ok(trimmed.to_ascii_lowercase());
        }
        if attempt + 1 < 25 {
            std::thread::sleep(Duration::from_millis(10));
        }
    }
    let fresh = cached_fresh.unwrap_or_else(make_uuid);
    recover_empty_uuid_file(path, &fresh)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identity_persists_separates_host_and_node_ids_and_shares_host_id() {
        let root = std::env::temp_dir().join(format!(
            "kore-id-test-{}-{}",
            std::process::id(),
            &Uuid::new_v4().simple().to_string()[..8]
        ));
        let shared_cfg = root.join("shared-cfg");
        let rt_a = root.join("rt-a");
        let rt_b = root.join("rt-b");

        let a1 = NodeIdentity::load_or_init(&rt_a, Some(&shared_cfg), "node-a".into()).unwrap();
        let a2 = NodeIdentity::load_or_init(&rt_a, Some(&shared_cfg), "node-a".into()).unwrap();
        assert_eq!(a1.host_id, a2.host_id);
        assert_eq!(a1.node_id, a2.node_id);
        assert_ne!(a1.host_id.0.as_str(), a1.node_id.0.as_str());
        assert!(a1.matches_node_or_legacy(&a1.node_id.0));
        assert!(a1.matches_node_or_legacy("node-a"));

        // Second daemon sharing the same config dir gets the SAME host_id but a DISTINCT node_id!
        let b = NodeIdentity::load_or_init(&rt_b, Some(&shared_cfg), "node-b".into()).unwrap();
        assert_eq!(a1.host_id, b.host_id);
        assert_ne!(a1.node_id, b.node_id);

        // Verify files are valid UUIDs and UUIDv7 version nibble == '7' on node_id.
        assert_eq!(Uuid::parse_str(&a1.node_id.0).unwrap().get_version_num(), 7);
        assert!(Uuid::parse_str(&a1.host_id.0).is_ok());

        let _ = fs::remove_dir_all(&root);
    }
}

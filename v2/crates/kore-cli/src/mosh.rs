//! Mosh UDP roaming attach transport for `mosh://` endpoints and `--transport mosh`.
//!
//! Validates local `mosh` availability, configures SSH bootstrap port/identity and
//! UDP port range, and attaches cleanly to a remote Kore terminal block over mosh.

use std::path::PathBuf;
use std::process::Command;

use anyhow::Result;
use kore_proto::endpoint::MoshEndpoint;

use crate::exit::CliExitError;

/// Locate `mosh` executable in `PATH`.
pub fn find_mosh_binary() -> Option<PathBuf> {
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let candidate = dir.join("mosh");
        if candidate.is_file() {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                if let Ok(meta) = std::fs::metadata(&candidate) {
                    if meta.permissions().mode() & 0o111 != 0 {
                        return Some(candidate);
                    }
                }
            }
            #[cfg(not(unix))]
            {
                return Some(candidate);
            }
        }
    }
    None
}

/// Build validated `mosh` CLI arguments for attaching to a remote Kore block (or shell).
pub fn build_mosh_args(
    spec: &MoshEndpoint,
    block_target: Option<&str>,
    remote_kore_bin: &str,
) -> Result<Vec<String>> {
    let mut args = Vec::new();

    if spec.ssh_port.is_some() || spec.identity.is_some() {
        let mut ssh_parts = vec!["ssh".to_string()];
        if let Some(p) = spec.ssh_port {
            ssh_parts.push(format!("-p {p}"));
        }
        if let Some(ref id) = spec.identity {
            if id.contains('\'') || id.chars().any(char::is_control) {
                return Err(CliExitError::usage(format!(
                    "unsafe SSH identity path for mosh --ssh: {id:?}"
                ))
                .into());
            }
            ssh_parts.push(format!("-i '{}'", id));
        }
        args.push(format!("--ssh={}", ssh_parts.join(" ")));
    }

    if let Some(ref udp) = spec.udp_port {
        args.push("-p".to_string());
        args.push(udp.clone());
    }

    args.push("--".to_string());
    args.push(spec.target_spec());

    let effective_block = block_target
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or(spec.block.as_deref());

    if let Some(blk) = effective_block {
        crate::exit::validate_target(blk)?;
        let bin = remote_kore_bin.trim();
        let bin = if bin.is_empty() { "kore" } else { bin };
        args.push(bin.to_string());
        args.push("attach".to_string());
        args.push(blk.to_string());
    }

    Ok(args)
}

/// Attach interactively to a remote Kore block over mosh.
pub fn run_mosh_attach(spec: &MoshEndpoint, block_target: Option<&str>) -> Result<()> {
    let mosh_bin = find_mosh_binary().ok_or_else(|| {
        CliExitError::unreachable(
            "mosh binary not found in PATH; install mosh (e.g. `brew install mosh` or `apt install mosh`) to use mosh:// transport",
        )
    })?;
    let args = build_mosh_args(spec, block_target, "kore")?;
    let status = Command::new(&mosh_bin).args(&args).status().map_err(|e| {
        CliExitError::unreachable(format!("execute {} for {}: {e}", mosh_bin.display(), spec.target_spec()))
    })?;
    if !status.success() {
        let code = status.code().unwrap_or(1);
        return Err(CliExitError {
            code: if code == 255 {
                crate::exit::EXIT_UNREACHABLE
            } else {
                crate::exit::EXIT_RUNTIME
            },
            message: format!("mosh exited with status {code}"),
        }
        .into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use kore_proto::endpoint::KoreEndpointSpec;

    #[test]
    fn builds_mosh_args_with_ssh_bootstrap_udp_range_and_block() {
        let KoreEndpointSpec::Mosh(spec) = KoreEndpointSpec::parse(
            "mosh://bob@192.0.2.20:2222?udp_port=60000:60010&identity=%2Fkeys%2Fid_ed25519",
        )
        .unwrap() else {
            panic!("expected mosh");
        };
        let args = build_mosh_args(&spec, Some("build-pane"), "kore").unwrap();
        assert_eq!(
            args,
            vec![
                "--ssh=ssh -p 2222 -i '/keys/id_ed25519'",
                "-p",
                "60000:60010",
                "--",
                "bob@192.0.2.20",
                "kore",
                "attach",
                "build-pane",
            ]
        );
    }

    #[test]
    fn rejects_control_chars_in_mosh_block_target() {
        let KoreEndpointSpec::Mosh(spec) =
            KoreEndpointSpec::parse("mosh://host.example.test").unwrap()
        else {
            panic!("expected mosh");
        };
        assert!(build_mosh_args(&spec, Some("bad\nblock"), "kore").is_err());
    }
}

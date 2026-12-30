//! `kore shell init [SHELL]` — print shell integration snippets that emit
//! OSC 133 semantic prompt marks (A prompt start, B input start, C command
//! execution start, D;exit command finished) plus OSC 7 cwd reports.
//!
//! Snippets are designed to be `eval`'d repeatedly (or sourced from rc files):
//! each one is guarded by a shell variable, preserves existing prompt hooks,
//! and never overwrites a user's custom prompt content.

use anyhow::Result;
use clap::Subcommand;
use serde_json::{json, Value};

use crate::exit::CliExitError;

/// Shells with a generated integration snippet, in display order.
pub const SUPPORTED_SHELLS: &[&str] = &["sh", "bash", "zsh", "fish"];

#[derive(Subcommand, Debug)]
pub enum ShellAction {
    /// Print the integration snippet for SHELL (omit SHELL to list supported shells)
    Init {
        /// Shell name: sh, bash, zsh, or fish
        #[arg(value_name = "SHELL")]
        shell: Option<String>,
        /// Output the shell list or snippet as JSON
        #[arg(long)]
        json: bool,
    },
}

/// Return the integration snippet for `shell`, or `None` for an unknown shell.
pub fn script_for(shell: &str) -> Option<&'static str> {
    match shell.trim().to_ascii_lowercase().as_str() {
        "sh" | "posix" | "dash" => Some(SH_SCRIPT),
        "bash" => Some(BASH_SCRIPT),
        "zsh" => Some(ZSH_SCRIPT),
        "fish" => Some(FISH_SCRIPT),
        _ => None,
    }
}

/// Resolve the optional SHELL argument. `None` (or whitespace) asks for the
/// supported-shell list; an unknown shell is a usage error (exit 2).
fn resolve_shell(shell: Option<&str>) -> Result<Option<(&'static str, &'static str)>> {
    let Some(raw) = shell.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    let normalized = raw.to_ascii_lowercase();
    match script_for(&normalized) {
        Some(script) => {
            // Report the canonical shell name, not the alias the caller typed.
            let canonical = SUPPORTED_SHELLS
                .iter()
                .copied()
                .find(|name| script_for(name) == Some(script))
                .unwrap_or("sh");
            Ok(Some((canonical, script)))
        }
        None => Err(CliExitError::usage(format!(
            "unknown shell {:?}; supported shells: {}",
            raw,
            SUPPORTED_SHELLS.join(", ")
        ))
        .into()),
    }
}

fn shell_list_json() -> Value {
    json!({ "shells": SUPPORTED_SHELLS })
}

fn shell_script_json(shell: &str, script: &str) -> Value {
    json!({ "shell": shell, "script": script })
}

fn print_shell_list(json: bool) -> Result<()> {
    if json {
        println!("{}", serde_json::to_string_pretty(&shell_list_json())?);
        return Ok(());
    }
    println!("Supported shells: {}", SUPPORTED_SHELLS.join(", "));
    println!();
    println!("Print a shell integration snippet (OSC 133 semantic prompts + OSC 7 cwd):");
    println!("  eval \"$(kore shell init bash)\"   # bash, zsh, or sh");
    println!("  eval \"$(kore shell init zsh)\"");
    println!("  kore shell init fish | source");
    Ok(())
}

/// Run `kore shell init [SHELL] [--json]`.
pub async fn run(shell: Option<String>, json: bool) -> Result<()> {
    match resolve_shell(shell.as_deref())? {
        None => print_shell_list(json),
        Some((name, script)) => {
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&shell_script_json(name, script))?
                );
            } else {
                print!("{script}");
            }
            Ok(())
        }
    }
}

/// POSIX sh integration: `PS1` command substitutions emit OSC 7, `133;A`
/// before the prompt, and `133;B` after it. Pure POSIX sh has no preexec or
/// per-command postexec hook, so command lifecycle marks stay unavailable.
const SH_SCRIPT: &str = r##"# kore shell integration (POSIX sh) — OSC 133 semantic prompts + OSC 7 cwd.
# Safe to evaluate repeatedly: guarded by __KORE_SHELL_INTEGRATION_SH.
#
# POSIX limits: sh has no PROMPT_COMMAND, preexec, or postexec hook. This
# snippet uses PS1 command substitutions to emit OSC 7, 133;A (prompt start)
# before the prompt and 133;B (input start) after it. 133;C (command execution
# start) and 133;D;<exit> (command finished with exit code) cannot be emitted
# portably from POSIX sh; kore falls back to its foreground-idle heuristic for
# prompt waits. Use `kore shell init bash` or `kore shell init zsh` for full
# command records.
if [ -z "${__KORE_SHELL_INTEGRATION_SH:-}" ]; then
  __KORE_SHELL_INTEGRATION_SH=1

  __kore_sh_osc7() {
    printf '\033]7;file://%s%s\007' "${HOSTNAME:-localhost}" "$PWD"
  }

  __kore_sh_prompt_start() {
    __kore_sh_osc7
    printf '\033]133;A\007'
  }

  __kore_sh_prompt_end() {
    printf '\033]133;B\007'
  }

  case "${PS1-}" in
    *'$(__kore_sh_prompt_start)'*) ;;
    *) PS1='$(__kore_sh_prompt_start)'"${PS1-}"'$(__kore_sh_prompt_end)' ;;
  esac
fi
"##;

/// bash integration: `PROMPT_COMMAND` emits `133;D;<exit>` and `133;A` plus
/// OSC 7; `PS1` appends `133;B`; `PS0` emits `133;C` immediately before the
/// typed command runs.
const BASH_SCRIPT: &str = r##"# kore shell integration (bash) — OSC 133 semantic prompts + OSC 7 cwd.
# Safe to evaluate repeatedly: guarded by __KORE_SHELL_INTEGRATION_BASH.
if [ -z "${__KORE_SHELL_INTEGRATION_BASH:-}" ]; then
  __KORE_SHELL_INTEGRATION_BASH=1

  __kore_osc133() {
    printf '\033]133;%s\007' "$1"
  }

  __kore_bash_osc7() {
    local p="${PWD//\%/%25}"
    p="${p// /%20}"
    p="${p//#/%23}"
    p="${p//\?/%3F}"
    printf '\033]7;file://%s%s\007' "${HOSTNAME:-localhost}" "$p"
  }

  # PROMPT_COMMAND runs before each prompt: report the previous command's
  # exit code (133;D), then mark the new prompt start (133;A).
  __kore_bash_prompt() {
    local __kore_status=$?
    __kore_osc133 "D;${__kore_status}"
    __kore_bash_osc7
    __kore_osc133 "A"
    return "$__kore_status"
  }

  # Chain onto an existing PROMPT_COMMAND (string or bash 5.1+ array) instead
  # of replacing it; __kore_bash_prompt runs first so it sees the real $?.
  if declare -p PROMPT_COMMAND 2>/dev/null | grep -q '^declare -a'; then
    __kore_hook_present=0
    for __kore_hook in "${PROMPT_COMMAND[@]}"; do
      if [ "$__kore_hook" = "__kore_bash_prompt" ]; then
        __kore_hook_present=1
      fi
    done
    if [ "$__kore_hook_present" = "0" ]; then
      PROMPT_COMMAND=(__kore_bash_prompt "${PROMPT_COMMAND[@]}")
    fi
    unset __kore_hook_present __kore_hook
  else
    case "${PROMPT_COMMAND-}" in
      *"__kore_bash_prompt"*) ;;
      *) PROMPT_COMMAND="__kore_bash_prompt${PROMPT_COMMAND:+;$PROMPT_COMMAND}" ;;
    esac
  fi

  # Mark the end of the prompt / start of user input. \[...\] keeps readline's
  # cursor accounting correct.
  case "${PS1-}" in
    *"133;B"*) ;;
    *) PS1="${PS1-}\[\e]133;B\a\]" ;;
  esac

  # PS0 is displayed after bash reads a command and before it executes it:
  # the same moment command execution starts (133;C). Emit literal OSC bytes so
  # no readline non-printing markers leak into the terminal stream.
  case "${PS0-}" in
    *"133;C"*) ;;
    *) PS0="$(printf '\033]133;C\007')${PS0-}" ;;
  esac
fi
"##;

/// zsh integration: `precmd` emits `133;D;<exit>`, OSC 7, and `133;A`;
/// `preexec` emits `133;C`; `PROMPT` appends `133;B`.
const ZSH_SCRIPT: &str = r##"# kore shell integration (zsh) — OSC 133 semantic prompts + OSC 7 cwd.
# Safe to evaluate repeatedly: guarded by __KORE_SHELL_INTEGRATION_ZSH.
if [[ -z "${__KORE_SHELL_INTEGRATION_ZSH:-}" ]]; then
  __KORE_SHELL_INTEGRATION_ZSH=1

  __kore_zsh_osc7() {
    printf '\033]7;file://%s%s\007' "${HOST:-localhost}" "${PWD// /%20}"
  }

  # Run before each prompt: previous command finished (133;D), then prompt
  # start (133;A).
  __kore_zsh_precmd() {
    local __kore_status=$?
    printf '\033]133;D;%s\007' "$__kore_status"
    __kore_zsh_osc7
    printf '\033]133;A\007'
    return "$__kore_status"
  }

  # Run after the user presses Enter, before the command executes (133;C).
  __kore_zsh_preexec() {
    printf '\033]133;C\007'
  }

  autoload -Uz add-zsh-hook
  add-zsh-hook precmd __kore_zsh_precmd
  add-zsh-hook preexec __kore_zsh_preexec

  # Append the input-start mark to the prompt without discarding the user's
  # prompt string or hooks. %{...%} marks the OSC bytes as zero-width.
  __kore_zsh_b=$'\033]133;B\007'
  case "${PROMPT-}" in
    *"${__kore_zsh_b}"*) ;;
    *) PROMPT="${PROMPT-}%{${__kore_zsh_b}%}" ;;
  esac
  unset __kore_zsh_b
fi
"##;

/// fish integration: wraps `fish_prompt` (preserving the original) to emit
/// OSC 7, `133;A`, and `133;B`; handles `fish_preexec` (133;C) and
/// `fish_postexec` (133;D;exit) events without clobbering user handlers.
const FISH_SCRIPT: &str = r##"# kore shell integration (fish) — OSC 133 semantic prompts + OSC 7 cwd.
# Safe to evaluate repeatedly: guarded by __KORE_SHELL_INTEGRATION_FISH.
if not set -q __KORE_SHELL_INTEGRATION_FISH
    set -g __KORE_SHELL_INTEGRATION_FISH 1

    # Preserve an existing fish_prompt (user or fish default) and chain to it.
    if not functions -q __kore_orig_fish_prompt
        functions -c fish_prompt __kore_orig_fish_prompt
    end

    function fish_prompt
        printf '\033]7;file://%s%s\007' $hostname (string escape --style=url -- "$PWD")
        printf '\033]133;A\007'
        if functions -q __kore_orig_fish_prompt
            __kore_orig_fish_prompt
        else
            printf '$ '
        end
        printf '\033]133;B\007'
    end

    # fish_preexec event: the command is about to execute (133;C).
    function __kore_fish_preexec --on-event fish_preexec
        printf '\033]133;C\007'
    end

    # fish_postexec event: the command finished; $status is its exit code.
    function __kore_fish_postexec --on-event fish_postexec
        printf '\033]133;D;%s\007' $status
    end
end
"##;

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::process::{Command, Stdio};

    fn assert_osc133_surface(script: &str, guard: &str) {
        for marker in ["133;A", "133;B", "133;C", "133;D"] {
            assert!(
                script.contains(marker),
                "snippet must mention OSC {marker}:\n{script}"
            );
        }
        assert!(
            script.contains(guard),
            "snippet must be guarded by {guard}:\n{script}"
        );
        assert!(
            script.contains("]7;") || script.contains("7;file://"),
            "snippet should emit OSC 7 cwd:\n{script}"
        );
    }

    #[test]
    fn every_supported_shell_has_a_guarded_osc133_script() {
        assert_eq!(SUPPORTED_SHELLS, &["sh", "bash", "zsh", "fish"]);
        assert_osc133_surface(SH_SCRIPT, "__KORE_SHELL_INTEGRATION_SH");
        assert_osc133_surface(BASH_SCRIPT, "__KORE_SHELL_INTEGRATION_BASH");
        assert_osc133_surface(ZSH_SCRIPT, "__KORE_SHELL_INTEGRATION_ZSH");
        assert_osc133_surface(FISH_SCRIPT, "__KORE_SHELL_INTEGRATION_FISH");
        for shell in SUPPORTED_SHELLS {
            assert!(script_for(shell).is_some(), "missing script for {shell}");
        }
        assert!(SH_SCRIPT.ends_with('\n'));
        assert!(BASH_SCRIPT.ends_with('\n'));
        assert!(ZSH_SCRIPT.ends_with('\n'));
        assert!(FISH_SCRIPT.ends_with('\n'));
    }

    #[test]
    fn shell_specific_hooks_are_chained_not_clobbered() {
        // bash: PROMPT_COMMAND is chained, PS0 emits C, PS1 carries B.
        assert!(BASH_SCRIPT.contains("PROMPT_COMMAND"));
        assert!(BASH_SCRIPT.contains("PROMPT_COMMAND=("));
        assert!(BASH_SCRIPT.contains("__kore_bash_prompt"));
        assert!(BASH_SCRIPT.contains("PS0"));
        assert!(BASH_SCRIPT.contains("PS1"));
        assert!(BASH_SCRIPT.contains("__kore_osc133 \"D;${__kore_status}\""));

        // zsh: precmd/preexec via add-zsh-hook, PROMPT preserved.
        assert!(ZSH_SCRIPT.contains("add-zsh-hook precmd __kore_zsh_precmd"));
        assert!(ZSH_SCRIPT.contains("add-zsh-hook preexec __kore_zsh_preexec"));
        assert!(ZSH_SCRIPT.contains("PROMPT="));

        // fish: fish_prompt is wrapped, preexec/postexec are event handlers.
        assert!(FISH_SCRIPT.contains("functions -c fish_prompt __kore_orig_fish_prompt"));
        assert!(FISH_SCRIPT.contains("--on-event fish_preexec"));
        assert!(FISH_SCRIPT.contains("--on-event fish_postexec"));
        assert!(FISH_SCRIPT.contains("$status"));

        // sh documents the POSIX limitation explicitly.
        assert!(SH_SCRIPT.contains("POSIX"));
        assert!(SH_SCRIPT.contains("PS1"));
    }

    fn syntax_check(shell_bin: &str, flag: &str, script: &str) {
        let mut child = match Command::new(shell_bin)
            .arg(flag)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
        {
            Ok(child) => child,
            // Keep unit tests portable where a shell binary is absent.
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return,
            Err(e) => panic!("spawn {shell_bin}: {e}"),
        };
        child
            .stdin
            .take()
            .expect("stdin")
            .write_all(script.as_bytes())
            .expect("write script");
        let out = child.wait_with_output().expect("wait shell");
        assert!(
            out.status.success(),
            "{shell_bin} {flag} rejected integration script:\n{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    #[test]
    fn sh_and_bash_snippets_pass_shell_syntax_checks() {
        syntax_check("bash", "-n", BASH_SCRIPT);
        syntax_check("sh", "-n", SH_SCRIPT);
        syntax_check("bash", "-n", SH_SCRIPT);
    }

    #[test]
    fn shell_names_normalize_and_unknown_shells_are_usage_errors() {
        assert_eq!(resolve_shell(None).unwrap(), None);
        assert_eq!(resolve_shell(Some("   ")).unwrap(), None);
        let (name, script) = resolve_shell(Some(" BASH ")).unwrap().unwrap();
        assert_eq!(name, "bash");
        assert_eq!(script, BASH_SCRIPT);
        let (name, _) = resolve_shell(Some("dash")).unwrap().unwrap();
        assert_eq!(name, "sh");

        let err = resolve_shell(Some("tcsh")).unwrap_err();
        let ce = err
            .downcast_ref::<CliExitError>()
            .expect("typed usage error");
        assert_eq!(ce.code, crate::exit::EXIT_USAGE);
        assert!(ce.message.contains("unknown shell"));
        assert!(ce.message.contains("bash"));
    }

    #[test]
    fn json_payload_shapes_match_the_contract() {
        let list = shell_list_json();
        assert_eq!(list, json!({ "shells": ["sh", "bash", "zsh", "fish"] }));
        let one = shell_script_json("bash", BASH_SCRIPT);
        assert_eq!(one["shell"], "bash");
        assert_eq!(one["script"], BASH_SCRIPT);
        assert_eq!(one.as_object().unwrap().len(), 2);
    }
}

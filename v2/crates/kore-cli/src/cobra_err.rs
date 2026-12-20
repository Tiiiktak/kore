//! Cobra/Rex-compatible CLI parse error rewriter and help/usage formatter.
//!
//! Converts clap 4's native error text (which includes `tip:` lines and
//! `For more information, try '--help'.`) into Rex/Cobra's concise error format:
//! - `unknown flag: --foo`
//! - `unknown shorthand flag: 'x' in -x`
//! - `unknown command "foo" for "kore ls"`
//! - `accepts 1 arg(s), received 0`
//! - `invalid argument "purple" for "--color" flag: invalid color mode "purple" (want auto, always, or never)`

use clap::error::{ContextKind, ContextValue, ErrorKind};

use crate::exit::go_quote;

/// Resolve the subcommand path invoked in `args` and return `(cmd_path, usage_line, sub_names)`.
pub fn resolve_invoked_command(
    mut root: clap::Command,
    args: &[String],
) -> (String, String, Vec<String>) {
    root.build();
    let mut sub_path: Vec<String> = Vec::new();
    {
        let mut cur: &clap::Command = &root;
        let mut i = 1usize;
        while i < args.len() {
            let a = &args[i];
            if a == "--" {
                break;
            }
            if a.starts_with('-') {
                // Skip value-taking global flags without `=`.
                if matches!(
                    a.as_str(),
                    "-S" | "--server"
                        | "-C"
                        | "--client"
                        | "-T"
                        | "--token"
                        | "--fp"
                        | "--tls-fingerprint"
                        | "--timeout"
                        | "--color"
                ) {
                    i += 2;
                    continue;
                }
                i += 1;
                continue;
            }
            if let Some(next) = cur.find_subcommand(a) {
                sub_path.push(next.get_name().to_string());
                cur = next;
                i += 1;
                continue;
            }
            break;
        }
    }

    let mut cur: &mut clap::Command = &mut root;
    for name in &sub_path {
        cur = cur
            .find_subcommand_mut(name)
            .expect("validated subcommand exists");
    }
    let usage = cur.render_usage().to_string();
    let usage_line = usage
        .strip_prefix("Usage: ")
        .unwrap_or(&usage)
        .trim()
        .replace("[OPTIONS]", "[flags]");
    let mut path = Vec::with_capacity(1 + sub_path.len());
    path.push("kore".to_string());
    path.extend(sub_path.iter().cloned());
    (path.join(" "), usage_line, sub_path)
}

/// Render long help for a command path, replacing clap's `[OPTIONS]` with Rex's `[flags]`.
pub fn render_help_for_path(mut root: clap::Command, sub_path: &[String]) -> String {
    root.build();
    let mut valid_len = 0usize;
    {
        let mut cur: &clap::Command = &root;
        for name in sub_path {
            if let Some(next) = cur.find_subcommand(name) {
                valid_len += 1;
                cur = next;
            } else {
                break;
            }
        }
    }
    let mut cur: &mut clap::Command = &mut root;
    for name in &sub_path[..valid_len] {
        cur = cur
            .find_subcommand_mut(name)
            .expect("validated subcommand exists");
    }
    cur.render_long_help()
        .to_string()
        .replace("[OPTIONS]", "[flags]")
}

fn positional_bounds(cmd: &clap::Command) -> (usize, Option<usize>) {
    let mut min_req = 0usize;
    let mut max_allowed: Option<usize> = Some(0);
    for arg in cmd.get_positionals() {
        let range = arg.get_num_args().unwrap_or_else(|| (1..=1).into());
        if arg.is_required_set() {
            min_req += range.min_values();
        }
        max_allowed = match (max_allowed, range.max_values()) {
            (Some(acc), m) if m < usize::MAX / 2 => acc.checked_add(m),
            _ => None,
        };
    }
    (min_req, max_allowed)
}

fn count_received_positionals(cmd: &clap::Command, args: &[String], sub_depth: usize) -> usize {
    let mut i = 1usize;
    let mut matched_subs = 0usize;
    let mut pos_count = 0usize;
    let mut after_dd = false;

    while i < args.len() {
        let a = &args[i];
        if after_dd {
            pos_count += 1;
            i += 1;
            continue;
        }
        if a == "--" {
            after_dd = true;
            i += 1;
            continue;
        }
        if a.starts_with('-') {
            if a.contains('=') {
                i += 1;
                continue;
            }
            // Check whether this flag takes a value on `cmd` or globally.
            let takes_val = cmd.get_arguments().any(|arg| {
                let matches_long = a
                    .strip_prefix("--")
                    .is_some_and(|l| arg.get_long() == Some(l));
                let matches_short = a
                    .strip_prefix('-')
                    .filter(|s| s.len() == 1)
                    .and_then(|s| s.chars().next())
                    .is_some_and(|c| arg.get_short() == Some(c));
                (matches_long || matches_short) && arg.get_action().takes_values()
            });
            i += if takes_val { 2 } else { 1 };
            continue;
        }
        if matched_subs < sub_depth {
            matched_subs += 1;
            i += 1;
            continue;
        }
        pos_count += 1;
        i += 1;
    }
    pos_count
}

fn extract_flag_name(raw_arg: &str) -> String {
    // Clap reports InvalidArg like `--color <COLOR>` or `-s, --session <SESSION>`.
    for tok in raw_arg.split_whitespace() {
        let clean = tok.trim_end_matches(',');
        if clean.starts_with("--") {
            return clean.split('=').next().unwrap_or(clean).to_string();
        }
    }
    for tok in raw_arg.split_whitespace() {
        let clean = tok.trim_end_matches(',');
        if clean.starts_with('-') {
            return clean.to_string();
        }
    }
    raw_arg.trim().to_string()
}

/// Convert a clap `Error` into Cobra/Rex's exact error message body (without `Error:` prefix
/// and without usage block or clap `tip:` / `For more information` tails).
pub fn format_clap_error_cobra(
    e: &clap::Error,
    mut root: clap::Command,
    raw_args: &[String],
) -> String {
    root.build();
    let (cmd_path, _, sub_path) = resolve_invoked_command(root.clone(), raw_args);
    let mut target_cmd: &clap::Command = &root;
    for name in &sub_path {
        if let Some(next) = target_cmd.find_subcommand(name) {
            target_cmd = next;
        }
    }

    match e.kind() {
        ErrorKind::InvalidSubcommand => {
            let bad = match e.get(ContextKind::InvalidSubcommand) {
                Some(ContextValue::String(s)) => s.as_str(),
                _ => "",
            };
            format!("unknown command {} for {}", go_quote(bad), go_quote(&cmd_path))
        }
        ErrorKind::UnknownArgument => {
            let bad = match e.get(ContextKind::InvalidArg) {
                Some(ContextValue::String(s)) => s.as_str(),
                _ => "",
            };
            if let Some(rest) = bad.strip_prefix("--") {
                let flag = rest.split('=').next().unwrap_or(rest);
                format!("unknown flag: --{flag}")
            } else if let Some(rest) = bad.strip_prefix('-') {
                let ch = rest.chars().next().unwrap_or('?');
                format!("unknown shorthand flag: '{ch}' in {bad}")
            } else {
                let (_, max_pos) = positional_bounds(target_cmd);
                let received = count_received_positionals(target_cmd, raw_args, sub_path.len());
                match max_pos {
                    Some(0) => format!(
                        "unknown command {} for {}",
                        go_quote(bad),
                        go_quote(&cmd_path)
                    ),
                    Some(max) => format!("accepts at most {max} arg(s), received {received}"),
                    None => format!(
                        "unknown command {} for {}",
                        go_quote(bad),
                        go_quote(&cmd_path)
                    ),
                }
            }
        }
        ErrorKind::TooManyValues => {
            let (_, max_pos) = positional_bounds(target_cmd);
            let received = count_received_positionals(target_cmd, raw_args, sub_path.len());
            if let Some(max) = max_pos {
                format!("accepts at most {max} arg(s), received {received}")
            } else {
                format!("too many arguments (received {received})")
            }
        }
        ErrorKind::MissingRequiredArgument => {
            if cmd_path == "kore run" {
                return "command is required after --".to_string();
            }
            let (min_req, max_allowed) = positional_bounds(target_cmd);
            let received = count_received_positionals(target_cmd, raw_args, sub_path.len());
            if min_req > 0 {
                if max_allowed == Some(min_req) {
                    format!("accepts {min_req} arg(s), received {received}")
                } else {
                    format!("requires at least {min_req} arg(s), only received {received}")
                }
            } else {
                // Missing required flag
                if let Some(ContextValue::Strings(list)) = e.get(ContextKind::InvalidArg) {
                    let flags = list.join(", ");
                    format!("required flag(s) {flags} not set")
                } else {
                    "missing required argument".to_string()
                }
            }
        }
        ErrorKind::InvalidValue | ErrorKind::ValueValidation => {
            let arg_raw = match e.get(ContextKind::InvalidArg) {
                Some(ContextValue::String(s)) => s.as_str(),
                _ => "",
            };
            let val = match e.get(ContextKind::InvalidValue) {
                Some(ContextValue::String(s)) => s.as_str(),
                _ => "",
            };
            let flag = extract_flag_name(arg_raw);
            if flag == "--color" {
                return format!(
                    "invalid argument {} for \"--color\" flag: invalid color mode {} (want auto, always, or never)",
                    go_quote(val),
                    go_quote(val)
                );
            }
            if flag == "--format" {
                return format!(
                    "invalid format {}: want text, html, or vt",
                    go_quote(val)
                );
            }
            if flag == "--action" {
                return format!(
                    "invalid argument {} for \"--action\" flag: invalid action {} (want press, release, or repeat)",
                    go_quote(val),
                    go_quote(val)
                );
            }
            if let Some(ContextValue::Strings(possible)) = e.get(ContextKind::ValidValue) {
                if !possible.is_empty() {
                    return format!(
                        "invalid argument {} for {} flag: must be one of {}",
                        go_quote(val),
                        go_quote(&flag),
                        possible.join(", ")
                    );
                }
            }
            let raw = e.to_string();
            let first_line = raw
                .lines()
                .next()
                .unwrap_or("")
                .trim()
                .strip_prefix("error: ")
                .unwrap_or("");
            if flag.starts_with('-') {
                format!(
                    "invalid argument {} for {} flag: {}",
                    go_quote(val),
                    go_quote(&flag),
                    first_line
                )
            } else {
                first_line.to_string()
            }
        }
        ErrorKind::TooFewValues | ErrorKind::NoEquals => {
            let arg_raw = match e.get(ContextKind::InvalidArg) {
                Some(ContextValue::String(s)) => s.as_str(),
                _ => "",
            };
            let flag = extract_flag_name(arg_raw);
            format!("flag needs an argument: {flag}")
        }
        _ => {
            let raw = e.to_string();
            let body = raw
                .split("\n\nUsage:")
                .next()
                .unwrap_or(&raw)
                .split("\n\nFor more information")
                .next()
                .unwrap_or(&raw)
                .trim();
            let cleaned: Vec<&str> = body
                .lines()
                .filter(|line| {
                    let t = line.trim_start();
                    !t.starts_with("tip:") && !t.starts_with("For more information")
                })
                .collect();
            let joined = cleaned.join("\n");
            joined.trim().strip_prefix("error: ").unwrap_or(joined.trim()).to_string()
        }
    }
}

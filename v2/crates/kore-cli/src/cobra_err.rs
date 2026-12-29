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
use kore_proto::registry::{cli_command, cli_commands, group_label, group_order, CliCommandSpec};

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
///
/// The root path renders the grouped contract help (see [`render_root_help`]).
/// A top-level command path keeps clap's help and appends the registry's group
/// label and `Examples:` section.
pub fn render_help_for_path(mut root: clap::Command, sub_path: &[String]) -> String {
    if sub_path.is_empty() {
        return render_root_help(root, false);
    }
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
    let mut out = cur
        .render_long_help()
        .to_string()
        .replace("[OPTIONS]", "[flags]");
    if valid_len == 1 {
        if let Some(spec) = cli_command(&sub_path[0]) {
            out.push_str(&format!("\nGroup: {}\n", group_label(spec.group)));
            if !spec.examples.is_empty() {
                out.push_str("\nExamples:\n");
                for example in spec.examples {
                    out.push_str(&format!("  {example}\n"));
                }
            }
        }
    }
    out
}

fn alias_suffix(spec: &CliCommandSpec) -> String {
    match spec.aliases {
        [] => String::new(),
        [one] => format!(" [alias: {one}]"),
        many => format!(" [aliases: {}]", many.join(", ")),
    }
}

fn first_sentence(summary: &str) -> &str {
    summary
        .split_once(". ")
        .map(|(head, _)| head)
        .unwrap_or(summary)
        .trim_end_matches('.')
        .trim()
}

fn concise_global_options(root: &clap::Command) -> Vec<String> {
    let mut opts: Vec<(String, String)> = Vec::new();
    for arg in root.get_arguments() {
        if arg.is_hide_set() || arg.get_id() == "help" {
            continue;
        }
        if arg.get_help_heading() != Some("Global options") {
            continue;
        }
        let mut flag = String::new();
        if let Some(short) = arg.get_short() {
            flag.push_str(&format!("-{short}"));
            if arg.get_long().is_some() {
                flag.push_str(", ");
            }
        }
        if let Some(long) = arg.get_long() {
            flag.push_str(&format!("--{long}"));
        }
        if arg.get_action().takes_values() {
            if let Some(val) = arg.get_value_names().and_then(|v| v.first()) {
                flag.push_str(&format!(" <{val}>"));
            }
        }
        let help = arg
            .get_help()
            .map(|h| h.to_string())
            .unwrap_or_default();
        opts.push((flag, help));
    }
    let width = opts.iter().map(|(f, _)| f.chars().count()).max().unwrap_or(0);
    opts.into_iter()
        .map(|(flag, help)| format!("  {flag:<width$}  {help}").trim_end().to_string())
        .collect()
}

/// Grouped root help driven by `kore_proto::registry` (group order, labels,
/// summaries, aliases), with a concise global-options block. `compact` renders
/// the token-frugal `KORE_AGENT=1` form: one line per command under each group
/// heading and no global-options block.
pub fn render_root_help(mut root: clap::Command, compact: bool) -> String {
    root.build();
    let mut out = String::new();
    if let Some(about) = root
        .get_about()
        .map(|s| s.to_string())
        .filter(|s| !s.is_empty())
    {
        out.push_str(&about);
        out.push_str("\n\n");
    }
    out.push_str("Usage: kore [flags] <COMMAND>\n\n");

    let kore_only = |name: &str| -> bool {
        root.find_subcommand(name)
            .and_then(|c| c.get_about())
            .map(|a| a.to_string().contains("[Kore-only]"))
            .unwrap_or(false)
    };

    if compact {
        out.push_str("Commands:\n");
        for &group in group_order() {
            let cmds: Vec<&CliCommandSpec> = cli_commands()
                .iter()
                .filter(|cmd| cmd.group == group)
                .collect();
            if cmds.is_empty() {
                continue;
            }
            out.push_str(&format!("  {}:\n", group_label(group)));
            for spec in cmds {
                let marker = if kore_only(spec.name) { "[Kore-only] " } else { "" };
                out.push_str(&format!(
                    "    {:<12} {marker}{}\n",
                    spec.name,
                    first_sentence(spec.summary)
                ));
            }
        }
        out.push_str(
            "\nUse `kore <COMMAND> --help` for flags, `kore guide` for workflows, or `kore help --json` for the machine-readable index.\n",
        );
        out.push_str("Use KORE_AGENT=0 or --help for full help. Prefer --json / KORE_OUTPUT=json.\n");
        return out;
    }

    let rows: Vec<(&CliCommandSpec, String, String)> = cli_commands()
        .iter()
        .map(|spec| {
            let label = format!("{}{}", spec.name, alias_suffix(spec));
            let marker = if kore_only(spec.name) { "[Kore-only] " } else { "" };
            (spec, label, format!("{marker}{}", spec.summary))
        })
        .collect();
    let width = rows.iter().map(|(_, label, _)| label.chars().count()).max().unwrap_or(0);

    out.push_str("Commands:\n\n");
    for &group in group_order() {
        let group_rows: Vec<&(&CliCommandSpec, String, String)> =
            rows.iter().filter(|(spec, _, _)| spec.group == group).collect();
        if group_rows.is_empty() {
            continue;
        }
        out.push_str(&format!("{}:\n", group_label(group)));
        for (_, label, summary) in group_rows {
            out.push_str(&format!("  {label:<width$}  {summary}\n"));
        }
        out.push('\n');
    }

    let globals = concise_global_options(&root);
    if !globals.is_empty() {
        out.push_str("Global options:\n");
        for line in globals {
            out.push_str(&line);
            out.push('\n');
        }
        out.push('\n');
    }
    out.push_str("Options:\n  -h, --help  Print help\n");
    out.push_str(
        "\nRun \"kore <COMMAND> --help\" for command flags, or \"kore guide\" for workflows.\n",
    );
    out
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
            if flag == "--format" && cmd_path == "kore capture" {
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

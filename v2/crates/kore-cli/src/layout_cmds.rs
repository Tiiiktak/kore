#![allow(dead_code)]
//! REX-class authoritative split-tree layout CLI commands (`split`, `focus`, `zoom`,
//! `move`, `swap`, `resize`, `layout`).

use anyhow::Result;
use clap::Args;
use serde_json::{json, Value};

use crate::client::KoreClient;
use crate::exit::CliExitError;

#[derive(Args, Debug)]
pub struct SplitArgs {
    /// Split direction: right, down, left, or up
    #[arg(long, default_value = "right")]
    pub dir: String,
    /// Split ratio percentage between 1 and 99 (default 50)
    #[arg(long, default_value_t = 50)]
    pub ratio: i32,
    /// Anchor block ID to split (defaults to focused block)
    #[arg(long)]
    pub target: Option<String>,
    /// [Kore-only] Existing block ID for the new pane (spawns a fresh block if omitted)
    #[arg(long = "new-block")]
    pub new_block: Option<String>,
    /// Working directory when spawning a new block
    #[arg(short = 'd', long)]
    pub cwd: Option<String>,
    /// Name for the newly spawned block
    #[arg(short, long)]
    pub name: Option<String>,
    /// Extra environment variable(s) (`KEY=VAL`, repeatable)
    #[arg(short = 'e', long = "env", value_name = "KEY=VAL")]
    pub env: Vec<String>,
    /// [Kore-only] Target cluster node IP when spawning a new block
    #[arg(long)]
    pub node: Option<String>,
    /// Output JSON
    #[arg(long)]
    pub json: bool,
}

#[derive(Args, Debug)]
pub struct FocusArgs {
    /// Block ID or directional/cycle target (left|right|up|down|next|prev)
    pub target: String,
}

#[derive(Args, Debug)]
pub struct ZoomArgs {
    /// Block ID to toggle zoom on (defaults to focused block)
    pub block: Option<String>,
}

#[derive(Args, Debug)]
pub struct MoveArgs {
    /// Block ID to move
    pub block: String,
    /// Destination anchor block ID
    pub target: String,
    /// Placement direction relative to target: right, down, left, or up
    #[arg(long, default_value = "right")]
    pub dir: String,
}

#[derive(Args, Debug)]
pub struct SwapArgs {
    /// First block ID
    pub block_a: String,
    /// Second block ID
    pub block_b: String,
}

#[derive(Args, Debug)]
pub struct ResizeArgs {
    /// Block ID whose split border to resize (defaults to focused block)
    pub block: Option<String>,
    /// [Kore-only] Direction of the split axis to adjust: right, down, left, or up
    #[arg(long)]
    pub dir: Option<String>,
    /// [Kore-only] Relative ratio adjustment (e.g. 0.05 or -0.05)
    #[arg(long, allow_hyphen_values = true)]
    pub delta: Option<f32>,
    /// [Kore-only] Explicit split ratio percentage between 1 and 99
    #[arg(long)]
    pub ratio: Option<i32>,
}

/// Validate and normalize a split/move/resize direction (CLI usage error -> exit 2).
pub fn validate_dir(raw: &str) -> Result<&'static str> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "right" => Ok("right"),
        "down" => Ok("down"),
        "left" => Ok("left"),
        "up" => Ok("up"),
        other => Err(CliExitError::usage(format!(
            "invalid direction '{other}'; expected right|down|left|up"
        ))
        .into()),
    }
}

/// Validate a Rex-compatible integer percentage split ratio (1..=99) and convert
/// it to a `(0.0, 1.0)` fraction for the daemon (CLI usage error -> exit 2).
pub fn validate_ratio(ratio_pct: i32) -> Result<f32> {
    if !(1..=99).contains(&ratio_pct) {
        return Err(CliExitError::usage("ratio must be between 1 and 99").into());
    }
    Ok(ratio_pct as f32 / 100.0)
}

pub async fn cmd_layout(client: &KoreClient, json_out: bool) -> Result<()> {
    print_layout_response(&client.layout_tree().await?, json_out)
}

pub async fn cmd_split(client: &KoreClient, args: SplitArgs, json_out: bool) -> Result<()> {
    let dir = validate_dir(&args.dir)?;
    let ratio = validate_ratio(args.ratio)?;
    let env_map = crate::commands::parse_env_pairs(&args.env)?;
    let mut body = json!({ "dir": dir, "ratio": ratio });
    if let Some(t) = args.target { body["block_id"] = json!(t); }
    if let Some(nb) = args.new_block { body["new_block_id"] = json!(nb); }
    if let Some(cwd) = args.cwd { body["cwd"] = json!(cwd); }
    if let Some(name) = args.name { body["name"] = json!(name); }
    if !env_map.is_empty() { body["env"] = Value::Object(env_map); }
    let resp = client.layout_split(body, args.node.as_deref()).await?;
    if json_out {
        println!("{}", serde_json::to_string_pretty(&resp)?);
    } else {
        if let Some(id) = resp["block_id"].as_str() { println!("split -> {id}"); }
        println!("{}", format_layout_tree(&resp));
    }
    Ok(())
}

pub async fn cmd_focus(client: &KoreClient, args: FocusArgs, json_out: bool) -> Result<()> {
    let target = args.target.trim();
    if target.is_empty() {
        return Err(CliExitError::usage("focus target cannot be empty").into());
    }
    let resp = client
        .layout_focus(target)
        .await
        .map_err(|e| crate::exit::rewrite_target_error(e, target, "block or window", true))?;
    if json_out {
        println!("{}", serde_json::to_string_pretty(&resp)?);
    } else {
        let focused = resp["focused_block"].as_str()
            .or_else(|| resp["tree"]["focused_block"].as_str())
            .unwrap_or(target);
        println!("focused {focused}");
    }
    Ok(())
}

pub async fn cmd_zoom(client: &KoreClient, args: ZoomArgs, json_out: bool) -> Result<()> {
    let resp = client.layout_zoom(args.block.as_deref()).await?;
    if json_out {
        println!("{}", serde_json::to_string_pretty(&resp)?);
    } else {
        match resp["zoomed_block"].as_str().or_else(|| resp["tree"]["zoomed_block"].as_str()) {
            Some(id) => println!("zoomed {id}"),
            None => println!("unzoomed"),
        }
    }
    Ok(())
}

pub async fn cmd_move(client: &KoreClient, args: MoveArgs, json_out: bool) -> Result<()> {
    let dir = validate_dir(&args.dir)?;
    print_layout_response(&client.layout_move(&args.block, &args.target, dir).await?, json_out)
}

pub async fn cmd_swap(client: &KoreClient, args: SwapArgs, json_out: bool) -> Result<()> {
    print_layout_response(&client.layout_swap(&args.block_a, &args.block_b).await?, json_out)
}

pub async fn cmd_resize(client: &KoreClient, args: ResizeArgs, json_out: bool) -> Result<()> {
    let mut body = json!({});
    if let Some(b) = args.block { body["block_id"] = json!(b); }
    if let Some(ref d) = args.dir { body["dir"] = json!(validate_dir(d)?); }
    if let Some(r) = args.ratio { body["ratio"] = json!(validate_ratio(r)?); }
    if let Some(delta) = args.delta {
        if !delta.is_finite() {
            return Err(CliExitError::usage(format!(
                "invalid delta {delta}; expected a finite number"
            ))
            .into());
        }
        body["delta"] = json!(delta);
    } else if args.ratio.is_none() {
        body["delta"] = json!(0.05_f32);
    }
    print_layout_response(&client.layout_resize(body).await?, json_out)
}

fn print_layout_response(resp: &Value, json_out: bool) -> Result<()> {
    if json_out {
        println!("{}", serde_json::to_string_pretty(resp)?);
    } else {
        println!("{}", format_layout_tree(resp));
    }
    Ok(())
}

/// Pretty-print an authoritative `LayoutTree` (either bare tree or `{ ok, tree }` wrapper).
/// Supports externally tagged (`{"Leaf":...}`) and internally tagged/flat `SplitNode` JSON.
pub fn format_layout_tree(val: &Value) -> String {
    let tree = val.get("tree").filter(|v| v.is_object()).unwrap_or(val);
    let rev = tree["revision"].as_u64().unwrap_or(0);
    let focused = tree["focused_block"].as_str();
    let zoomed = tree["zoomed_block"].as_str();
    let mut out = format!("layout rev={rev} focused={}", focused.unwrap_or("-"));
    if let Some(z) = zoomed { out.push_str(&format!(" zoomed={z}")); }
    match tree.get("root").filter(|r| !r.is_null()) {
        Some(root) => { out.push('\n'); render_node(root, focused, zoomed, "", true, true, &mut out); }
        None => out.push_str("\n(empty)"),
    }
    out
}

fn render_node(
    node: &Value, focused: Option<&str>, zoomed: Option<&str>,
    prefix: &str, is_last: bool, is_root: bool, out: &mut String,
) {
    let branch = if is_root { "" } else if is_last { "└── " } else { "├── " };
    let leaf = node.get("Leaf").or_else(|| node.get("leaf"))
        .or_else(|| node.get("block_id").map(|_| node));
    if let Some(l) = leaf {
        let id = l["block_id"].as_str().unwrap_or("?");
        out.push_str(&format!("{prefix}{branch}{id}"));
        if focused == Some(id) { out.push_str(" *focused"); }
        if zoomed == Some(id) { out.push_str(" [zoomed]"); }
        return;
    }
    let split = node.get("Split").or_else(|| node.get("split")).unwrap_or(node);
    let dir = split["dir"].as_str().unwrap_or("row").to_ascii_lowercase();
    let ratio = split["ratio"].as_f64().unwrap_or(0.5);
    out.push_str(&format!("{prefix}{branch}split({dir} {ratio:.2})"));
    let child_prefix = if is_root { String::new() }
        else if is_last { format!("{prefix}    ") }
        else { format!("{prefix}│   ") };
    if let Some(a) = split.get("a") { out.push('\n'); render_node(a, focused, zoomed, &child_prefix, false, false, out); }
    if let Some(b) = split.get("b") { out.push('\n'); render_node(b, focused, zoomed, &child_prefix, true, false, out); }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validate_dir_and_ratio() {
        use crate::exit::{classify_error, EXIT_USAGE};

        assert_eq!(validate_dir("right").unwrap(), "right");
        assert_eq!(validate_dir("DOWN").unwrap(), "down");
        assert_eq!(validate_dir(" Left ").unwrap(), "left");
        assert_eq!(validate_dir("Up").unwrap(), "up");
        assert_eq!(classify_error(&validate_dir("diagonal").unwrap_err()), EXIT_USAGE);
        assert_eq!(classify_error(&validate_dir("").unwrap_err()), EXIT_USAGE);

        assert!((validate_ratio(50).unwrap() - 0.5).abs() < 1e-6);
        assert!((validate_ratio(1).unwrap() - 0.01).abs() < 1e-6);
        assert!((validate_ratio(99).unwrap() - 0.99).abs() < 1e-6);
        for bad in [0, 100, -5, 101] {
            let err = validate_ratio(bad).unwrap_err();
            assert_eq!(classify_error(&err), EXIT_USAGE, "bad ratio {bad}");
            assert_eq!(err.to_string(), "ratio must be between 1 and 99");
        }
    }

    #[test]
    fn format_layout_tree_renders_nested_and_empty_trees() {
        let ext = json!({
            "ok": true,
            "tree": {
                "revision": 4, "focused_block": "blk-2", "zoomed_block": "blk-2",
                "root": {
                    "Split": {
                        "id": "s1", "dir": "Row", "ratio": 0.5,
                        "a": { "Leaf": { "block_id": "blk-1" } },
                        "b": {
                            "Split": {
                                "id": "s2", "dir": "Col", "ratio": 0.6,
                                "a": { "Leaf": { "block_id": "blk-2" } },
                                "b": { "Leaf": { "block_id": "blk-3" } }
                            }
                        }
                    }
                }
            }
        });
        assert_eq!(
            format_layout_tree(&ext),
            "layout rev=4 focused=blk-2 zoomed=blk-2\nsplit(row 0.50)\n├── blk-1\n└── split(col 0.60)\n    ├── blk-2 *focused [zoomed]\n    └── blk-3"
        );

        let tagged = json!({
            "revision": 1, "focused_block": "a", "zoomed_block": null,
            "root": {
                "type": "split", "id": "sp-1", "dir": "row", "ratio": 0.4,
                "a": { "type": "leaf", "block_id": "a" },
                "b": { "type": "leaf", "block_id": "b" }
            }
        });
        let r2 = format_layout_tree(&tagged);
        assert!(r2.contains("layout rev=1 focused=a\n") && r2.contains("split(row 0.40)"));
        assert!(r2.contains("├── a *focused") && r2.contains("└── b"));

        let empty = json!({ "revision": 0, "root": null, "focused_block": null });
        assert_eq!(format_layout_tree(&empty), "layout rev=0 focused=-\n(empty)");
    }
}

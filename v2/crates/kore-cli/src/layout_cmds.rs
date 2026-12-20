//! `[Kore-only]` authoritative split-tree layout printer (`kore layout`).

use anyhow::Result;
use serde_json::Value;

use crate::client::KoreClient;

pub async fn cmd_layout(client: &KoreClient, json_out: bool) -> Result<()> {
    let resp = client.layout_tree().await?;
    if json_out {
        println!("{}", serde_json::to_string_pretty(&resp)?);
    } else {
        println!("{}", format_layout_tree(&resp));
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
    if let Some(z) = zoomed {
        out.push_str(&format!(" zoomed={z}"));
    }
    match tree.get("root").filter(|r| !r.is_null()) {
        Some(root) => {
            out.push('\n');
            render_node(root, focused, zoomed, "", true, true, &mut out);
        }
        None => out.push_str("\n(empty)"),
    }
    out
}

fn render_node(
    node: &Value,
    focused: Option<&str>,
    zoomed: Option<&str>,
    prefix: &str,
    is_last: bool,
    is_root: bool,
    out: &mut String,
) {
    let branch = if is_root {
        ""
    } else if is_last {
        "└── "
    } else {
        "├── "
    };
    let leaf = node
        .get("Leaf")
        .or_else(|| node.get("leaf"))
        .or_else(|| node.get("block_id").map(|_| node));
    if let Some(l) = leaf {
        let id = l["block_id"].as_str().unwrap_or("?");
        out.push_str(&format!("{prefix}{branch}{id}"));
        if focused == Some(id) {
            out.push_str(" *focused");
        }
        if zoomed == Some(id) {
            out.push_str(" [zoomed]");
        }
        return;
    }
    let split = node
        .get("Split")
        .or_else(|| node.get("split"))
        .unwrap_or(node);
    let dir = split["dir"].as_str().unwrap_or("row").to_ascii_lowercase();
    let ratio = split["ratio"].as_f64().unwrap_or(0.5);
    out.push_str(&format!("{prefix}{branch}split({dir} {ratio:.2})"));
    let child_prefix = if is_root {
        String::new()
    } else if is_last {
        format!("{prefix}    ")
    } else {
        format!("{prefix}│   ")
    };
    if let Some(a) = split.get("a") {
        out.push('\n');
        render_node(a, focused, zoomed, &child_prefix, false, false, out);
    }
    if let Some(b) = split.get("b") {
        out.push('\n');
        render_node(b, focused, zoomed, &child_prefix, true, false, out);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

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

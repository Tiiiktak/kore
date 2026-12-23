//! Roster JSON builders: local block -> session projection and concurrent multi-host peer fan-out.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::time::Duration;

use kore_proto::model::{AgentActivity, BlockInfo, BlockStatus};
use kore_proto::object_model::BlockId;
use kore_proto::APP_VERSION;
use serde_json::{json, Value};

use crate::api::PREFIX;
use crate::server::DaemonState;
use crate::share_store::unix_now;

pub fn block_to_session_json(st: &DaemonState, b: &BlockInfo) -> Value {
    let is_busy = st.pty.is_block_busy(&b.id);
    let prog_status = st.pty.program_status(&b.id);
    let state_str = match b.status {
        BlockStatus::Dormant => "dormant",
        BlockStatus::Exited => "dead",
        BlockStatus::Running => {
            match prog_status.as_ref().map(|p| p.activity.as_str()) {
                Some("blocked" | "error") => "waiting",
                Some("working") => "busy",
                _ => {
                    if let Some(ag) = &b.agent {
                        match ag.activity {
                            AgentActivity::WaitingInput | AgentActivity::Blocked => "waiting",
                            AgentActivity::Working => "busy",
                            _ if is_busy => "busy",
                            _ => "idle",
                        }
                    } else if is_busy {
                        "busy"
                    } else {
                        "idle"
                    }
                }
            }
        }
    };

    let detected_provider = b
        .agent
        .as_ref()
        .map(|a| a.provider.as_str())
        .filter(|p| !p.is_empty())
        .unwrap_or("shell");
    let fg_process = if !b.fg_process.is_empty() {
        b.fg_process.as_str()
    } else if let Some(ag) = &b.agent {
        ag.fg_process.as_str()
    } else {
        "bash"
    };
    let fg_pid = b.fg_pid.or(b.pid);
    let first_prompt = b.agent.as_ref().map(|a| a.first_prompt.as_str()).unwrap_or("");
    let bound_sid = b.agent.as_ref().map(|a| a.session_id.as_str()).unwrap_or("");
    let bound_tp = b.agent.as_ref().map(|a| a.transcript_path.as_str()).unwrap_or("");
    let conf = b
        .agent
        .as_ref()
        .map(|a| a.binding_confidence.as_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("none");

    let cwd_basename = Path::new(&b.cwd)
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or(&b.cwd);
    let agent_title = b
        .agent
        .as_ref()
        .map(|a| a.title.as_str().trim())
        .unwrap_or("");
    let osc_title = clean_meaningful_osc_title(&b.title, &b.name);
    let (generated_title, title_source) = if !b.custom_title.is_empty() {
        (
            b.custom_title.as_str(),
            if b.title_source.is_empty() { "user" } else { b.title_source.as_str() },
        )
    } else if !agent_title.is_empty() {
        (agent_title, "llm")
    } else if !osc_title.is_empty() {
        (osc_title.as_str(), "llm")
    } else if !first_prompt.is_empty() {
        (first_prompt, "first_prompt")
    } else {
        (cwd_basename, "cwd")
    };

    let sess_name = if b.name.starts_with(PREFIX) {
        b.name.clone()
    } else {
        format!("{PREFIX}{}", b.name)
    };
    let summary = st.pty.capture(&b.id, 6, false, true).unwrap_or_default();

    json!({
        "name": sess_name,
        "node_ip": st.self_ip,
        "state": state_str,
        "state_since": b.updated_at,
        "writable": b.status != BlockStatus::Exited,
        "protected": false,
        "is_self": false,
        "cwd": b.cwd,
        "live_cwd": b.cwd,
        "summary": summary,
        "windows": 1,
        "panes": 1,
        "command": fg_process,
        "title": b.title,
        "detected_provider": detected_provider,
        "provider": detected_provider,
        "fg_process": fg_process,
        "fg_pid": fg_pid,
        "bound_session_id": bound_sid,
        "bound_transcript_path": bound_tp,
        "binding_confidence": conf,
        "binding_source": if conf == "none" { "proc_shell" } else { conf },
        "binding_verified": true,
        "first_prompt": first_prompt,
        "generated_title": generated_title,
        "title_source": title_source,
        "entity_id": b.id,
        "runtime": "native-pty",
        "default_view": "terminal",
        "has_transcript": !bound_tp.is_empty(),
        "chat_capable": false,
        "ephemeral": b.ephemeral,
        "dormant": b.status == BlockStatus::Dormant,
        "resume_capable": b.status == BlockStatus::Dormant,
        "program_status": prog_status,
    })
}

pub fn build_local_roster_json(st: &DaemonState) -> Value {
    let blocks = st.pty.list_blocks();
    crate::server::sync_layout_from_blocks(st, &blocks);
    build_local_roster_json_for(st, &blocks)
}

fn build_local_roster_json_for(st: &DaemonState, blocks: &[BlockInfo]) -> Value {
    let model_snap = st.model_store.path().exists().then(|| st.model_store.snapshot());
    let visible_blocks: Vec<&BlockInfo> = blocks
        .iter()
        .filter(|b| {
            if b.status != BlockStatus::Exited {
                return true;
            }
            if b.ephemeral {
                return false;
            }
            // Exited non-ephemeral blocks with default `exit: "close"` have already been
            // removed from `object_model.json`; keep only explicit `keep_open` blocks in roster.
            match model_snap.as_ref() {
                Some(snap) => snap.block(&BlockId::new(&b.id)).is_some(),
                None => true,
            }
        })
        .collect();
    // Detect duplicate display names (e.g., multiple v2.1 blocks named "shell") so roster
    // entries always expose an unambiguous target identifier for WS sub/resize/kill/input.
    let mut name_counts: HashMap<String, usize> = HashMap::new();
    for b in &visible_blocks {
        let sess_name = if b.name.starts_with(PREFIX) {
            b.name.clone()
        } else {
            format!("{PREFIX}{}", b.name)
        };
        *name_counts.entry(sess_name).or_insert(0) += 1;
    }
    let sessions: Vec<Value> = visible_blocks
        .into_iter()
        .map(|b| {
            let mut val = block_to_session_json(st, b);
            if let Some(obj) = val.as_object_mut() {
                let sess_name = obj.get("name").and_then(Value::as_str).unwrap_or("");
                if name_counts.get(sess_name).copied().unwrap_or(0) > 1 {
                    obj.insert("name".into(), json!(b.id));
                }
            }
            val
        })
        .collect();
    let mut labels = st.store.labels();
    if !st.label.is_empty() && !labels.nodes.contains_key(&st.self_ip) {
        labels.nodes.insert(
            st.self_ip.clone(),
            crate::state_store::LabelEntry {
                name: st.label.clone(),
                icon: String::new(),
            },
        );
    }

    let nodes = vec![json!({
        "node_ip": st.self_ip,
        "self": true,
        "hostname": st.hostname,
        "agent_started": st.started_epoch,
        "pid": std::process::id(),
    })];

    json!({
        "ok": true,
        "sessions": sessions,
        "nodes": nodes,
        "prefix": PREFIX,
        "version": APP_VERSION,
        "labels": labels,
        "stale": false,
        "fetched_at": unix_now(),
        "session_count": sessions.len(),
        "unreachable_nodes": [],
    })
}

pub async fn build_cluster_roster_json(st: &DaemonState) -> Value {
    let now = unix_now();
    st.cluster.reap_stale_dynamic_peers(now, 120);
    let peers = st.cluster.list_peers();
    let expected_revision = st
        .layout_tree
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .revision;

    let st_local = st.clone();
    let (mut base, local_blocks) = tokio::task::spawn_blocking(move || {
        let blocks = st_local.pty.list_blocks();
        crate::server::sync_layout_from_blocks(&st_local, &blocks);
        let json = build_local_roster_json_for(&st_local, &blocks);
        (json, blocks)
    })
    .await
    .unwrap_or_else(|_| {
        (
            json!({ "ok": true, "sessions": [], "nodes": [], "prefix": PREFIX }),
            Vec::new(),
        )
    });

    if peers.is_empty() {
        return base;
    }

    // Re-read revision after our own local sync so only *external* concurrent
    // layout mutations (e.g. a concurrent split) skip cluster pruning.
    let revision_after_local = st
        .layout_tree
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .revision;
    let sync_rev = if revision_after_local == expected_revision {
        expected_revision
    } else {
        revision_after_local
    };

    let mut handles = Vec::with_capacity(peers.len());
    for peer in peers {
        let http = st.cluster.http().clone();
        handles.push(tokio::spawn(async move {
            let url = format!("{}/api/v2/roster?local=1", peer.base_url);
            let mut rb = http.get(&url).timeout(Duration::from_millis(1800));
            if !peer.token.is_empty() {
                rb = rb.bearer_auth(&peer.token);
            }
            let res = rb.send().await.ok().and_then(|r| r.status().is_success().then_some(r));
            let val = match res {
                Some(r) => r.json::<Value>().await.ok(),
                None => None,
            };
            (peer, val)
        }));
    }

    let mut unreachable = Vec::new();
    let mut healthy_remote_by_peer: HashMap<String, HashSet<String>> = HashMap::new();
    let mut all_peers_healthy = true;
    for h in handles {
        let Ok((peer, opt_val)) = h.await else {
            all_peers_healthy = false;
            continue;
        };
        let Some(pv) = opt_val.filter(|v| v["ok"] == true && v["sessions"].is_array()) else {
            unreachable.push(peer.node_ip.clone());
            all_peers_healthy = false;
            continue;
        };
        if let Some(p_nodes) = pv["nodes"].as_array() {
            if let Some(dst_nodes) = base["nodes"].as_array_mut() {
                for n in p_nodes {
                    let mut n_copy = n.clone();
                    if let Some(obj) = n_copy.as_object_mut() {
                        obj.insert("self".into(), json!(false));
                    }
                    dst_nodes.push(n_copy);
                }
            }
        }
        let mut peer_live = HashSet::new();
        if let Some(p_sess) = pv["sessions"].as_array() {
            for s in p_sess {
                let dead = s["state"].as_str() == Some("dead");
                let eph = s["ephemeral"].as_bool().unwrap_or(false);
                if !dead && !eph {
                    if let Some(eid) = s["entity_id"].as_str() {
                        peer_live.insert(eid.to_string());
                    }
                }
            }
            if let Some(dst_sess) = base["sessions"].as_array_mut() {
                dst_sess.extend(p_sess.iter().cloned());
            }
        }
        healthy_remote_by_peer.insert(peer.node_ip.clone(), peer_live);
        if let Some(p_nl) = pv.pointer("/labels/nodes").and_then(|v| v.as_object()) {
            if let Some(dst_nl) = base.pointer_mut("/labels/nodes").and_then(|v| v.as_object_mut()) {
                for (k, v) in p_nl {
                    dst_nl.entry(k.clone()).or_insert_with(|| v.clone());
                }
            }
        }
        if !peer.label.is_empty() {
            if let Some(dst_nl) = base.pointer_mut("/labels/nodes").and_then(|v| v.as_object_mut()) {
                dst_nl
                    .entry(peer.node_ip.clone())
                    .or_insert_with(|| json!({ "name": peer.label, "icon": "" }));
            }
        }
    }

    if !healthy_remote_by_peer.is_empty() || all_peers_healthy {
        let st_sync = st.clone();
        let _ = tokio::task::spawn_blocking(move || {
            crate::server::sync_layout_from_cluster(
                &st_sync,
                &local_blocks,
                &healthy_remote_by_peer,
                all_peers_healthy,
                sync_rev,
            );
        })
        .await;
    }

    let count = base["sessions"].as_array().map(|a| a.len()).unwrap_or(0);
    if let Some(obj) = base.as_object_mut() {
        obj.insert("session_count".into(), json!(count));
        obj.insert("unreachable_nodes".into(), json!(unreachable));
    }
    base
}

/// Extract a human-meaningful conversation/program title from an OSC 0/2 terminal title,
/// rejecting generic shell prompts (`user@host: /path`, `/path`, `bash`, `kore-t-...`).
pub(crate) fn clean_meaningful_osc_title(raw: &str, block_name: &str) -> String {
    let mut s = raw.trim();
    if s.is_empty() || s == block_name {
        return String::new();
    }
    // Strip leading Claude/spinner glyphs (e.g. "✳ ", "⠐ ", "⠋ ")
    s = s.trim_start_matches(|c: char| {
        matches!(
            c,
            '✳' | '✢' | '✶' | '✻' | '✽' | '·' | '•' | '⠋' | '⠙' | '⠹' | '⠸' | '⠼' | '⠴' | '⠦' | '⠧' | '⠇' | '⠏' | '⠐' | '⠂' | '⠁'
        ) || c.is_whitespace()
    });
    // Strip known agent CLI prefixes like "Antigravity CLI · " or "Claude Code — "
    for prefix in [
        "Antigravity CLI · ",
        "Antigravity CLI - ",
        "Antigravity CLI — ",
        "Claude Code · ",
        "Claude Code - ",
        "Claude Code — ",
        "Codex · ",
    ] {
        if let Some(rest) = s.strip_prefix(prefix) {
            s = rest.trim();
            break;
        }
    }
    if s.is_empty() {
        return String::new();
    }
    let lower = s.to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        "antigravity cli"
            | "antigravity"
            | "claude code"
            | "claude"
            | "codex"
            | "bash"
            | "zsh"
            | "sh"
            | "fish"
            | "shell"
            | "terminal"
            | "kore"
    ) {
        return String::new();
    }
    if lower.starts_with("kore-t-")
        || lower.starts_with("block:")
        || s.starts_with('/')
        || s.starts_with("~/")
        || s == "~"
    {
        return String::new();
    }
    // Reject standard shell prompt titles like `root@dengsonghe: /path` or `user@host: ~`
    if let Some((left, right)) = s.split_once(':') {
        let r = right.trim();
        if left.contains('@') && (r.starts_with('/') || r.starts_with('~')) {
            return String::new();
        }
    }
    let mut out: String = s.chars().take(96).collect();
    if s.chars().count() > 96 {
        out.push('…');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::clean_meaningful_osc_title;

    #[test]
    fn clean_meaningful_osc_title_keeps_agent_titles_and_rejects_shell_prompts() {
        assert_eq!(
            clean_meaningful_osc_title("Antigravity CLI · REX App In-Depth Research", "kore-t-1"),
            "REX App In-Depth Research"
        );
        assert_eq!(
            clean_meaningful_osc_title("✳ Fix Auth Middleware", "kore-t-2"),
            "Fix Auth Middleware"
        );
        assert_eq!(
            clean_meaningful_osc_title("dev@devbox: /tmp/projects/kore", "kore-t-3"),
            ""
        );
        assert_eq!(
            clean_meaningful_osc_title("kore-t-07db2123", "kore-t-07db2123"),
            ""
        );
        assert_eq!(clean_meaningful_osc_title("Antigravity CLI", "shell"), "");
    }
}

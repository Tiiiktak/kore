//! Authoritative server-side binary split tree (`Session -> Window -> Block`).
//!
//! Owns split topology, focus navigation (exact id, next/prev, and directional
//! `[0..1, 0..1]` rect geometry), zoom toggle, swap, move, and ratio resize.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};

use anyhow::{anyhow, bail, Result};
use serde::{Deserialize, Serialize};

const MIN_RATIO: f32 = 0.1;
const MAX_RATIO: f32 = 0.9;
const DEFAULT_DELTA: f32 = 0.05;
const EPS: f32 = 1e-5;

static NEXT_SPLIT_ID: AtomicU64 = AtomicU64::new(1);

fn next_split_id() -> String {
    format!("sp-{}", NEXT_SPLIT_ID.fetch_add(1, Ordering::Relaxed))
}

fn clamp_ratio(r: f32) -> f32 {
    if r.is_finite() { r.clamp(MIN_RATIO, MAX_RATIO) } else { 0.5 }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SplitDir {
    Row,
    Col,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum SplitNode {
    Leaf { block_id: String },
    Split { id: String, dir: SplitDir, ratio: f32, a: Box<SplitNode>, b: Box<SplitNode> },
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct LayoutTree {
    pub revision: u64,
    pub root: Option<SplitNode>,
    pub focused_block: Option<String>,
    pub zoomed_block: Option<String>,
    /// Explicit remote ownership (`block_id -> node_ip`) for hub-managed remote
    /// panes so startup and local roster reconciliation never mistake them for
    /// stale local leaves.
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub remote_blocks: HashMap<String, String>,
}

#[derive(Debug, Clone, Copy)]
struct Rect { x: f32, y: f32, w: f32, h: f32 }

impl Rect {
    fn cx(self) -> f32 { self.x + self.w * 0.5 }
    fn cy(self) -> f32 { self.y + self.h * 0.5 }
}

pub fn parse_split_dir(dir: &str) -> Result<(SplitDir, bool)> {
    match dir.trim().to_ascii_lowercase().as_str() {
        "right" | "r" | "row" | "horizontal" | "h" => Ok((SplitDir::Row, false)),
        "left" | "l" => Ok((SplitDir::Row, true)),
        "down" | "d" | "bottom" | "col" | "vertical" | "v" => Ok((SplitDir::Col, false)),
        "up" | "u" | "top" => Ok((SplitDir::Col, true)),
        other => bail!("invalid split direction: {other}"),
    }
}

fn parse_resize_dir(dir: Option<&str>) -> Result<(Option<SplitDir>, f32)> {
    let Some(raw) = dir.map(str::trim).filter(|s| !s.is_empty()) else { return Ok((None, 1.0)); };
    let (sd, neg) = parse_split_dir(raw)?;
    Ok((Some(sd), if neg { -1.0 } else { 1.0 }))
}

impl SplitNode {
    pub fn contains(&self, block_id: &str) -> bool {
        match self {
            SplitNode::Leaf { block_id: id } => id == block_id,
            SplitNode::Split { a, b, .. } => a.contains(block_id) || b.contains(block_id),
        }
    }

    pub(crate) fn first_leaf(&self) -> &str {
        match self {
            SplitNode::Leaf { block_id } => block_id,
            SplitNode::Split { a, .. } => a.first_leaf(),
        }
    }

    fn collect_leaves<'a>(&'a self, out: &mut Vec<&'a str>) {
        match self {
            SplitNode::Leaf { block_id } => out.push(block_id),
            SplitNode::Split { a, b, .. } => { a.collect_leaves(out); b.collect_leaves(out); }
        }
    }

    fn collect_rects(&self, rect: Rect, out: &mut Vec<(String, Rect)>) {
        match self {
            SplitNode::Leaf { block_id } => out.push((block_id.clone(), rect)),
            SplitNode::Split { dir, ratio, a, b, .. } => {
                let r = clamp_ratio(*ratio);
                let (ra, rb) = match dir {
                    SplitDir::Row => (
                        Rect { x: rect.x, y: rect.y, w: rect.w * r, h: rect.h },
                        Rect { x: rect.x + rect.w * r, y: rect.y, w: rect.w * (1.0 - r), h: rect.h },
                    ),
                    SplitDir::Col => (
                        Rect { x: rect.x, y: rect.y, w: rect.w, h: rect.h * r },
                        Rect { x: rect.x, y: rect.y + rect.h * r, w: rect.w, h: rect.h * (1.0 - r) },
                    ),
                };
                a.collect_rects(ra, out);
                b.collect_rects(rb, out);
            }
        }
    }
}

impl LayoutTree {
    pub fn new() -> Self { Self::default() }

    pub fn contains(&self, block_id: &str) -> bool {
        self.root.as_ref().is_some_and(|n| n.contains(block_id))
    }

    pub fn leaf_ids(&self) -> Vec<String> {
        let mut refs = Vec::new();
        if let Some(ref root) = self.root { root.collect_leaves(&mut refs); }
        refs.into_iter().map(String::from).collect()
    }

    pub fn ensure_leaf(&mut self, block_id: &str) -> bool {
        let id = block_id.trim();
        if id.is_empty() { return false; }
        if self.contains(id) {
            if self.focused_block.is_none() {
                self.focused_block = Some(id.to_string());
                self.revision += 1;
                return true;
            }
            return false;
        }
        let leaf = SplitNode::Leaf { block_id: id.to_string() };
        match self.root.take() {
            None => {
                self.root = Some(leaf);
                self.focused_block = Some(id.to_string());
            }
            Some(old) => {
                self.root = Some(SplitNode::Split {
                    id: next_split_id(), dir: SplitDir::Row, ratio: 0.5,
                    a: Box::new(old), b: Box::new(leaf),
                });
                if self.focused_block.is_none() { self.focused_block = Some(id.to_string()); }
            }
        }
        self.revision += 1;
        true
    }

    pub fn mark_remote(&mut self, block_id: &str, node_ip: &str) {
        if !block_id.is_empty() && !node_ip.is_empty() {
            self.remote_blocks.insert(block_id.to_string(), node_ip.to_string());
        }
    }

    pub fn remote_owner(&self, block_id: &str) -> Option<&str> {
        self.remote_blocks.get(block_id).map(String::as_str)
    }

    pub fn remove_leaf(&mut self, block_id: &str) -> bool {
        self.remote_blocks.remove(block_id);
        if !self.contains(block_id) { return false; }
        self.root = self.root.take().and_then(|n| remove_from_node(n, block_id));
        if self.zoomed_block.as_deref() == Some(block_id) { self.zoomed_block = None; }
        if !self.focused_block.as_deref().is_some_and(|f| self.contains(f)) {
            self.focused_block = self.root.as_ref().map(|r| r.first_leaf().to_string());
        }
        self.revision += 1;
        true
    }

    pub fn split(&mut self, anchor_block: Option<&str>, dir: &str, ratio: f32, new_block: &str) -> Result<()> {
        let (split_dir, new_in_a) = parse_split_dir(dir)?;
        let new_id = new_block.trim();
        if new_id.is_empty() { bail!("new_block cannot be empty"); }
        if self.contains(new_id) { bail!("block already in layout tree: {new_id}"); }
        let clamped = clamp_ratio(ratio);
        let explicit_anchor = anchor_block.map(str::trim).filter(|s| !s.is_empty());

        if self.root.is_none() {
            if let Some(a) = explicit_anchor { bail!("anchor block not found: {a}"); }
            self.root = Some(SplitNode::Leaf { block_id: new_id.to_string() });
            self.focused_block = Some(new_id.to_string());
            self.zoomed_block = None;
            self.revision += 1;
            return Ok(());
        }

        let anchor = if let Some(a) = explicit_anchor {
            if !self.contains(a) { bail!("anchor block not found: {a}"); }
            a.to_string()
        } else if let Some(f) = self.focused_block.as_deref().filter(|f| self.contains(f)) {
            f.to_string()
        } else {
            self.root.as_ref().unwrap().first_leaf().to_string()
        };

        let root = self.root.take().unwrap();
        self.root = Some(split_leaf(root, &anchor, split_dir, new_in_a, clamped, new_id));
        self.focused_block = Some(new_id.to_string());
        self.zoomed_block = None;
        self.revision += 1;
        Ok(())
    }

    pub fn focus(&mut self, target: &str) -> Result<String> {
        let t = target.trim();
        if t.is_empty() { bail!("focus target cannot be empty"); }
        let leaves = self.leaf_ids();
        if leaves.is_empty() { bail!("layout tree is empty"); }
        let cur_idx = self.focused_block.as_deref().and_then(|f| leaves.iter().position(|id| id == f)).unwrap_or(0);
        let cur_id = leaves[cur_idx].clone();

        let next_id = match t.to_ascii_lowercase().as_str() {
            "next" => leaves[(cur_idx + 1) % leaves.len()].clone(),
            "prev" => leaves[(cur_idx + leaves.len() - 1) % leaves.len()].clone(),
            dir @ ("left" | "right" | "up" | "down") => {
                let mut rects = Vec::new();
                if let Some(ref root) = self.root {
                    root.collect_rects(Rect { x: 0.0, y: 0.0, w: 1.0, h: 1.0 }, &mut rects);
                }
                find_neighbor(&rects, &cur_id, dir).unwrap_or(cur_id)
            }
            _ => if self.contains(t) { t.to_string() } else { bail!("block not found in layout tree: {t}") },
        };

        if self.focused_block.as_deref() != Some(next_id.as_str()) {
            self.focused_block = Some(next_id.clone());
            self.revision += 1;
        }
        Ok(next_id)
    }

    pub fn zoom(&mut self, block_id: Option<&str>) -> Result<Option<String>> {
        let target = block_id.map(str::trim).filter(|s| !s.is_empty())
            .or(self.focused_block.as_deref())
            .ok_or_else(|| anyhow!("no block to zoom"))?.to_string();
        if !self.contains(&target) { bail!("block not found in layout tree: {target}"); }
        self.zoomed_block = if self.zoomed_block.as_deref() == Some(target.as_str()) { None } else { Some(target) };
        self.revision += 1;
        Ok(self.zoomed_block.clone())
    }

    pub fn swap(&mut self, block_a: &str, block_b: &str) -> Result<()> {
        let (a, b) = (block_a.trim(), block_b.trim());
        if !self.contains(a) { bail!("block not found in layout tree: {a}"); }
        if !self.contains(b) { bail!("block not found in layout tree: {b}"); }
        if a == b { bail!("block_id and other_block_id must differ"); }
        if let Some(ref mut root) = self.root { swap_in_node(root, a, b); }
        self.revision += 1;
        Ok(())
    }

    pub fn move_block(&mut self, block_id: &str, target_block_id: &str, dir: &str) -> Result<()> {
        let (src, dst) = (block_id.trim(), target_block_id.trim());
        let (split_dir, new_in_a) = parse_split_dir(dir)?;
        if src == dst { bail!("cannot move block onto itself: {src}"); }
        if !self.contains(src) { bail!("block not found in layout tree: {src}"); }
        if !self.contains(dst) { bail!("target block not found in layout tree: {dst}"); }
        let pruned = self.root.take().and_then(|n| remove_from_node(n, src)).unwrap();
        self.root = Some(split_leaf(pruned, dst, split_dir, new_in_a, 0.5, src));
        self.focused_block = Some(src.to_string());
        self.zoomed_block = None;
        self.revision += 1;
        Ok(())
    }

    pub fn resize(&mut self, block_id: Option<&str>, dir: Option<&str>, delta: Option<f32>, ratio: Option<f32>) -> Result<()> {
        let (want_dir, sign) = parse_resize_dir(dir)?;
        let target = block_id.map(str::trim).filter(|s| !s.is_empty())
            .or(self.focused_block.as_deref())
            .ok_or_else(|| anyhow!("no block to resize"))?.to_string();
        if !self.contains(&target) { bail!("block not found in layout tree: {target}"); }
        let Some(ref mut root) = self.root else { bail!("layout tree is empty"); };
        if !resize_nearest(root, &target, want_dir, sign, delta, ratio) {
            bail!("no matching ancestor split to resize");
        }
        self.revision += 1;
        Ok(())
    }
}

fn remove_from_node(node: SplitNode, target: &str) -> Option<SplitNode> {
    match node {
        SplitNode::Leaf { block_id } => (block_id != target).then_some(SplitNode::Leaf { block_id }),
        SplitNode::Split { id, dir, ratio, a, b } => match (a.contains(target), b.contains(target)) {
            (true, _) => match remove_from_node(*a, target) {
                None => Some(*b),
                Some(na) => Some(SplitNode::Split { id, dir, ratio, a: Box::new(na), b }),
            },
            (_, true) => match remove_from_node(*b, target) {
                None => Some(*a),
                Some(nb) => Some(SplitNode::Split { id, dir, ratio, a, b: Box::new(nb) }),
            },
            _ => Some(SplitNode::Split { id, dir, ratio, a, b }),
        },
    }
}

fn split_leaf(node: SplitNode, anchor: &str, dir: SplitDir, new_in_a: bool, ratio: f32, new_block: &str) -> SplitNode {
    match node {
        SplitNode::Leaf { block_id } if block_id == anchor => {
            let (ol, nl) = (Box::new(SplitNode::Leaf { block_id }), Box::new(SplitNode::Leaf { block_id: new_block.into() }));
            let (a, b) = if new_in_a { (nl, ol) } else { (ol, nl) };
            SplitNode::Split { id: next_split_id(), dir, ratio, a, b }
        }
        SplitNode::Split { id, dir: sd, ratio: sr, a, b } => {
            let (a, b) = if a.contains(anchor) {
                (Box::new(split_leaf(*a, anchor, dir, new_in_a, ratio, new_block)), b)
            } else if b.contains(anchor) {
                (a, Box::new(split_leaf(*b, anchor, dir, new_in_a, ratio, new_block)))
            } else { (a, b) };
            SplitNode::Split { id, dir: sd, ratio: sr, a, b }
        }
        other => other,
    }
}

fn swap_in_node(node: &mut SplitNode, a: &str, b: &str) {
    match node {
        SplitNode::Leaf { block_id } => {
            if block_id == a { *block_id = b.to_string(); }
            else if block_id == b { *block_id = a.to_string(); }
        }
        SplitNode::Split { a: l, b: r, .. } => { swap_in_node(l, a, b); swap_in_node(r, a, b); }
    }
}

fn resize_nearest(node: &mut SplitNode, target: &str, want_dir: Option<SplitDir>, sign: f32, delta: Option<f32>, ratio: Option<f32>) -> bool {
    let SplitNode::Split { dir, ratio: cur, a, b, .. } = node else { return false };
    let in_a = a.contains(target);
    if !in_a && !b.contains(target) { return false; }
    if resize_nearest(if in_a { a } else { b }, target, want_dir, sign, delta, ratio) { return true; }
    if want_dir.is_none() || want_dir == Some(*dir) {
        *cur = ratio.map(clamp_ratio).unwrap_or_else(|| clamp_ratio(*cur + sign * delta.unwrap_or(DEFAULT_DELTA)));
        return true;
    }
    false
}

fn find_neighbor(rects: &[(String, Rect)], cur_id: &str, dir: &str) -> Option<String> {
    let cur = rects.iter().find(|(id, _)| id == cur_id)?.1;
    let mut best: Option<(u8, f32, f32, String)> = None;
    for (id, r) in rects {
        if id == cur_id { continue; }
        let (in_dir, primary, overlap, secondary) = match dir {
            "right" => (r.x >= cur.x + cur.w - EPS, (r.x - (cur.x + cur.w)).max(0.0), (cur.y + cur.h).min(r.y + r.h) - cur.y.max(r.y), (r.cy() - cur.cy()).abs()),
            "left" => (r.x + r.w <= cur.x + EPS, (cur.x - (r.x + r.w)).max(0.0), (cur.y + cur.h).min(r.y + r.h) - cur.y.max(r.y), (r.cy() - cur.cy()).abs()),
            "down" => (r.y >= cur.y + cur.h - EPS, (r.y - (cur.y + cur.h)).max(0.0), (cur.x + cur.w).min(r.x + r.w) - cur.x.max(r.x), (r.cx() - cur.cx()).abs()),
            "up" => (r.y + r.h <= cur.y + EPS, (cur.y - (r.y + r.h)).max(0.0), (cur.x + cur.w).min(r.x + r.w) - cur.x.max(r.x), (r.cx() - cur.cx()).abs()),
            _ => return None,
        };
        if !in_dir { continue; }
        let cand = (u8::from(overlap <= EPS), primary, secondary, id.clone());
        let better = match &best {
            None => true,
            Some(b) => cand.0 < b.0 || (cand.0 == b.0 && (cand.1 < b.1 - EPS || ((cand.1 - b.1).abs() <= EPS && cand.2 < b.2 - EPS))),
        };
        if better { best = Some(cand); }
    }
    best.map(|b| b.3)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_directions_ratio_clamp_and_focus() {
        let mut t = LayoutTree::new();
        assert!(t.ensure_leaf("b1") && !t.ensure_leaf("b1"));
        assert_eq!(t.focused_block.as_deref(), Some("b1"));

        t.split(Some("b1"), "right", 0.99, "b2").unwrap();
        assert_eq!(t.focused_block.as_deref(), Some("b2"));
        match t.root.as_ref().unwrap() {
            SplitNode::Split { dir, ratio, a, b, .. } => {
                assert_eq!(*dir, SplitDir::Row);
                assert!((*ratio - 0.9).abs() < 1e-6);
                assert_eq!(**a, SplitNode::Leaf { block_id: "b1".into() });
                assert_eq!(**b, SplitNode::Leaf { block_id: "b2".into() });
            }
            _ => panic!("expected split"),
        }

        t.split(Some("b1"), "left", 0.01, "b0").unwrap();
        assert_eq!(t.leaf_ids(), vec!["b0", "b1", "b2"]);
        assert_eq!(t.focused_block.as_deref(), Some("b0"));

        t.split(Some("b2"), "down", 0.4, "b3").unwrap();
        assert_eq!(t.leaf_ids(), vec!["b0", "b1", "b2", "b3"]);
        assert_eq!(t.focused_block.as_deref(), Some("b3"));
    }

    #[test]
    fn focus_directional_next_prev_and_exact() {
        let mut t = LayoutTree::new();
        t.ensure_leaf("a");
        t.split(Some("a"), "right", 0.5, "b").unwrap();
        t.split(Some("b"), "down", 0.5, "c").unwrap();
        assert_eq!(t.focus("up").unwrap(), "b");
        assert_eq!(t.focus("down").unwrap(), "c");
        assert_eq!(t.focus("left").unwrap(), "a");
        assert_eq!(t.focus("right").unwrap(), "b");
        assert_eq!(t.focus("next").unwrap(), "c");
        assert_eq!(t.focus("next").unwrap(), "a");
        assert_eq!(t.focus("prev").unwrap(), "c");
        assert_eq!(t.focus("a").unwrap(), "a");
        assert!(t.focus("missing").is_err());
    }

    #[test]
    fn zoom_swap_move_resize_and_remove() {
        let mut t = LayoutTree::new();
        t.ensure_leaf("a");
        t.split(Some("a"), "right", 0.5, "b").unwrap();
        t.split(Some("b"), "down", 0.5, "c").unwrap();

        assert_eq!(t.zoom(None).unwrap().as_deref(), Some("c"));
        assert_eq!(t.zoom(Some("c")).unwrap(), None);
        assert_eq!(t.zoom(Some("a")).unwrap().as_deref(), Some("a"));

        t.swap("a", "c").unwrap();
        assert_eq!(t.leaf_ids(), vec!["c", "b", "a"]);

        t.resize(Some("a"), Some("col"), Some(0.15), None).unwrap();
        if let Some(SplitNode::Split { b, .. }) = &t.root {
            if let SplitNode::Split { dir, ratio, .. } = b.as_ref() {
                assert_eq!(*dir, SplitDir::Col);
                assert!((*ratio - 0.65).abs() < 1e-5);
            } else { panic!("expected inner col split"); }
        }
        t.resize(Some("a"), Some("row"), None, Some(0.95)).unwrap();
        if let Some(SplitNode::Split { ratio, .. }) = &t.root {
            assert!((*ratio - 0.9).abs() < 1e-5);
        }

        t.move_block("c", "b", "up").unwrap();
        assert_eq!(t.leaf_ids(), vec!["c", "b", "a"]);
        assert_eq!(t.focused_block.as_deref(), Some("c"));

        t.zoom(Some("c")).unwrap();
        assert!(t.remove_leaf("c"));
        assert_eq!(t.zoomed_block, None);
        assert_eq!(t.leaf_ids(), vec!["b", "a"]);
        assert!(t.remove_leaf("b"));
        assert_eq!(t.root, Some(SplitNode::Leaf { block_id: "a".into() }));
        assert!(t.remove_leaf("a"));
        assert_eq!(t.root, None);
        assert_eq!(t.focused_block, None);
    }
}

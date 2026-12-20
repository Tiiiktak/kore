//! Terminal metadata events emitted by the VT engine and carried by `TERM_EVENT`.

use serde::{Deserialize, Deserializer, Serialize};

fn default_progress() -> i8 {
    -1
}

/// Process identity attached to OSC 7501 / OSC 7577 records (matches Rex `owner`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProcessOwner {
    pub pid: u32,
    pub name: String,
}

/// Format a Unix timestamp in seconds as an RFC 3339 UTC timestamp (`YYYY-MM-DDTHH:MM:SSZ`).
pub fn format_rfc3339_utc(unix_secs: u64) -> String {
    let days = (unix_secs / 86_400) as i64;
    let secs_of_day = unix_secs % 86_400;
    let hour = secs_of_day / 3_600;
    let minute = (secs_of_day % 3_600) / 60;
    let second = secs_of_day % 60;
    // Howard Hinnant's civil_from_days algorithm (exact proleptic Gregorian calendar).
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + if m <= 2 { 1 } else { 0 };
    format!("{year:04}-{m:02}-{d:02}T{hour:02}:{minute:02}:{second:02}Z")
}

/// Rex-aligned wire representation of an OSC 7501 program status record
/// (`program_status_changed` / `GET /api/v2/blocks/:id/program-status`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RexProgramStatusRecord {
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub id: String,
    pub state: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub progress: Option<u8>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub app: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub effective_app: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub title: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub msg: String,
    pub updated_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner: Option<ProcessOwner>,
}

/// Delta produced when applying an OSC 7501 event to `ProgramStatusState`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProgramStatusDelta {
    Changed {
        id: String,
        record: RexProgramStatusRecord,
        evicted_ids: Vec<String>,
    },
    Removed {
        ids: Vec<String>,
        reason: &'static str,
    },
    Unchanged,
}

/// OSC 7501 program status record.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProgramStatusRecord {
    pub id: String,
    #[serde(default = "default_program_status_state")]
    pub state: String,
    #[serde(default = "default_program_status_kind")]
    pub kind: String,
    #[serde(default = "default_progress")]
    pub progress: i8,
    pub app: String,
    pub title: String,
    pub message: String,
    #[serde(default)]
    pub updated_at: u64,
    #[serde(default)]
    pub seq: u64,
}

fn default_program_status_state() -> String {
    "idle".into()
}

fn default_program_status_kind() -> String {
    "none".into()
}

/// Current semantic prompt phase reported by OSC 133.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SemanticPromptKind {
    PromptStart,
    InputStart,
    OutputStart,
    CommandEnd,
}

/// Which prompt an OSC 133 `prompt_start` event belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SemanticPromptPromptKind {
    Primary,
    Right,
    Continuation,
    Secondary,
}

/// OSC 7501 program status report.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProgramStatusEvent {
    pub record: ProgramStatusRecord,
}

impl ProgramStatusEvent {
    pub fn clear(id: impl Into<String>, updated_at: u64) -> Self {
        Self {
            record: ProgramStatusRecord {
                id: id.into(),
                state: "clear".into(),
                kind: "none".into(),
                progress: -1,
                app: String::new(),
                title: String::new(),
                message: String::new(),
                updated_at,
                seq: 0,
            },
        }
    }
}

/// OSC 133 semantic prompt event.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SemanticPromptEvent {
    pub kind: SemanticPromptKind,
    pub prompt_kind: SemanticPromptPromptKind,
    pub has_exit_code: bool,
    pub exit_code: i32,
    pub command: String,
    #[serde(default)]
    pub error: String,
}

/// OSC 9 / OSC 777 desktop notification.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DesktopNotificationEvent {
    #[serde(default = "default_notification_source")]
    pub source: String,
    #[serde(default)]
    pub title: String,
    pub body: String,
}

fn default_notification_source() -> String {
    "osc9".into()
}

/// Current progress indicator state reported by OSC 9;4.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProgressState {
    Remove,
    Set,
    Error,
    Indeterminate,
    Pause,
    #[serde(other)]
    Unknown,
}

/// OSC 9;4 progress report.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProgressEvent {
    #[serde(default = "default_progress_state")]
    pub state: ProgressState,
    #[serde(default = "default_progress")]
    pub progress: i8,
}

fn default_progress_state() -> ProgressState {
    ProgressState::Remove
}

/// Metadata event produced while feeding bytes into a terminal block.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum TerminalMetadataEvent {
    ProgramStatus(ProgramStatusEvent),
    SemanticPrompt(SemanticPromptEvent),
    Notification(DesktopNotificationEvent),
    Progress(ProgressEvent),
}

/// Unknown metadata event retained for forward-compatible clients.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnknownTerminalMetadataEvent {
    #[serde(rename = "type")]
    pub event_type: String,
    #[serde(flatten)]
    pub fields: serde_json::Map<String, serde_json::Value>,
}

/// Current program status projection derived from the OSC 7501 record stream.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProgramStatusState {
    #[serde(default)]
    pub records: Vec<ProgramStatusRecord>,
    #[serde(default)]
    pub activity: String,
    #[serde(default)]
    pub focused_record_id: String,
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub owners: std::collections::BTreeMap<String, ProcessOwner>,
}

impl Default for ProgramStatusState {
    fn default() -> Self {
        Self {
            records: Vec::new(),
            activity: "idle".into(),
            focused_record_id: String::new(),
            owners: std::collections::BTreeMap::new(),
        }
    }
}

/// Rex sort order for OSC 7501 record IDs: root `""` first, then each parent
/// strictly before its `/`-delimited children, and lexicographically among siblings.
fn cmp_program_status_id(a: &str, b: &str) -> std::cmp::Ordering {
    if a == b {
        return std::cmp::Ordering::Equal;
    }
    if a.is_empty() {
        return std::cmp::Ordering::Less;
    }
    if b.is_empty() {
        return std::cmp::Ordering::Greater;
    }
    let mut sa = a.split('/');
    let mut sb = b.split('/');
    loop {
        match (sa.next(), sb.next()) {
            (Some(pa), Some(pb)) => {
                let ord = pa.cmp(pb);
                if ord != std::cmp::Ordering::Equal {
                    return ord;
                }
            }
            (None, Some(_)) => return std::cmp::Ordering::Less,
            (Some(_), None) => return std::cmp::Ordering::Greater,
            (None, None) => return std::cmp::Ordering::Equal,
        }
    }
}

impl ProgramStatusState {
    pub const MAX_RECORDS: usize = 64;

    pub fn apply(&mut self, event: &ProgramStatusEvent) {
        let _ = self.apply_with_owner(event, None);
    }

    pub fn apply_with_owner(
        &mut self,
        event: &ProgramStatusEvent,
        owner: Option<ProcessOwner>,
    ) -> ProgramStatusDelta {
        let record = event.record.clone();
        if record.state == "clear" {
            let mut removed = Vec::new();
            if record.id.is_empty() {
                removed.extend(self.records.drain(..).map(|r| r.id));
                self.owners.clear();
            } else {
                let prefix = format!("{}/", record.id);
                let mut kept = Vec::with_capacity(self.records.len());
                for existing in self.records.drain(..) {
                    if existing.id == record.id || existing.id.starts_with(&prefix) {
                        self.owners.remove(&existing.id);
                        removed.push(existing.id);
                    } else {
                        kept.push(existing);
                    }
                }
                self.records = kept;
            }
            self.recompute_activity();
            if removed.is_empty() {
                return ProgramStatusDelta::Unchanged;
            }
            return ProgramStatusDelta::Removed {
                ids: removed,
                reason: "clear",
            };
        }

        let id = record.id.clone();
        let mut evicted_ids = Vec::new();
        if let Some(existing) = self.records.iter_mut().find(|existing| existing.id == id) {
            *existing = record;
        } else {
            if self.records.len() >= Self::MAX_RECORDS {
                // Evict oldest record by updated_at (matching Rex 64-record cap)
                if let Some((evict_idx, _)) = self
                    .records
                    .iter()
                    .enumerate()
                    .min_by_key(|(_, r)| (r.updated_at, r.seq))
                {
                    let ev = self.records.remove(evict_idx);
                    self.owners.remove(&ev.id);
                    evicted_ids.push(ev.id);
                }
            }
            self.records.push(record);
        }
        if let Some(own) = owner {
            self.owners.insert(id.clone(), own);
        } else {
            self.owners.remove(&id);
        }
        self.records.sort_by(|a, b| cmp_program_status_id(&a.id, &b.id));
        self.recompute_activity();

        let rex_rec = self
            .rex_record_for(&id)
            .expect("just-inserted record must exist");
        ProgramStatusDelta::Changed {
            id,
            record: rex_rec,
            evicted_ids,
        }
    }

    pub fn clear(&mut self) {
        let _ = self.clear_with_ids();
    }

    pub fn clear_with_ids(&mut self) -> Vec<String> {
        let removed: Vec<String> = self.records.drain(..).map(|r| r.id).collect();
        self.owners.clear();
        self.activity = "idle".into();
        self.focused_record_id.clear();
        removed
    }

    pub fn clear_working_on_prompt(&mut self) {
        let _ = self.clear_working_on_prompt_ids();
    }

    pub fn clear_working_on_prompt_ids(&mut self) -> Vec<String> {
        let mut removed = Vec::new();
        let mut kept = Vec::with_capacity(self.records.len());
        for rec in self.records.drain(..) {
            if rec.state == "working" || rec.state == "blocked" {
                self.owners.remove(&rec.id);
                removed.push(rec.id);
            } else {
                kept.push(rec);
            }
        }
        self.records = kept;
        self.recompute_activity();
        removed
    }

    /// Resolve `effective_app` by walking up `/`-separated ancestors to the root record.
    fn effective_app_for(&self, id: &str) -> String {
        if let Some(r) = self.records.iter().find(|r| r.id == id) {
            if !r.app.is_empty() {
                return r.app.clone();
            }
        }
        let mut cur = id;
        while let Some((parent, _)) = cur.rsplit_once('/') {
            if let Some(r) = self.records.iter().find(|r| r.id == parent) {
                if !r.app.is_empty() {
                    return r.app.clone();
                }
            }
            cur = parent;
        }
        if !id.is_empty() {
            if let Some(root) = self.records.iter().find(|r| r.id.is_empty()) {
                if !root.app.is_empty() {
                    return root.app.clone();
                }
            }
        }
        String::new()
    }

    pub fn rex_record_for(&self, id: &str) -> Option<RexProgramStatusRecord> {
        let r = self.records.iter().find(|r| r.id == id)?;
        let kind = if r.kind.is_empty() || r.kind == "none" {
            None
        } else {
            Some(r.kind.clone())
        };
        let progress = if r.progress >= 0 && (r.state == "working" || r.state == "blocked") {
            Some(r.progress as u8)
        } else {
            None
        };
        Some(RexProgramStatusRecord {
            id: r.id.clone(),
            state: r.state.clone(),
            kind,
            progress,
            app: r.app.clone(),
            effective_app: self.effective_app_for(&r.id),
            title: r.title.clone(),
            msg: r.message.clone(),
            updated_at: format_rfc3339_utc(r.updated_at),
            owner: self.owners.get(&r.id).cloned(),
        })
    }

    /// Return all records in Rex hierarchical sort order (`""` first, parent before children).
    pub fn rex_records(&self) -> Vec<RexProgramStatusRecord> {
        let mut ids: Vec<&str> = self.records.iter().map(|r| r.id.as_str()).collect();
        ids.sort_by(|a, b| cmp_program_status_id(a, b));
        ids.into_iter()
            .filter_map(|id| self.rex_record_for(id))
            .collect()
    }

    fn recompute_activity(&mut self) {
        const PRIORITY: &[&str] = &["error", "blocked", "working", "done", "idle"];
        self.activity = PRIORITY
            .iter()
            .find_map(|state| {
                self.records
                    .iter()
                    .any(|record| record.state == *state)
                    .then(|| (*state).to_string())
            })
            .unwrap_or_else(|| "idle".into());
    }
}

/// `TERM_EVENT` payload. Existing lifecycle events remain JSON objects with
/// their historical fields; metadata events flatten the event payload beside
/// `type` so clients can decode them directly.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TermEventPayload {
    Metadata {
        event: TerminalMetadataEvent,
        block_id: String,
        at: u64,
        seq: u64,
    },
    UnknownMetadata {
        event: UnknownTerminalMetadataEvent,
        block_id: String,
        at: u64,
        seq: u64,
    },
    Other(serde_json::Value),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
enum TermEventPayloadRepr {
    Metadata {
        #[serde(flatten)]
        event: TerminalMetadataEvent,
        #[serde(default)]
        block_id: String,
        #[serde(default)]
        at: u64,
        #[serde(default)]
        seq: u64,
    },
    UnknownMetadata {
        #[serde(flatten)]
        event: UnknownTerminalMetadataEvent,
        #[serde(default)]
        block_id: String,
        #[serde(default)]
        at: u64,
        #[serde(default)]
        seq: u64,
    },
    Other(serde_json::Value),
}

impl From<TermEventPayloadRepr> for TermEventPayload {
    fn from(value: TermEventPayloadRepr) -> Self {
        match value {
            TermEventPayloadRepr::Metadata {
                event,
                block_id,
                at,
                seq,
            } => TermEventPayload::Metadata {
                event,
                block_id,
                at,
                seq,
            },
            TermEventPayloadRepr::UnknownMetadata {
                event,
                block_id,
                at,
                seq,
            } => TermEventPayload::UnknownMetadata {
                event,
                block_id,
                at,
                seq,
            },
            TermEventPayloadRepr::Other(value) => TermEventPayload::Other(value),
        }
    }
}

impl Serialize for TermEventPayload {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        let repr = match self {
            TermEventPayload::Metadata {
                event,
                block_id,
                at,
                seq,
            } => TermEventPayloadRepr::Metadata {
                event: event.clone(),
                block_id: block_id.clone(),
                at: *at,
                seq: *seq,
            },
            TermEventPayload::UnknownMetadata {
                event,
                block_id,
                at,
                seq,
            } => TermEventPayloadRepr::UnknownMetadata {
                event: event.clone(),
                block_id: block_id.clone(),
                at: *at,
                seq: *seq,
            },
            TermEventPayload::Other(value) => TermEventPayloadRepr::Other(value.clone()),
        };
        repr.serialize(serializer)
    }
}

/// Route a `TERM_EVENT` JSON payload to typed metadata or the generic fallback.
pub fn decode_term_event_payload(raw: &[u8]) -> Result<TermEventPayload, serde_json::Error> {
    let value: serde_json::Value = serde_json::from_slice(raw)?;
    let event_type = value.get("type").and_then(|v| v.as_str());
    let is_lifecycle = matches!(
        event_type,
        Some(
            "child_exited"
                | "session_dormant"
                | "session_woken"
                | "seq_gap"
                | "title"
                | "resize"
                | "theme"
        )
    );
    if is_lifecycle || event_type.is_none() {
        return Ok(TermEventPayload::Other(value));
    }
    match serde_json::from_value::<TermEventPayloadRepr>(value.clone()) {
        Ok(payload) => Ok(payload.into()),
        Err(_) => Ok(TermEventPayload::Other(value)),
    }
}

impl<'de> Deserialize<'de> for TermEventPayload {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let value = serde_json::Value::deserialize(deserializer)?;
        let bytes = serde_json::to_vec(&value).map_err(serde::de::Error::custom)?;
        decode_term_event_payload(&bytes).map_err(serde::de::Error::custom)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn metadata_events_use_flat_term_event_schema() {
        let payload = TermEventPayload::Metadata {
            event: TerminalMetadataEvent::ProgramStatus(ProgramStatusEvent {
                record: ProgramStatusRecord {
                    id: "build/test".into(),
                    state: "working".into(),
                    kind: "none".into(),
                    progress: 42,
                    app: "cargo".into(),
                    title: "tests".into(),
                    message: "running".into(),
                    updated_at: 1797612000,
                    seq: 11,
                },
            }),
            block_id: "block-1".into(),
            at: 1797612000,
            seq: 11,
        };
        let value = serde_json::to_value(&payload).unwrap();
        assert_eq!(value["type"], "program_status");
        assert_eq!(value["block_id"], "block-1");
        assert_eq!(value["record"]["progress"], 42);
        assert_eq!(value["at"], 1797612000);
        assert_eq!(value["seq"], 11);
        assert_eq!(value["record"]["seq"], 11);

        let decoded = decode_term_event_payload(&serde_json::to_vec(&value).unwrap()).unwrap();
        assert_eq!(decoded, payload);
    }

    #[test]
    fn lifecycle_events_decode_as_other_and_do_not_copy_at_into_seq() {
        let gap = decode_term_event_payload(
            br#"{"type":"seq_gap","seq":42,"reason":"since_seq_unavailable"}"#,
        )
        .unwrap();
        assert!(matches!(gap, TermEventPayload::Other(ref v) if v["type"] == "seq_gap"));

        let exited = decode_term_event_payload(br#"{"type":"child_exited","exit_code":0}"#).unwrap();
        assert!(matches!(exited, TermEventPayload::Other(ref v) if v["type"] == "child_exited"));

        // An unknown future metadata type still decodes as UnknownMetadata, and
        // `at` (Unix seconds) is kept separate from `seq` (byte watermark).
        let future = decode_term_event_payload(
            br#"{"type":"future_meta","block_id":"block-1","at":1797612000}"#,
        )
        .unwrap();
        assert!(matches!(
            future,
            TermEventPayload::UnknownMetadata { at: 1797612000, seq: 0, .. }
        ));
        // Non-object or non-string `type` valid JSON must fall back to Other instead of erroring.
        let non_str = decode_term_event_payload(br#"{"type":123}"#).unwrap();
        assert!(matches!(non_str, TermEventPayload::Other(_)));
        let arr = decode_term_event_payload(br#"[1,2,3]"#).unwrap();
        assert!(matches!(arr, TermEventPayload::Other(_)));
    }

    #[test]
    fn progress_defaults_to_omitted_percentage() {
        let payload = TermEventPayload::Metadata {
            event: TerminalMetadataEvent::Progress(ProgressEvent {
                state: ProgressState::Indeterminate,
                progress: -1,
            }),
            block_id: String::new(),
            at: 0,
            seq: 0,
        };
        let value = serde_json::to_value(&payload).unwrap();
        assert_eq!(value["state"], "indeterminate");
        assert_eq!(value["progress"], -1);

        let decoded = decode_term_event_payload(
            br#"{"type":"progress","state":"future_state","progress":-1,"seq":0}"#,
        )
        .unwrap();
        assert!(matches!(
            decoded,
            TermEventPayload::Metadata {
                event: TerminalMetadataEvent::Progress(ProgressEvent {
                    state: ProgressState::Unknown,
                    progress: -1
                }),
                ..
            }
        ));
    }

    #[test]
    fn program_status_projection_applies_clear_and_priority() {
        let mut state = ProgramStatusState::default();
        state.apply(&ProgramStatusEvent {
            record: ProgramStatusRecord {
                id: "root".into(),
                state: "working".into(),
                kind: "none".into(),
                progress: -1,
                app: "cargo".into(),
                title: String::new(),
                message: String::new(),
                updated_at: 1,
                seq: 0,
            },
        });
        state.apply(&ProgramStatusEvent {
            record: ProgramStatusRecord {
                id: "root/child".into(),
                state: "blocked".into(),
                kind: "question".into(),
                progress: -1,
                app: String::new(),
                title: String::new(),
                message: String::new(),
                updated_at: 2,
                seq: 0,
            },
        });
        assert_eq!(state.activity, "blocked");
        state.apply(&ProgramStatusEvent {
            record: ProgramStatusRecord {
                id: "root".into(),
                state: "clear".into(),
                kind: "none".into(),
                progress: -1,
                app: String::new(),
                title: String::new(),
                message: String::new(),
                updated_at: 3,
                seq: 0,
            },
        });
        assert!(state.records.is_empty());
        assert_eq!(state.activity, "idle");
    }
}

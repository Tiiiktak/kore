//! Terminal metadata events emitted by the VT engine and carried by `TERM_EVENT`.

use serde::{Deserialize, Deserializer, Serialize};

fn default_progress() -> i8 {
    -1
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
}

impl Default for ProgramStatusState {
    fn default() -> Self {
        Self {
            records: Vec::new(),
            activity: "idle".into(),
            focused_record_id: String::new(),
        }
    }
}

impl ProgramStatusState {
    pub fn apply(&mut self, event: &ProgramStatusEvent) {
        let record = event.record.clone();
        if record.state == "clear" {
            if record.id.is_empty() {
                self.records.clear();
            } else {
                let prefix = format!("{}/", record.id);
                self.records.retain(|existing| {
                    existing.id != record.id && !existing.id.starts_with(&prefix)
                });
            }
            self.recompute_activity();
            return;
        }

        if let Some(existing) = self
            .records
            .iter_mut()
            .find(|existing| existing.id == record.id)
        {
            *existing = record;
        } else {
            if self.records.len() >= 256 {
                self.records.remove(0);
            }
            self.records.push(record);
        }
        self.recompute_activity();
    }

    pub fn clear(&mut self) {
        self.records.clear();
        self.activity = "idle".into();
        self.focused_record_id.clear();
    }

    pub fn clear_working_on_prompt(&mut self) {
        self.records
            .retain(|record| record.state != "working" && record.state != "blocked");
        self.recompute_activity();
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
    #[derive(Deserialize)]
    struct TypeProbe {
        #[serde(rename = "type")]
        event_type: Option<String>,
    }

    let probe: TypeProbe = serde_json::from_slice(raw)?;
    let event_type = probe.event_type.as_deref();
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
    if is_lifecycle {
        let value: serde_json::Value = serde_json::from_slice(raw)?;
        return Ok(TermEventPayload::Other(value));
    }
    if event_type.is_some() {
        let value: serde_json::Value = serde_json::from_slice(raw)?;
        return match serde_json::from_value::<TermEventPayloadRepr>(value.clone()) {
            Ok(payload) => Ok(payload.into()),
            Err(_) => Ok(TermEventPayload::Other(value)),
        };
    }
    let payload: TermEventPayloadRepr = serde_json::from_slice(raw)?;
    Ok(payload.into())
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

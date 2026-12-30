//! Kore v2.1 object model and ordered event stream (draft contract).
//!
//! These types mirror the Rex control API 1:1 where Rex has the concept
//! (`rex api describe <method>`), and add a small number of clearly marked
//! Kore-only fields for multi-node federation. `PROTOCOL_V2.md`, section
//! "Object model and event stream (v2.1 draft)", is the prose contract; this
//! module is its machine-checked shape.
//!
//! Nothing in the daemon uses this module yet. It exists so that the daemon,
//! the CLI, and the Apple and Web clients can be built against one schema.
//!
//! Conventions:
//! - Request types use `deny_unknown_fields`, as Rex rejects unknown request
//!   fields with `bad_request`.
//! - Response, view, and event types accept unknown fields, and enums that Rex
//!   documents as "treat a value you don't know as X" deserialize unknown
//!   strings as X.
//! - IDs are transparent strings. Serde does not validate them, so golden
//!   examples with `<uuid>` placeholders parse; the daemon validates with
//!   `parse()` at the trust boundary.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;
use thiserror::Error;

// ---------------------------------------------------------------------------
// Limits and constants
// ---------------------------------------------------------------------------

/// Creator name of Kore's terminal blocks (Rex: `com.superlogical.terminal`).
pub const TERMINAL_CREATOR: &str = "kore.terminal";
/// The default terminal flavor (Rex: `com.superlogical.terminal.shell`).
pub const TERMINAL_SHELL_FLAVOR: &str = "kore.terminal.shell";
/// Creator name of Kore's virtual file-browser panel blocks (zero-PTY).
pub const FILE_CREATOR: &str = "kore.file";
/// Canonical flavor of Kore's file-browser panel blocks.
pub const FILE_FLAVOR: &str = "file";
/// Creator name of Kore's virtual embedded-browser panel blocks (zero-PTY).
pub const BROWSER_CREATOR: &str = "kore.browser";
/// Canonical flavor of Kore's embedded-browser panel blocks.
pub const BROWSER_FLAVOR: &str = "browser";
/// Creator name for extensible custom virtual panel blocks (`kore.panel.<name>` / `custom:<name>`).
pub const PANEL_CREATOR: &str = "kore.panel";
/// Maximum serialized byte size of a block's `panel_config` JSON object.
pub const PANEL_CONFIG_MAX_BYTES: usize = 64 * 1024;
/// Rex's terminal creator. Kore accepts it, and every
/// `com.superlogical.terminal.*` name, as an alias of [`TERMINAL_CREATOR`]
/// (open question 11, resolved): requests may use either, and Kore always
/// answers with its own names.
pub const REX_TERMINAL_CREATOR: &str = "com.superlogical.terminal";

/// Whether `name` is the terminal creator, by Kore's name or Rex's alias.
pub fn is_terminal_creator(name: &str) -> bool {
    name == TERMINAL_CREATOR || name == REX_TERMINAL_CREATOR
}

/// Whether a block with `(creator_name, flavor)` is a PTY-backed terminal block.
/// Non-terminal panels (`file`, `browser`, `kore.panel.*`, `com.superlogical.tunnel`, etc.)
/// are lightweight virtual blocks that never spawn shell PTYs and survive daemon restarts.
pub fn is_terminal_block(creator_name: &str, flavor: &str) -> bool {
    if !creator_name.is_empty() {
        return is_terminal_creator(creator_name);
    }
    matches!(
        flavor,
        "" | "terminal" | "shell" | TERMINAL_SHELL_FLAVOR | "com.superlogical.terminal.shell"
    )
}

fn default_terminal_flavor() -> String {
    TERMINAL_SHELL_FLAVOR.to_string()
}

/// Validates and normalizes a `panel_config` payload:
/// - `None` or `Some(Value::Null)` -> `Ok(None)`
/// - `Some(Value::Object(m))` -> `Ok(None)` if empty, otherwise `Ok(Some(Object))` if <= 64 KiB
/// - any non-object JSON value -> `Err(...)`
pub fn validate_panel_config(cfg: Option<&Value>) -> Result<Option<Value>, String> {
    let Some(v) = cfg else {
        return Ok(None);
    };
    if v.is_null() {
        return Ok(None);
    }
    let Some(map) = v.as_object() else {
        return Err("panel_config must be a JSON object or null".into());
    };
    if map.is_empty() {
        return Ok(None);
    }
    let encoded = serde_json::to_vec(v).map_err(|e| format!("invalid panel_config: {e}"))?;
    if encoded.len() > PANEL_CONFIG_MAX_BYTES {
        return Err(format!(
            "panel_config exceeds maximum size of {PANEL_CONFIG_MAX_BYTES} bytes"
        ));
    }
    Ok(Some(v.clone()))
}

/// Maps Rex's terminal names (the creator, `com.superlogical.terminal.shell`,
/// and `com.superlogical.terminal.<method>`) to Kore's. Every other name is
/// returned unchanged.
pub fn canonical_terminal_name(name: &str) -> std::borrow::Cow<'_, str> {
    match name.strip_prefix(REX_TERMINAL_CREATOR) {
        Some("") => TERMINAL_CREATOR.into(),
        Some(rest) if rest.starts_with('.') => format!("{TERMINAL_CREATOR}{rest}").into(),
        _ => name.into(),
    }
}
/// `data_ref_id` of a terminal's output stream (same as Rex).
pub const DATA_REF_TERMINAL: &str = "terminal";
/// Subprotocol for terminal data multiplexed on `/ws` binary frames.
pub const SUBPROTOCOL_TERMINAL_WS: &str = "kore.data.terminal.v2";
/// Subprotocol for terminal state sync over the mosh-style UDP transport.
pub const SUBPROTOCOL_TERMINAL_SSP: &str = "kore.data.terminal.ssp1";
/// Subprotocol for one file's bytes on `/ws` binary frames, the tickets of
/// `kore.terminal.upload_begin` and `download_begin` (Rex: `rex.data.bytes.v1`).
pub const SUBPROTOCOL_BYTES: &str = "kore.data.bytes.v1";

/// Binary frame types and limits of [`SUBPROTOCOL_BYTES`]. They use the
/// 12-byte header of PROTOCOL_V2.md section 2.1; `sub_id` names the stream.
pub mod bytes_frame {
    /// Either direction. Header `seq`: offset of the chunk's first byte.
    /// Payload: 1 to [`MAX_CHUNK`] raw bytes.
    pub const DATA: u8 = 0x0A;
    /// Either direction. Header `seq`: total bytes the sender sent.
    /// Payload: JSON [`super::BytesEnd`].
    pub const END: u8 = 0x0B;
    /// Either direction. Header `seq`: total bytes the receiver lets the
    /// sender have sent so far. Payload: empty.
    pub const CREDIT: u8 = 0x0C;
    pub const MAX_CHUNK: usize = 64 * 1024;
    /// Credit each side has at the start, before any `CREDIT` frame.
    pub const INITIAL_CREDIT: u64 = 256 * 1024;
}

/// The JSON payload of a [`bytes_frame::END`] frame.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BytesEnd {
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<RpcError>,
}

/// Max characters in a session, window, or block label (rex-api/session.set_label.txt).
pub const LABEL_MAX_CHARS: usize = 128;
/// Max bytes in a client label (rex-api/client.set_label.txt).
pub const CLIENT_LABEL_MAX_BYTES: usize = 64;
/// Hex digits in a short ID (rex-api/target.complete.txt).
pub const SHORT_ID_HEX_DIGITS: usize = 6;
/// Accepted length range of an ID-suffix query (rex-api/target.resolve.txt).
pub const ID_SUFFIX_MIN_HEX: usize = 4;
pub const ID_SUFFIX_MAX_HEX: usize = 32;
/// A connection that falls this far behind is closed (rex-api/session.attach_all.txt).
pub const EVENT_BACKLOG_MAX_BYTES: usize = 8 * 1024 * 1024;
/// Largest control message; a larger event is replaced by `event_dropped`.
pub const MAX_MESSAGE_BYTES: usize = 1024 * 1024;
/// A dropped client keeps its ID and attachments this long (rex-api/session.list_clients.txt).
pub const CLIENT_GRACE_SECS: u64 = 60;
/// Undoable closes hold blocks about this long (rex-api/client.undo_close.txt).
pub const UNDO_HOLD_SECS: u64 = 60;
/// Data tickets expire after this long (rex-cli-study/03 section 2.2).
pub const DATA_TICKET_TTL_MS: u32 = 60_000;
/// Max entries in `session.bootstrap` `data_tickets` (rex-api/session.bootstrap.txt).
pub const BOOTSTRAP_DATA_TICKET_KINDS_MAX: usize = 8;
/// Max `idempotency_key` length in bytes (rex-api/session.create.txt).
pub const IDEMPOTENCY_KEY_MAX_BYTES: usize = 128;
/// Kore choice: how long a repeated `idempotency_key` returns the earlier response.
/// How long a repeated `idempotency_key` returns the earlier response (10 minutes;
/// long enough for Agent retries after a timeout or reconnect).
pub const IDEMPOTENCY_TTL_SECS: u64 = 600;
/// Kore choice: a restored session's revision is the persisted one plus this.
pub const REVISION_RESTORE_JUMP: u64 = 1024;
/// Kore choice: the daemon starts a background write of the store once this
/// many revisions, counted across all sessions, are not yet on disk.
pub const REVISION_FLUSH_EVERY: u64 = 512;
// A restart must land above every revision a client may hold.
const _: () = assert!(REVISION_FLUSH_EVERY < REVISION_RESTORE_JUMP);
/// `welcome.protocol` of Kore's control stream (Rex: `rex.control.v1`).
pub const CONTROL_PROTOCOL: &str = "kore.control.v2";
/// `welcome.features` token advertising multi-node federation support.
pub const FEATURE_FEDERATION: &str = "federation";
/// `hello.features` / `welcome.features` token advertising native Ghostty↔Ghostty
/// `GHOSTSNP` snapshots on `TERM_VIEWPORT` (`0x02`) per PROTOCOL_V2.md §2.5.
pub const FEATURE_SNAPSHOT_GHOSTTY_V1: &str = "snapshot.ghostty.v1";
/// Kore's API revision. Kore's revisions are their own namespace, starting
/// at 1; Rex's revision numbers (0 to 31) mean nothing to Kore. The server
/// picks `min(hello.api_revision, KORE_API_REVISION)` and closes with 1008
/// if that is below either side's minimum.
pub const KORE_API_REVISION: u32 = 1;
pub const KORE_API_MIN_REVISION: u32 = 1;

/// The negotiated revision, or `None` for "no common API revision" (1008).
pub fn negotiate_api_revision(client_revision: Option<u32>, client_min: Option<u32>) -> Option<u32> {
    let picked = client_revision.unwrap_or(KORE_API_REVISION).min(KORE_API_REVISION);
    (picked >= KORE_API_MIN_REVISION && picked >= client_min.unwrap_or(0)).then_some(picked)
}

/// Version of the persisted `object_model.json` document.
pub const STORE_SCHEMA_VERSION: u32 = 1;

// ---------------------------------------------------------------------------
// IDs
// ---------------------------------------------------------------------------

/// The entity kind named by an ID's prefix, as in `block:<uuid>`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IdKind {
    Session,
    Window,
    Layer,
    Split,
    Block,
    Client,
    /// An entry in the host list (`host:<uuid>`), not a machine identity.
    Host,
}

impl IdKind {
    pub const ALL: [IdKind; 7] = [
        IdKind::Session,
        IdKind::Window,
        IdKind::Layer,
        IdKind::Split,
        IdKind::Block,
        IdKind::Client,
        IdKind::Host,
    ];

    pub fn prefix(self) -> &'static str {
        match self {
            IdKind::Session => "session",
            IdKind::Window => "window",
            IdKind::Layer => "layer",
            IdKind::Split => "split",
            IdKind::Block => "block",
            IdKind::Client => "client",
            IdKind::Host => "host",
        }
    }

    /// The kind an ID's prefix names, without checking the body.
    pub fn of(id: &str) -> Option<IdKind> {
        let (p, _) = id.split_once(':')?;
        Self::ALL.into_iter().find(|k| k.prefix() == p)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum IdError {
    #[error("id {0:?} has no known `<kind>:` prefix")]
    NoPrefix(String),
    #[error("id {id:?} is a {found} id, expected a {expected} id")]
    WrongKind { id: String, expected: &'static str, found: &'static str },
    #[error("id {0:?} has a malformed body")]
    BadBody(String),
}

fn is_lower_hex(c: u8) -> bool {
    c.is_ascii_digit() || (b'a'..=b'f').contains(&c)
}

/// A well-formed body is a lowercase hyphenated UUID (36 chars) or, for IDs
/// minted before v2.1, exactly 8 lowercase hex digits (`block:abcd1234`).
fn body_is_well_formed(body: &str) -> bool {
    let b = body.as_bytes();
    match b.len() {
        8 => b.iter().copied().all(is_lower_hex),
        36 => b.iter().enumerate().all(|(i, &c)| {
            if matches!(i, 8 | 13 | 18 | 23) {
                c == b'-'
            } else {
                is_lower_hex(c)
            }
        }),
        _ => false,
    }
}

/// Parses a full ID into its kind and body.
pub fn parse_full_id(id: &str) -> Result<(IdKind, &str), IdError> {
    let kind = IdKind::of(id).ok_or_else(|| IdError::NoPrefix(id.to_string()))?;
    let body = &id[kind.prefix().len() + 1..];
    if !body_is_well_formed(body) {
        return Err(IdError::BadBody(id.to_string()));
    }
    Ok((kind, body))
}

/// The hex digits of an ID's body, lowercased, without hyphens.
pub fn id_hex_digits(id: &str) -> String {
    let body = id.split_once(':').map_or(id, |(_, b)| b);
    body.chars().filter(char::is_ascii_hexdigit).map(|c| c.to_ascii_lowercase()).collect()
}

/// The short ID: the last six hex digits of the ID (rex-api/target.complete.txt).
pub fn short_id(id: &str) -> String {
    let hex = id_hex_digits(id);
    hex[hex.len().saturating_sub(SHORT_ID_HEX_DIGITS)..].to_string()
}

/// True if `q` can be an ID-suffix query: 4 to 32 hex digits (rex-api/target.resolve.txt).
pub fn is_id_suffix_query(q: &str) -> bool {
    (ID_SUFFIX_MIN_HEX..=ID_SUFFIX_MAX_HEX).contains(&q.len()) && q.bytes().all(|c| c.is_ascii_hexdigit())
}

/// True if `q` is a suffix query that matches the end of `id`'s hex digits.
pub fn id_matches_suffix(id: &str, q: &str) -> bool {
    is_id_suffix_query(q) && id_hex_digits(id).ends_with(&q.to_ascii_lowercase())
}

/// Formats a 128-bit value as a lowercase hyphenated UUID.
pub fn format_uuid(v: u128) -> String {
    let h = format!("{v:032x}");
    format!("{}-{}-{}-{}-{}", &h[0..8], &h[8..12], &h[12..16], &h[16..20], &h[20..32])
}

/// Builds a UUIDv7 (RFC 9562) from a Unix-milliseconds timestamp and random bits.
/// Rex IDs are UUIDv7, so IDs sort by creation time.
pub fn uuid_v7(unix_ms: u64, random: u128) -> u128 {
    let ms = (unix_ms as u128) & 0xFFFF_FFFF_FFFF;
    let rand_a = (random >> 62) & 0xFFF;
    let rand_b = random & ((1u128 << 62) - 1);
    (ms << 80) | (0x7u128 << 76) | (rand_a << 64) | (0b10u128 << 62) | rand_b
}

/// The default label made from an ID, such as `Window 89abcdef`: the prefix
/// and the last eight hex digits (Kore's reading of rex-api/session.set_window_label.txt).
pub fn default_label(prefix: &str, id: &str) -> String {
    let hex = id_hex_digits(id);
    format!("{prefix} {}", &hex[hex.len().saturating_sub(8)..])
}

macro_rules! typed_id {
    ($(#[$m:meta])* $name:ident, $kind:expr) => {
        $(#[$m])*
        #[derive(Debug, Clone, Default, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
        #[serde(transparent)]
        pub struct $name(pub String);

        impl $name {
            pub const KIND: IdKind = $kind;

            /// Wraps a string without validating it.
            pub fn new(s: impl Into<String>) -> Self {
                Self(s.into())
            }

            /// Mints the ID for a UUID value, such as one from [`uuid_v7`].
            pub fn from_uuid(v: u128) -> Self {
                Self(format!("{}:{}", Self::KIND.prefix(), format_uuid(v)))
            }

            /// Validates the prefix and body.
            pub fn parse(s: &str) -> Result<Self, IdError> {
                let (kind, _) = parse_full_id(s)?;
                if kind != Self::KIND {
                    return Err(IdError::WrongKind {
                        id: s.to_string(),
                        expected: Self::KIND.prefix(),
                        found: kind.prefix(),
                    });
                }
                Ok(Self(s.to_string()))
            }

            pub fn as_str(&self) -> &str {
                &self.0
            }

            pub fn short(&self) -> String {
                short_id(&self.0)
            }

            pub fn is_well_formed(&self) -> bool {
                Self::parse(&self.0).is_ok()
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(&self.0)
            }
        }

        impl From<&str> for $name {
            fn from(s: &str) -> Self {
                Self(s.to_string())
            }
        }
    };
}

typed_id!(/// `session:<uuid>`
    SessionId, IdKind::Session);
typed_id!(/// `window:<uuid>`
    WindowId, IdKind::Window);
typed_id!(/// `layer:<uuid>`
    LayerId, IdKind::Layer);
typed_id!(/// `split:<uuid>`
    SplitId, IdKind::Split);
typed_id!(/// `block:<uuid>` (or a pre-v2.1 `block:<8hex>`)
    BlockId, IdKind::Block);
typed_id!(/// `client:<uuid>`
    ClientId, IdKind::Client);
typed_id!(/// `host:<uuid>`, an entry in the host list
    HostEntryId, IdKind::Host);

/// Any typed ID, used where Rex accepts several kinds (`session.new_split` `anchor_id`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct AnyId(pub String);

impl AnyId {
    pub fn kind(&self) -> Option<IdKind> {
        IdKind::of(&self.0)
    }
}

impl From<&str> for AnyId {
    fn from(s: &str) -> Self {
        Self(s.to_string())
    }
}

/// Identifies the machine and account a server or block runs as: a bare UUID,
/// no prefix (rex-api/session.view.txt `host_id`). As in Rex, two daemons
/// report the same value only when they see the same files, such as nodes
/// sharing an NFS home, and it means nothing else (rex-api/server.status.txt).
/// Kore never routes by it; see [`NodeId`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct HostId(pub String);

/// Kore-only: one daemon in a federation, a bare UUIDv7 kept in the
/// daemon's local state directory. Federated block traffic is routed by
/// `block_id -> node_id -> peer endpoint`. Unlike [`HostId`], no two
/// daemons share one.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct NodeId(pub String);

impl NodeId {
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl From<&str> for NodeId {
    fn from(s: &str) -> Self {
        Self(s.to_string())
    }
}

impl HostId {
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl From<&str> for HostId {
    fn from(s: &str) -> Self {
        Self(s.to_string())
    }
}

// ---------------------------------------------------------------------------
// Serde helpers
// ---------------------------------------------------------------------------

/// Accepts `null` as the default value (Rex arrays are typed `null | array`).
fn null_default<'de, D, T>(d: D) -> Result<T, D::Error>
where
    D: Deserializer<'de>,
    T: Default + Deserialize<'de>,
{
    Ok(Option::<T>::deserialize(d)?.unwrap_or_default())
}

/// Keeps an explicit JSON `null` as `Some(Value::Null)`, so "absent" and "null" differ.
fn present_value<'de, D: Deserializer<'de>>(d: D) -> Result<Option<Value>, D::Error> {
    Value::deserialize(d).map(Some)
}

/// "Draw a direction you don't know as 'horizontal'" (rex-api/session.view.txt).
fn lenient_direction<'de, D: Deserializer<'de>>(d: D) -> Result<SplitDirection, D::Error> {
    let s = Option::<String>::deserialize(d)?;
    Ok(if s.as_deref() == Some("vertical") { SplitDirection::Vertical } else { SplitDirection::Horizontal })
}

/// "Draw a state you don't know as normal"; normal is left out (rex-api/session.view.txt).
fn lenient_layer_state<'de, D: Deserializer<'de>>(d: D) -> Result<Option<LayerState>, D::Error> {
    let s = Option::<String>::deserialize(d)?;
    Ok(if s.as_deref() == Some("minimized") { Some(LayerState::Minimized) } else { None })
}

// ---------------------------------------------------------------------------
// Enums
// ---------------------------------------------------------------------------

/// `horizontal` puts `before` left of `after`; `vertical` puts it above.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SplitDirection {
    Horizontal,
    Vertical,
}

/// Which part of a new split the new blocks take.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Side {
    Before,
    After,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FocusDirection {
    Left,
    Right,
    Up,
    Down,
}

/// "Draw a kind you don't know as 'floating'" (rex-api/session.view.txt).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LayerKind {
    Tiled,
    #[serde(other)]
    Floating,
}

/// Request-side layer state; unknown values fail with `bad_request`
/// (rex-api/session.set_layer_state.txt).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LayerState {
    Normal,
    Minimized,
}

/// "Treat a value you don't know as 'detached'" (rex-api/session.list_blocks.txt).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Placement {
    Placed,
    #[serde(other)]
    Detached,
}

/// `session` or `all` (rex-api/session.attach_all.txt). Other values fail with `bad_request`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EventScope {
    Session,
    All,
}

/// `take` or `request` (rex-api/session.own_block.txt).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OwnMode {
    Take,
    Request,
}

/// "Treat a missing or unknown value as connected" (rex-api/session.list_clients.txt).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConnectionState {
    Lost,
    #[serde(other)]
    Connected,
}

/// What sort of program a client is (rex-api/session.list_clients.txt).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClientKind {
    App,
    Cli,
    Agent,
    #[serde(other)]
    Other,
}

/// What a client runs on (rex-api/session.list_clients.txt).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Platform {
    Macos,
    Ios,
    Linux,
    Windows,
    Freebsd,
    Web,
    #[serde(other)]
    Other,
}

/// What a target query may name (rex-api/target.resolve.txt). The daemon
/// rejects `unknown` in requests; clients skip candidates of unknown kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TargetKind {
    Session,
    Window,
    Block,
    Client,
    #[serde(other)]
    Unknown,
}

/// "Treat a value you don't know as 'not_found'" (rex-api/target.resolve.txt).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResolveStatus {
    Resolved,
    Ambiguous,
    #[serde(other)]
    NotFound,
}

/// What a completion value is (rex-api/target.complete.txt).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CompletionForm {
    Label,
    Ordinal,
    Id,
}

// ---------------------------------------------------------------------------
// Geometry
// ---------------------------------------------------------------------------

/// `[x, y, w, h]` as fractions of the window's width and height.
pub type Rect = [f64; 4];

/// The whole window.
pub const FULL_RECT: Rect = [0.0, 0.0, 1.0, 1.0];

/// Floating-layer bounds as either `[x, y, w, h]` or `{x, y, w, h}`
/// (rex-api/session.new_layer.txt). Kore always answers with the array form.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum BoundsInput {
    Array(Rect),
    Object { x: f64, y: f64, w: f64, h: f64 },
}

impl BoundsInput {
    pub fn rect(&self) -> Rect {
        match *self {
            BoundsInput::Array(r) => r,
            BoundsInput::Object { x, y, w, h } => [x, y, w, h],
        }
    }

    /// Bounds must be finite, have positive size, and fit inside the window.
    pub fn validate(&self) -> Result<Rect, &'static str> {
        const EPS: f64 = 1e-9;
        let r = self.rect();
        let [x, y, w, h] = r;
        if !r.iter().all(|v| v.is_finite()) {
            return Err("bounds must be finite numbers");
        }
        if w <= 0.0 || h <= 0.0 {
            return Err("bounds width and height must be greater than 0");
        }
        if x < -EPS || y < -EPS || x + w > 1.0 + EPS || y + h > 1.0 + EPS {
            return Err("bounds must fit inside the window");
        }
        Ok(r)
    }
}

/// Divides `rect` between a split's `before` and `after` sides.
pub fn split_rect(rect: Rect, direction: SplitDirection, ratio: f64) -> (Rect, Rect) {
    let [x, y, w, h] = rect;
    match direction {
        SplitDirection::Horizontal => ([x, y, w * ratio, h], [x + w * ratio, y, w * (1.0 - ratio), h]),
        SplitDirection::Vertical => ([x, y, w, h * ratio], [x, y + h * ratio, w, h * (1.0 - ratio)]),
    }
}

/// A split ratio is valid when it is strictly between 0 and 1.
pub fn ratio_is_valid(r: f64) -> bool {
    r.is_finite() && r > 0.0 && r < 1.0
}

// ---------------------------------------------------------------------------
// Layout specs (request input)
// ---------------------------------------------------------------------------

/// A node of a layout to create: `{"block": {...}}` or `{"split": {...}}`
/// (rex-api/session.new_window.txt).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum LayoutSpec {
    Block(BlockSpec),
    Split(Box<SplitSpec>),
}

/// One new block in a layout.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BlockSpec {
    #[serde(default = "default_terminal_flavor")]
    pub flavor: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub options: Option<Value>,
    /// Kore-only: polymorphic panel configuration (e.g. `{"path": "/dir"}` for `file`,
    /// `{"url": "http://localhost:3000"}` for `browser`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub panel_config: Option<Value>,
    /// Kore-only: the federated node to run the block on, by `node_id`,
    /// host-list label, node address, v2.0 host name, or a `host_id` exactly
    /// one node has, tried in that order ([`resolve_block_host`]). Left out
    /// runs it on the session's home.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
}

/// A node `BlockSpec.host` can name: the home itself and every host-list
/// peer, up or down. A peer's `node_id` is the one last learned from its
/// link, which the daemon persists in the peer credential store keyed by
/// host `id`; it is empty for a peer whose link never came up.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HostCandidate {
    pub node_id: NodeId,
    /// Its host-list label, if it has an entry.
    pub label: Option<String>,
    /// Its host-list `endpoints`, as written there.
    pub endpoints: Vec<String>,
    pub host_id: Option<HostId>,
    /// Its v2.0 host name (`--host-id`, the hostname), accepted as an alias
    /// of its `node_id` ("Migration", step 6).
    pub legacy_alias: Option<String>,
}

/// Resolves `BlockSpec.host` and `NewBlockRequest.host`. The steps are
/// tried in order, stopping at the first that matches anything: `node_id`,
/// label ignoring case, an exact endpoint, the v2.0 alias, `host_id`. A step
/// that matches several nodes fails with `bad_request` (ambiguous; a
/// `host_id` shared by an NFS cluster is the usual case), and no match
/// fails with `not_found`. A match on a peer whose `node_id` was never
/// learned fails with `host_unreachable`: it names a real host that can't
/// run anything yet. (A peer that is known but down resolves; the caller's
/// reachability check then answers `host_unreachable`.)
pub fn resolve_block_host(query: &str, nodes: &[HostCandidate]) -> Result<NodeId, RpcError> {
    type Step = fn(&HostCandidate, &str) -> bool;
    let steps: [(&str, Step); 5] = [
        ("node_id", |n, q| !n.node_id.is_empty() && n.node_id.0 == q),
        ("label", |n, q| n.label.as_deref().is_some_and(|l| l.to_lowercase() == q.to_lowercase())),
        ("endpoint", |n, q| n.endpoints.iter().any(|e| e == q)),
        ("v2.0 host name", |n, q| n.legacy_alias.as_deref() == Some(q)),
        ("host_id", |n, q| n.host_id.as_ref().is_some_and(|h| h.0 == q)),
    ];
    for (what, matches) in steps {
        let found: Vec<&HostCandidate> = nodes.iter().filter(|n| matches(n, query)).collect();
        match found.as_slice() {
            [] => continue,
            [one] if one.node_id.is_empty() => {
                return Err(RpcError::new(ErrorCode::HostUnreachable, format!("host {query:?} has never connected")));
            }
            [one] => return Ok(one.node_id.clone()),
            _ => return Err(RpcError::new(ErrorCode::BadRequest, format!("host {query:?} matches {} nodes by {what}", found.len()))),
        }
    }
    Err(RpcError::new(ErrorCode::NotFound, format!("no node is named {query:?}")))
}

/// A split of two layout nodes.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SplitSpec {
    pub direction: SplitDirection,
    pub before: LayoutSpec,
    pub after: LayoutSpec,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ratio: Option<f64>,
}

impl LayoutSpec {
    /// A one-block layout of the given flavor.
    pub fn block(flavor: impl Into<String>) -> Self {
        LayoutSpec::Block(BlockSpec {
            flavor: flavor.into(),
            label: None,
            options: None,
            panel_config: None,
            host: None,
        })
    }

    /// The block specs in layout order: each split's `before` ahead of its `after`.
    pub fn blocks(&self) -> Vec<&BlockSpec> {
        let mut out = Vec::new();
        fn walk<'a>(n: &'a LayoutSpec, out: &mut Vec<&'a BlockSpec>) {
            match n {
                LayoutSpec::Block(b) => out.push(b),
                LayoutSpec::Split(s) => {
                    walk(&s.before, out);
                    walk(&s.after, out);
                }
            }
        }
        walk(self, &mut out);
        out
    }

    /// The checks Rex makes before creating any block (`bad_request` on failure).
    pub fn validate(&self) -> Result<(), String> {
        match self {
            LayoutSpec::Block(b) => {
                if b.flavor.trim().is_empty() {
                    return Err("layout block needs a flavor".into());
                }
                if let Some(l) = &b.label {
                    validate_label(l, LABEL_MAX_CHARS)?;
                }
                validate_panel_config(b.panel_config.as_ref())?;
                Ok(())
            }
            LayoutSpec::Split(s) => {
                if let Some(r) = s.ratio {
                    if !ratio_is_valid(r) {
                        return Err(format!("split ratio {r} must be greater than 0 and less than 1"));
                    }
                }
                s.before.validate()?;
                s.after.validate()
            }
        }
    }
}

/// Label rules shared by sessions, windows, and blocks: trimmed, at most
/// `max_chars` characters, no control characters (rex-api/session.set_label.txt).
pub fn validate_label(label: &str, max_chars: usize) -> Result<String, String> {
    let t = label.trim();
    if t.chars().count() > max_chars {
        return Err(format!("label is longer than {max_chars} characters"));
    }
    if t.chars().any(char::is_control) {
        return Err("label contains a control character".into());
    }
    Ok(t.to_string())
}

// ---------------------------------------------------------------------------
// Authoritative entities (daemon state and the persisted store)
// ---------------------------------------------------------------------------

/// A split-tree node as the daemon stores it. Geometry is derived, not stored.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TreeNode {
    Block {
        block_id: BlockId,
    },
    Split {
        split_id: SplitId,
        direction: SplitDirection,
        ratio: f64,
        before: Box<TreeNode>,
        after: Box<TreeNode>,
    },
}

impl TreeNode {
    /// Block IDs in layout order.
    pub fn block_ids(&self) -> Vec<&BlockId> {
        let mut out = Vec::new();
        fn walk<'a>(n: &'a TreeNode, out: &mut Vec<&'a BlockId>) {
            match n {
                TreeNode::Block { block_id } => out.push(block_id),
                TreeNode::Split { before, after, .. } => {
                    walk(before, out);
                    walk(after, out);
                }
            }
        }
        walk(self, &mut out);
        out
    }

    /// Split IDs in layout order (each split ahead of its children).
    pub fn split_ids(&self) -> Vec<&SplitId> {
        let mut out = Vec::new();
        fn walk<'a>(n: &'a TreeNode, out: &mut Vec<&'a SplitId>) {
            if let TreeNode::Split { split_id, before, after, .. } = n {
                out.push(split_id);
                walk(before, out);
                walk(after, out);
            }
        }
        walk(self, &mut out);
        out
    }

    pub fn contains_block(&self, id: &BlockId) -> bool {
        self.block_ids().into_iter().any(|b| b == id)
    }

    /// Projects the node into the view form, with each node's rect.
    pub fn to_view(&self, rect: Rect) -> ViewLayoutNode {
        match self {
            TreeNode::Block { block_id } => ViewLayoutNode { rect, block_id: Some(block_id.clone()), split: None },
            TreeNode::Split { split_id, direction, ratio, before, after } => {
                let (rb, ra) = split_rect(rect, *direction, *ratio);
                ViewLayoutNode {
                    rect,
                    block_id: None,
                    split: Some(Box::new(ViewSplit {
                        split_id: split_id.clone(),
                        direction: *direction,
                        ratio: *ratio,
                        before: before.to_view(rb),
                        after: after.to_view(ra),
                    })),
                }
            }
        }
    }
}

/// A layer: the window's tiled layout (always first) or a floating layer.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LayerEntity {
    pub layer_id: LayerId,
    pub kind: LayerKind,
    /// `[0,0,1,1]` for the tiled layer.
    pub bounds: Rect,
    /// `None` is normal. Only a floating layer can be minimized.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<LayerState>,
    /// `None` when the layer is empty (only the tiled layer may be empty).
    #[serde(default)]
    pub root: Option<TreeNode>,
    /// The block focus returns to when this layer regains focus.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_focused_block_id: Option<BlockId>,
}

impl LayerEntity {
    pub fn block_ids(&self) -> Vec<&BlockId> {
        self.root.as_ref().map(TreeNode::block_ids).unwrap_or_default()
    }
}

/// A window (a tab): a tiled layer plus floating layers, back to front.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WindowEntity {
    pub window_id: WindowId,
    pub label: String,
    pub layers: Vec<LayerEntity>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub focused_block_id: Option<BlockId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tiled_zoomed_block_id: Option<BlockId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub zoomed_block_id: Option<BlockId>,
    /// Layers in the order they last had focus, most recent last. Closing or
    /// minimizing the focused layer returns focus to the one before it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub layer_focus_order: Vec<LayerId>,
}

impl WindowEntity {
    /// Every block in the window in layout order: tiled layout, then floating layers back to front.
    pub fn block_ids(&self) -> Vec<&BlockId> {
        self.layers.iter().flat_map(LayerEntity::block_ids).collect()
    }

    pub fn layer_of(&self, id: &BlockId) -> Option<&LayerEntity> {
        self.layers.iter().find(|l| l.root.as_ref().is_some_and(|r| r.contains_block(id)))
    }
}

/// A session: ordered windows, the active window, and detached blocks.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionEntity {
    pub session_id: SessionId,
    pub label: String,
    /// The label the server chose at creation; an empty `set_label` restores it.
    pub auto_label: String,
    pub revision: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_window_id: Option<WindowId>,
    #[serde(default)]
    pub windows: Vec<WindowEntity>,
    /// Running blocks that are in no window, sorted by ID.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub detached_block_ids: Vec<BlockId>,
}

impl SessionEntity {
    /// Projects the session into its `session.view` snapshot. `block` supplies
    /// each block's summary, including runtime-only fields such as `owner`.
    pub fn view(&self, block: &dyn Fn(&BlockId) -> BlockView) -> SessionView {
        SessionView {
            revision: self.revision,
            session_id: self.session_id.clone(),
            label: self.label.clone(),
            active_window_id: self.active_window_id.clone(),
            windows: self
                .windows
                .iter()
                .map(|w| WindowView {
                    window_id: w.window_id.clone(),
                    label: w.label.clone(),
                    focused_block_id: w.focused_block_id.clone(),
                    layers: w
                        .layers
                        .iter()
                        .map(|l| LayerView {
                            layer_id: l.layer_id.clone(),
                            kind: l.kind,
                            bounds: l.bounds,
                            layout: l.root.as_ref().map(|r| r.to_view(l.bounds)),
                            blocks: l.block_ids().into_iter().map(block).collect(),
                            state: l.state.filter(|s| *s == LayerState::Minimized),
                        })
                        .collect(),
                    tiled_zoomed_block_id: w.tiled_zoomed_block_id.clone(),
                    zoomed_block_id: w.zoomed_block_id.clone(),
                })
                .collect(),
        }
    }

    /// The window holding a block, if it is placed.
    pub fn window_of(&self, id: &BlockId) -> Option<&WindowEntity> {
        self.windows.iter().find(|w| w.block_ids().contains(&id))
    }

    /// One-based window position, as `target.resolve` uses it.
    pub fn window_ordinal(&self, id: &WindowId) -> Option<usize> {
        self.windows.iter().position(|w| &w.window_id == id).map(|i| i + 1)
    }
}

/// A block's persisted identity. Ownership, clients, and held undo state are
/// runtime-only and are not persisted.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BlockEntity {
    pub block_id: BlockId,
    pub session_id: SessionId,
    pub label: String,
    pub creator_name: String,
    pub flavor: String,
    /// Rex's meaning: whether the block sees the same files as a given
    /// daemon. Empty for a migrated remote block whose node hasn't answered.
    #[serde(default, skip_serializing_if = "HostId::is_empty")]
    pub host_id: HostId,
    /// Kore federation: the node running the block, the routing key. `None`
    /// only for a migrated v2.0 remote leaf whose node hasn't answered yet
    /// ("Migration", step 3); such a block is unreachable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node_id: Option<NodeId>,
    /// Migration only: the v2.0 `node_ip` that `LayoutTree.remote_blocks`
    /// gave for a remote leaf whose node's `node_id` wasn't known yet. The
    /// block is bound to that peer: only that peer can claim it, and it is
    /// removed only when that peer answers without it. Cleared once
    /// `node_id` is set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub legacy_node_ip: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub options: Option<Value>,
    /// Kore-only: persisted polymorphic panel configuration (`path`, `url`, etc.).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub panel_config: Option<Value>,
    #[serde(default)]
    pub created_at_ms: u64,
    /// Set once the block's program exited and the block was kept open
    /// ("Program exit", Kept). Written synchronously with the exit, so a
    /// restart keeps the block exited instead of making it dormant.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_exit: Option<LastExit>,
}

/// A kept block's exit, as `kore.terminal.process` reports it in `last_exit`
/// (rex-api/com.superlogical.terminal.process.txt).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LastExit {
    pub exit_code: i32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// The daemon's persisted object model (`<state_dir>/object_model.json`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ObjectModelStore {
    pub schema: u32,
    /// This daemon's Rex-style `host_id`.
    pub host_id: HostId,
    /// This daemon's federation node.
    pub node_id: NodeId,
    /// Sessions in `session.list` order.
    #[serde(default)]
    pub sessions: Vec<SessionEntity>,
    /// Every block of every session, sorted by ID.
    #[serde(default)]
    pub blocks: Vec<BlockEntity>,
}

impl ObjectModelStore {
    pub fn new(host_id: HostId, node_id: NodeId) -> Self {
        Self { schema: STORE_SCHEMA_VERSION, host_id, node_id, sessions: Vec::new(), blocks: Vec::new() }
    }

    /// Whether this daemon runs the block.
    pub fn is_local(&self, b: &BlockEntity) -> bool {
        b.node_id.as_ref() == Some(&self.node_id)
    }

    /// A federated node's link went up or down. `reachable` is part of
    /// `session.view`, so every session with a placed block on that node
    /// gets a new revision; the daemon sends `session_view_changed` for each
    /// and records each with [`FlushTracker::record`]. Returns the sessions
    /// and their new revisions.
    pub fn raise_revisions_for_node(&mut self, node: &NodeId) -> Vec<(SessionId, u64)> {
        let on_node: BTreeSet<&BlockId> =
            self.blocks.iter().filter(|b| b.node_id.as_ref() == Some(node)).map(|b| &b.block_id).collect();
        let mut out = Vec::new();
        for s in &mut self.sessions {
            if s.windows.iter().any(|w| w.block_ids().iter().any(|id| on_node.contains(id))) {
                s.revision += 1;
                out.push((s.session_id.clone(), s.revision));
            }
        }
        out
    }

    /// Every revision jumps ahead so clients see restored views as newer
    /// (rex-api/session.view.txt). A booting daemon calls [`Self::restore`]
    /// instead, which also forces the write-back.
    pub fn restore_revisions(&mut self) {
        for s in &mut self.sessions {
            s.revision = s.revision.saturating_add(REVISION_RESTORE_JUMP);
        }
    }

    /// Boot step 1: jump every revision. The result can't serve requests
    /// until [`RestoredStore::persist`] has written the jumped revisions, so
    /// a second restart can never restore the same revisions again.
    pub fn restore(mut self) -> RestoredStore {
        self.restore_revisions();
        RestoredStore(self)
    }

    pub fn block(&self, id: &BlockId) -> Option<&BlockEntity> {
        self.blocks.iter().find(|b| &b.block_id == id)
    }

    /// Checks the model invariants listed in PROTOCOL_V2.md. Returns the first violation.
    pub fn check_invariants(&self) -> Result<(), String> {
        let known: BTreeMap<&BlockId, &BlockEntity> = self.blocks.iter().map(|b| (&b.block_id, b)).collect();
        if known.len() != self.blocks.len() {
            return Err("duplicate block in store".into());
        }
        let mut seen_blocks: BTreeSet<&BlockId> = BTreeSet::new();
        let mut seen_ids: BTreeSet<&str> = BTreeSet::new();
        let mut session_ids = BTreeSet::new();
        for s in &self.sessions {
            if !session_ids.insert(&s.session_id) {
                return Err(format!("duplicate session {}", s.session_id));
            }
            match (&s.active_window_id, s.windows.is_empty()) {
                (None, false) => return Err(format!("{}: has windows but no active window", s.session_id)),
                (Some(a), _) if !s.windows.iter().any(|w| &w.window_id == a) => {
                    return Err(format!("{}: active window {a} is not in the session", s.session_id))
                }
                _ => {}
            }
            for w in &s.windows {
                if !seen_ids.insert(w.window_id.as_str()) {
                    return Err(format!("duplicate window {}", w.window_id));
                }
                let Some(first) = w.layers.first() else {
                    return Err(format!("{}: window has no layers", w.window_id));
                };
                if first.kind != LayerKind::Tiled || first.bounds != FULL_RECT || first.state == Some(LayerState::Minimized) {
                    return Err(format!("{}: first layer must be a normal tiled layer at [0,0,1,1]", w.window_id));
                }
                for l in &w.layers {
                    if !seen_ids.insert(l.layer_id.as_str()) {
                        return Err(format!("duplicate layer {}", l.layer_id));
                    }
                }
                for l in &w.layers[1..] {
                    if l.kind != LayerKind::Floating {
                        return Err(format!("{}: only the first layer may be tiled", l.layer_id));
                    }
                    if l.root.is_none() {
                        return Err(format!("{}: an empty floating layer must be removed", l.layer_id));
                    }
                    BoundsInput::Array(l.bounds).validate().map_err(|e| format!("{}: {e}", l.layer_id))?;
                }
                if w.layers.iter().all(|l| l.state == Some(LayerState::Minimized) || l.root.is_none()) {
                    return Err(format!("{}: a window must keep a visible block", w.window_id));
                }
                for l in &w.layers {
                    if let Some(root) = &l.root {
                        for sp in root.split_ids() {
                            if !seen_ids.insert(sp.as_str()) {
                                return Err(format!("duplicate split {sp}"));
                            }
                        }
                        check_ratios(root)?;
                    }
                }
                let ids = w.block_ids();
                for id in &ids {
                    let Some(b) = known.get(id) else {
                        return Err(format!("{}: block {id} is not in the store", w.window_id));
                    };
                    if b.session_id != s.session_id {
                        return Err(format!("block {id} is placed in {} but belongs to {}", s.session_id, b.session_id));
                    }
                    if !seen_blocks.insert(id) {
                        return Err(format!("block {id} is placed twice"));
                    }
                }
                for (name, f) in [("focused_block_id", &w.focused_block_id), ("zoomed_block_id", &w.zoomed_block_id)] {
                    if let Some(f) = f {
                        if !ids.contains(&f) {
                            return Err(format!("{}: {name} {f} is not in the window", w.window_id));
                        }
                    }
                }
                if let Some(z) = &w.zoomed_block_id {
                    if w.focused_block_id.as_ref() != Some(z) {
                        return Err(format!("{}: zoomed_block_id must be the focused block", w.window_id));
                    }
                    // "If it equals tiled_zoomed_block_id, draw it as that
                    // field says. Otherwise it is in a floating layer."
                    if w.tiled_zoomed_block_id.as_ref() != Some(z)
                        && !w.layer_of(z).is_some_and(|l| l.kind == LayerKind::Floating)
                    {
                        return Err(format!("{}: zoomed_block_id {z} is tiled but not the tiled zoom", w.window_id));
                    }
                }
                if let Some(f) = &w.focused_block_id {
                    if w.layer_of(f).is_some_and(|l| l.state == Some(LayerState::Minimized)) {
                        return Err(format!("{}: focused_block_id {f} is in a minimized layer", w.window_id));
                    }
                }
                if let Some(t) = &w.tiled_zoomed_block_id {
                    if !first.root.as_ref().is_some_and(|r| r.contains_block(t)) {
                        return Err(format!("{}: tiled_zoomed_block_id {t} is not in the tiled layer", w.window_id));
                    }
                    // The focused block, if zoomed, is zoomed_block_id; so
                    // with focus on the tiled zoom the two are equal.
                    if w.focused_block_id.as_ref() == Some(t) && w.zoomed_block_id.as_ref() != Some(t) {
                        return Err(format!("{}: focus is on the tiled zoom {t}, so zoomed_block_id must equal it", w.window_id));
                    }
                    // The tiled zoom "ends when focus moves to a different
                    // block of the layout" (rex-api/session.zoom_block.txt):
                    // focus is on it or in a floating layer.
                    if let Some(f) = w.focused_block_id.as_ref().filter(|f| *f != t) {
                        if w.layer_of(f).is_some_and(|l| l.kind == LayerKind::Tiled) {
                            return Err(format!("{}: focus is on tiled block {f}, which ends the tiled zoom of {t}", w.window_id));
                        }
                    }
                }
            }
            for id in &s.detached_block_ids {
                let Some(b) = known.get(id) else {
                    return Err(format!("detached block {id} is not in the store"));
                };
                if b.session_id != s.session_id {
                    return Err(format!("detached block {id} belongs to {}", b.session_id));
                }
                if !seen_blocks.insert(id) {
                    return Err(format!("block {id} is both placed and detached"));
                }
            }
        }
        for b in &self.blocks {
            if !session_ids.contains(&b.session_id) {
                return Err(format!("block {} belongs to unknown session {}", b.block_id, b.session_id));
            }
            if let Err(e) = validate_panel_config(b.panel_config.as_ref()) {
                return Err(format!("block {}: {e}", b.block_id));
            }
            if !seen_blocks.contains(&b.block_id) {
                return Err(format!("block {} is neither placed nor detached", b.block_id));
            }
        }
        Ok(())
    }
}

/// What [`ObjectModelStore::remove_block`] changed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemovedBlock {
    pub session_id: SessionId,
    /// The window the block was in, if it was placed.
    pub window_id: Option<WindowId>,
    /// True if that window closed because it had no blocks left.
    pub window_closed: bool,
    /// The session's new revision if the view changed (a placed block).
    pub revision: Option<u64>,
}

/// What the boot scan found for one block whose PTY or checkpoint is on
/// this node. `home` is the `node_id` of the daemon whose store holds the
/// block, read from the shim's stored metadata (`ShimStoredMeta.home_node_id`)
/// or the checkpoint's, where the node wrote it when the home asked it to
/// start the PTY. `None` for a shim or checkpoint written before v2.1,
/// which counts as this node's own.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LocalPty {
    /// A shim with a running program.
    Live { home: Option<NodeId> },
    /// No running program, but a VT checkpoint: the block stays as a
    /// dormant block that `kore.terminal.wake` (or input) restarts.
    Checkpoint { home: Option<NodeId> },
}

impl LocalPty {
    pub fn home(&self) -> Option<&NodeId> {
        match self {
            LocalPty::Live { home } | LocalPty::Checkpoint { home } => home.as_ref(),
        }
    }

    fn set_home(&mut self, to: &NodeId) {
        match self {
            LocalPty::Live { home } | LocalPty::Checkpoint { home } => *home = Some(to.clone()),
        }
    }
}

/// The plan of boot steps 3 and 4 that [`ObjectModelStore::reconcile_boot`]
/// made. Its fields are private and it has no other constructor, so a plan
/// only ever comes from `reconcile_boot`, inside the [`UnappliedBoot`] that
/// also holds the store it was made for. Read it with the accessors.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BootReconciliation {
    removed: Vec<RemovedBlock>,
    dormant: Vec<BlockId>,
    exited: Vec<BlockId>,
    reap: Vec<BlockId>,
    delete_checkpoints: Vec<BlockId>,
    foreign: Vec<(BlockId, NodeId)>,
}

impl BootReconciliation {
    fn empty() -> Self {
        Self { removed: Vec::new(), dormant: Vec::new(), exited: Vec::new(), reap: Vec::new(), delete_checkpoints: Vec::new(), foreign: Vec::new() }
    }

    /// Store blocks with no PTY and no checkpoint, removed from the store.
    pub fn removed(&self) -> &[RemovedBlock] {
        &self.removed
    }

    /// Local blocks that stay dormant.
    pub fn dormant(&self) -> &[BlockId] {
        &self.dormant
    }

    /// Local blocks kept open after their program exited
    /// ([`BlockEntity::last_exit`]). They stay exited, never dormant.
    pub fn exited(&self) -> &[BlockId] {
        &self.exited
    }

    /// Running PTYs homed on this node that the store doesn't name. The
    /// daemon hangs them up and removes their sockets.
    pub fn reap(&self) -> &[BlockId] {
        &self.reap
    }

    /// Checkpoints homed on this node that the store doesn't name. The
    /// daemon deletes them.
    pub fn delete_checkpoints(&self) -> &[BlockId] {
        &self.delete_checkpoints
    }

    /// PTYs and checkpoints homed on another daemon. They are left as they
    /// are until that home's ID list arrives over the peer link (boot step 5).
    pub fn foreign(&self) -> &[(BlockId, NodeId)] {
        &self.foreign
    }
}

/// A store whose boot plan is made but not yet carried out: what
/// [`ObjectModelStore::reconcile_boot`] returns. It pairs the plan with the
/// store it was made for, so neither can be used with another. The daemon
/// hangs up every PTY in [`BootReconciliation::reap`], deletes every
/// checkpoint in [`BootReconciliation::delete_checkpoints`], and then calls
/// [`Self::applied`].
#[derive(Debug, Clone, PartialEq)]
#[must_use = "carry out the plan's reaps and deletions, then call applied"]
pub struct UnappliedBoot {
    store: ObjectModelStore,
    plan: BootReconciliation,
}

impl UnappliedBoot {
    pub fn plan(&self) -> &BootReconciliation {
        &self.plan
    }

    /// The reconciled store, for the `check_invariants` the daemon runs
    /// before boot step 6.
    pub fn store(&self) -> &ObjectModelStore {
        &self.store
    }

    /// Acknowledges the plan: the daemon has hung up every PTY in its
    /// `reap` and deleted every checkpoint in its `delete_checkpoints`.
    /// They are removed from `local`, the PTY manager's current state,
    /// which the daemon keeps passing to [`BootedStore::reconcile_home_list`].
    pub fn applied(self, local: &mut BTreeMap<BlockId, LocalPty>) -> BootedStore {
        for id in self.plan.reap.iter().chain(&self.plan.delete_checkpoints) {
            local.remove(id);
        }
        BootedStore(self.store)
    }
}

fn remove_leaf(node: TreeNode, id: &BlockId) -> Option<TreeNode> {
    match node {
        TreeNode::Block { ref block_id } if block_id == id => None,
        TreeNode::Block { .. } => Some(node),
        TreeNode::Split { split_id, direction, ratio, before, after } => {
            match (remove_leaf(*before, id), remove_leaf(*after, id)) {
                (Some(b), Some(a)) => Some(TreeNode::Split { split_id, direction, ratio, before: Box::new(b), after: Box::new(a) }),
                (one, other) => one.or(other),
            }
        }
    }
}

impl ObjectModelStore {
    /// Takes a block out of the store, as a close that is never undone or a
    /// program exit does: its leaf goes and the parent split collapses, an
    /// empty floating layer is removed, and a window left with no blocks
    /// closes (the next window becomes active, or the previous one if it was
    /// last; rex-api/session.close_window.txt). Focus moves to the window's
    /// most recently focused remaining layer. If only minimized layers are
    /// left, the frontmost one is restored (Kore choice), keeping invariant 4.
    pub fn remove_block(&mut self, id: &BlockId) -> Option<RemovedBlock> {
        let pos = self.blocks.iter().position(|b| &b.block_id == id)?;
        let session_id = self.blocks.remove(pos).session_id;
        let s = self.sessions.iter_mut().find(|s| s.session_id == session_id)?;
        if let Some(i) = s.detached_block_ids.iter().position(|d| d == id) {
            s.detached_block_ids.remove(i);
            return Some(RemovedBlock { session_id, window_id: None, window_closed: false, revision: None });
        }
        let wi = s.windows.iter().position(|w| w.block_ids().contains(&id))?;
        let w = &mut s.windows[wi];
        let window_id = w.window_id.clone();
        for l in &mut w.layers {
            if let Some(root) = l.root.take() {
                l.root = remove_leaf(root, id);
            }
            if l.last_focused_block_id.as_ref() == Some(id) {
                l.last_focused_block_id = None;
            }
        }
        let tiled = w.layers.remove(0);
        w.layers.retain(|l| l.root.is_some());
        w.layers.insert(0, tiled);
        let live: BTreeSet<LayerId> = w.layers.iter().map(|l| l.layer_id.clone()).collect();
        w.layer_focus_order.retain(|l| live.contains(l));
        for z in [&mut w.zoomed_block_id, &mut w.tiled_zoomed_block_id] {
            if z.as_ref() == Some(id) {
                *z = None;
            }
        }
        let window_closed = w.block_ids().is_empty();
        if window_closed {
            s.windows.remove(wi);
            if s.active_window_id.as_ref() == Some(&window_id) {
                s.active_window_id = s.windows.get(wi).or_else(|| s.windows.last()).map(|w| w.window_id.clone());
            }
        } else {
            if w.layers.iter().all(|l| l.root.is_none() || l.state == Some(LayerState::Minimized)) {
                if let Some(l) = w.layers.iter_mut().rev().find(|l| l.root.is_some()) {
                    l.state = None;
                }
            }
            if w.focused_block_id.as_ref() == Some(id) || w.focused_block_id.is_none() {
                let visible = |l: &LayerEntity| l.root.is_some() && l.state != Some(LayerState::Minimized);
                let from_order = w
                    .layer_focus_order
                    .iter()
                    .rev()
                    .filter_map(|lid| w.layers.iter().find(|l| &l.layer_id == lid))
                    .find(|l| visible(l));
                let layer = from_order.or_else(|| w.layers.iter().find(|l| visible(l)));
                // Focus that returns to the tiled layer under a tiled zoom
                // lands on the zoomed block, the one that layer shows.
                let tiled_zoom = w.tiled_zoomed_block_id.clone();
                w.focused_block_id = layer.and_then(|l| {
                    tiled_zoom
                        .filter(|_| l.kind == LayerKind::Tiled)
                        .or_else(|| l.last_focused_block_id.clone())
                        .or_else(|| l.block_ids().first().map(|b| (*b).clone()))
                });
                // zoomed_block_id is "the focused block, if it is zoomed":
                // focus that returns to the tiled zoom makes it the zoom
                // again; focus anywhere else ends a floating zoom.
                if w.focused_block_id.is_some() && w.focused_block_id == w.tiled_zoomed_block_id {
                    w.zoomed_block_id = w.tiled_zoomed_block_id.clone();
                } else if w.zoomed_block_id != w.focused_block_id {
                    w.zoomed_block_id = None;
                }
            }
        }
        s.revision += 1;
        Some(RemovedBlock { session_id, window_id: Some(window_id), window_closed, revision: Some(s.revision) })
    }

    /// Boot reconciliation, run on every start after the store is loaded
    /// and before [`Self::restore`]'s write-back. `local` is what the PTY
    /// manager found on this node: running shims and VT checkpoints, by
    /// block ID, each with its home. Blocks this store places on other
    /// nodes ([`Self::is_local`] false) are reconciled when their node
    /// answers. The store is the only record of which session a block
    /// belongs to; the shim's `session_id` is ignored. Its `home_node_id`
    /// is read only to decide whose store may claim the PTY: one homed on
    /// another daemon is never reaped here. It takes the store and returns
    /// it with the plan ([`UnappliedBoot`]), the only way to a [`BootedStore`].
    pub fn reconcile_boot(mut self, local: &BTreeMap<BlockId, LocalPty>) -> UnappliedBoot {
        let mut out = BootReconciliation::empty();
        let ours: Vec<(BlockId, bool, bool)> = self
            .blocks
            .iter()
            .filter(|b| self.is_local(b))
            .map(|b| (b.block_id.clone(), b.last_exit.is_some(), is_terminal_block(&b.creator_name, &b.flavor)))
            .collect();
        for (id, exited, is_pty) in &ours {
            if !*is_pty {
                continue;
            }
            match local.get(id) {
                _ if *exited => out.exited.push(id.clone()),
                Some(LocalPty::Live { .. }) => {}
                Some(LocalPty::Checkpoint { .. }) => out.dormant.push(id.clone()),
                None => out.removed.extend(self.remove_block(id)),
            }
        }
        for (id, pty) in local {
            if self.block(id).is_some() {
                continue;
            }
            match pty.home() {
                Some(home) if *home != self.node_id => out.foreign.push((id.clone(), home.clone())),
                _ => match pty {
                    LocalPty::Live { .. } => out.reap.push(id.clone()),
                    LocalPty::Checkpoint { .. } => out.delete_checkpoints.push(id.clone()),
                },
            }
        }
        UnappliedBoot { store: self, plan: out }
    }

    /// Home side of boot step 5: the IDs the home sends a node when their
    /// peer link comes up. It names every block of this store that runs on
    /// `node` and every block on `node` held in memory (`held`: undo holds
    /// of blocks, windows, and destroyed sessions), so a link that flaps
    /// during a hold never hangs up a PTY the hold keeps running.
    pub fn home_list_for<'a>(&self, node: &NodeId, held: impl IntoIterator<Item = (&'a BlockId, &'a NodeId)>) -> BTreeSet<BlockId> {
        let stored = self.blocks.iter().filter(|b| b.node_id.as_ref() == Some(node)).map(|b| b.block_id.clone());
        let held = held.into_iter().filter(|(_, n)| *n == node).map(|(b, _)| b.clone());
        stored.chain(held).collect()
    }

    /// Peer side of migration step 3: `hub` asked this node to give up a
    /// block the hub's tree places. Only a block this store holds detached
    /// is given up: it leaves this store, and the daemon must rewrite the
    /// block's shim metadata and checkpoint meta to `GiveUp::rewrite_home`
    /// *before* it writes this store and acknowledges. A shim from v2.0 has
    /// no home, which boot step 4 would read as this node's own and reap
    /// once the block is out of the store. A block this node's own tree
    /// places stays here, and the hub drops its leaf ([`GiveUpRefused::Placed`]).
    pub fn give_up_block(&mut self, id: &BlockId, hub: &NodeId) -> Result<GiveUp, GiveUpRefused> {
        let b = self.block(id).ok_or(GiveUpRefused::NotHeld)?;
        if !self.is_local(b) {
            return Err(GiveUpRefused::NotHeld);
        }
        let detached = self.sessions.iter().any(|s| s.detached_block_ids.contains(id));
        if !detached {
            return Err(GiveUpRefused::Placed);
        }
        let removed = self.remove_block(id).ok_or(GiveUpRefused::NotHeld)?;
        Ok(GiveUp { block_id: id.clone(), removed, rewrite_home: hub.clone() })
    }

    /// Whether this store places `id` in one of its windows.
    fn places(&self, id: &BlockId) -> bool {
        self.sessions.iter().any(|s| s.windows.iter().any(|w| w.block_ids().contains(&id)))
    }
}

/// A store whose boot reconciliation ([`ObjectModelStore::reconcile_boot`],
/// boot steps 3 and 4) is complete. Only [`UnappliedBoot::applied`] makes
/// one, and only a `BootedStore` can take a home's boot step 5 list
/// ([`Self::reconcile_home_list`]), so no home list can be read before
/// boot step 4. The type records that the caller acknowledged the reaps
/// and checkpoint deletions of the plan; it can't prove the PTYs were
/// actually hung up or the files deleted. The daemon must do that before
/// calling `applied`.
///
/// The only path:
///
/// ```
/// use std::collections::BTreeMap;
/// use kore_proto::object_model::{BlockId, LocalPty, ObjectModelStore};
/// let mut local: BTreeMap<BlockId, LocalPty> = BTreeMap::new();
/// let pending = ObjectModelStore::new("h".into(), "n".into()).reconcile_boot(&local);
/// assert!(pending.plan().reap().is_empty());
/// let _booted = pending.applied(&mut local);
/// ```
///
/// No plan can be made any other way:
///
/// ```compile_fail,E0599
/// use kore_proto::object_model::BootReconciliation;
/// let _plan = BootReconciliation::default();
/// ```
///
/// ```compile_fail,E0451
/// use kore_proto::object_model::BootReconciliation;
/// let _plan = BootReconciliation { removed: vec![], dormant: vec![], exited: vec![], reap: vec![], delete_checkpoints: vec![], foreign: vec![] };
/// ```
///
/// A plan can't be paired with another store, and a `BootedStore` can't be
/// built directly:
///
/// ```compile_fail,E0451
/// use kore_proto::object_model::{ObjectModelStore, UnappliedBoot};
/// let a = ObjectModelStore::new("h".into(), "n".into()).reconcile_boot(&Default::default());
/// let other = ObjectModelStore::new("h2".into(), "n2".into());
/// let _mixed = UnappliedBoot { store: other, plan: a.plan().clone() };
/// ```
///
/// ```compile_fail,E0423
/// use kore_proto::object_model::{BootedStore, ObjectModelStore};
/// let _booted = BootedStore(ObjectModelStore::new("h".into(), "n".into()));
/// ```
#[derive(Debug, Clone, PartialEq)]
pub struct BootedStore(ObjectModelStore);

impl BootedStore {
    pub fn store(&self) -> &ObjectModelStore {
        &self.0
    }

    /// Full access for the daemon's runtime changes. A synchronous write
    /// applies a change to a copy of the store and swaps the copy in once
    /// it is on disk ([`FlushAction::Sync`]), which replaces the whole
    /// store, so this can't be narrowed to a set of mutations. That leaves
    /// one hole: `std::mem::replace` through it could swap in a store that
    /// never booted. The daemon only ever swaps in a copy of this store.
    pub fn store_mut(&mut self) -> &mut ObjectModelStore {
        &mut self.0
    }

    /// Boot step 6: apply [`REVISION_RESTORE_JUMP`] and write the store,
    /// keeping the booted state.
    pub fn persist_restored<E>(self, write: impl FnOnce(&ObjectModelStore) -> Result<(), E>) -> Result<BootedStore, E> {
        self.0.restore().persist(write).map(BootedStore)
    }

    /// Node side of boot step 5: `home` sent `listed`
    /// ([`ObjectModelStore::home_list_for`]). `local` is the PTY manager's
    /// current state, the same map every call gets, never a copy of the
    /// boot scan: a give-up here rewrites the PTY's home in it, as the
    /// daemon rewrites the shim and checkpoint, so the next list after a
    /// link flap sees the block homed on `home`.
    ///
    /// For each listed block the node runs whose PTY is homed on `home` or
    /// has no home (a v2.0 shim):
    /// - placed by this node's own tree: kept here, as in migration step 3;
    ///   not running for `home`, which drops its leaf ([`HomeListReconciliation::kept_placed`]).
    ///   A PTY homed on `home` that this node's tree places is an 8-hex ID
    ///   two nodes minted; it is also reported in `home_mismatch`;
    /// - held detached in this node's own store: running, and given up now.
    ///   This finishes a give-up a crash interrupted, whether before the
    ///   shim's home was rewritten (no home) or after it but before the
    ///   store write (homed on `home`); the rewrite is idempotent;
    /// - not in this store and homed on `home`: running;
    /// - not in this store and with no home: not running. Boot step 4
    ///   reaped such a PTY before this type existed, so no hub may claim it.
    ///
    /// A listed block homed on another node is not running for `home`: an
    /// 8-hex ID minted on two hubs never lets one claim the other's PTY.
    ///
    /// The node also hangs up every PTY, and deletes every checkpoint,
    /// homed on `home` that the list doesn't name. A PTY whose home is
    /// unknown is never touched here.
    pub fn reconcile_home_list(
        &mut self,
        home: &NodeId,
        listed: &BTreeSet<BlockId>,
        local: &mut BTreeMap<BlockId, LocalPty>,
    ) -> HomeListReconciliation {
        let store = &mut self.0;
        let mut out = HomeListReconciliation::default();
        for id in listed {
            let Some(pty) = local.get_mut(id) else { continue };
            let homed_here = match pty.home() {
                Some(h) if h == home => true,
                Some(_) => continue,
                None => false,
            };
            if store.places(id) {
                out.kept_placed.push(id.clone());
                if homed_here {
                    out.home_mismatch.push(id.clone());
                }
            } else if let Ok(g) = store.give_up_block(id, home) {
                pty.set_home(home);
                out.running.push(id.clone());
                out.give_up.push(g);
            } else if homed_here {
                out.running.push(id.clone());
            }
        }
        for (id, pty) in local.iter() {
            if pty.home() == Some(home) && !listed.contains(id) && store.block(id).is_none() {
                match pty {
                    LocalPty::Live { .. } => out.reap.push(id.clone()),
                    LocalPty::Checkpoint { .. } => out.delete_checkpoints.push(id.clone()),
                }
            }
        }
        for id in out.reap.iter().chain(&out.delete_checkpoints) {
            local.remove(id);
        }
        out
    }
}

/// Why [`ObjectModelStore::give_up_block`] kept a block.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GiveUpRefused {
    /// This node's own tree places the block: it stays in this store, and
    /// the node answers so; the hub drops its leaf (migration step 3).
    Placed,
    /// This store doesn't hold the block as one of its own.
    NotHeld,
}

/// A block a node gave up to its hub ([`ObjectModelStore::give_up_block`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GiveUp {
    pub block_id: BlockId,
    pub removed: RemovedBlock,
    /// The `home_node_id` to write into the block's shim metadata and
    /// checkpoint meta before this node's store is written.
    pub rewrite_home: NodeId,
}

/// The result of [`BootedStore::reconcile_home_list`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HomeListReconciliation {
    /// Listed blocks this node still runs; the home removes the rest with
    /// `block_closed` (or drops them from their hold).
    pub running: Vec<BlockId>,
    /// Listed blocks this node's own store still held detached, now given up.
    pub give_up: Vec<GiveUp>,
    /// Listed blocks this node's own tree places: kept here; `home` drops
    /// them from its store, and its step 5 list stops naming them.
    pub kept_placed: Vec<BlockId>,
    /// Kept-placed blocks whose PTY is nevertheless homed on `home`: an
    /// 8-hex ID minted on two nodes, so the shim's stored home is wrong.
    /// The daemon logs a warning per block for the operator.
    pub home_mismatch: Vec<BlockId>,
    /// PTYs homed on that home that the list doesn't name: hang them up.
    /// They are already removed from `local`.
    pub reap: Vec<BlockId>,
    /// Checkpoints homed on that home that the list doesn't name: delete.
    pub delete_checkpoints: Vec<BlockId>,
}

/// A loaded store whose revisions jumped but aren't on disk yet.
#[derive(Debug)]
#[must_use = "persist the restored revisions before serving any request"]
pub struct RestoredStore(ObjectModelStore);

impl RestoredStore {
    /// The store to write.
    pub fn store(&self) -> &ObjectModelStore {
        &self.0
    }

    /// Writes the jumped revisions atomically with `write` and only then
    /// yields the store to serve. A failed write keeps the daemon from
    /// serving, since it could otherwise hand out revisions a later restart
    /// would reuse.
    pub fn persist<E>(self, write: impl FnOnce(&ObjectModelStore) -> Result<(), E>) -> Result<ObjectModelStore, E> {
        write(&self.0)?;
        Ok(self.0)
    }
}

/// A change to the persisted object model, for [`FlushTracker`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StoreChange {
    /// One session's revision went up by one, and only layout state
    /// changed: a crash may lose it.
    Revision,
    /// One session's revision went up by one, and the change also adds
    /// blocks to the store, takes them out without closing their PTYs, or
    /// moves them between sessions: creating placed blocks, starting an
    /// undo hold (`block.close` or `session.close_window` with
    /// `undoable`), `client.undo_close` of a block or window, and
    /// `session.transfer_window` (record it once per session). Always
    /// written synchronously, so a crash can't bring a held block back as
    /// placed, or lose a reopened one whose PTY is running.
    SyncRevision,
    /// A persisted change that raises no revision: `session.create`,
    /// `session.destroy` (also with `undoable`, which hides the session),
    /// `client.undo_close` of a session, `session.move`, a detached block
    /// created by `session.new_block`, relabeled, or closed, a program exit,
    /// and boot reconciliation. Always written synchronously.
    Unrevisioned,
}

/// What the daemon must do after recording a change.
///
/// The daemon applies each change, records it, and queues its events under
/// one lock, the store lock ("Persistence", "Ordering contract" rule 2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FlushAction {
    /// Nothing yet.
    None,
    /// Start a background write; requests keep being served.
    Background,
    /// Write while still holding the store lock, before this change's
    /// response or events are queued. No other change applies and no read
    /// sees the change until it is on disk. Apply the change to a copy of
    /// the store, and of the tracker (it is `Copy`), call
    /// [`FlushTracker::begin_write`] on the copy, write, and call
    /// [`FlushTracker::finish_write`] on the copy; swap both in only once
    /// the write succeeded. Skipping the ticket leaves the change counted
    /// as unwritten forever. If the write fails, the change never
    /// happened: a call fails with `internal` and sends no events, and any
    /// PTY it started is hung up; a change no call made (a program exit, a
    /// node's reachability) makes the daemon stop serving, as a failed boot
    /// write does.
    Sync,
}

/// Decides when the daemon writes `object_model.json`. Revisions are
/// counted in total across every session, so no single session can get
/// [`REVISION_RESTORE_JUMP`] revisions ahead of the disk.
///
/// Every write, background or synchronous, goes through three steps:
/// capture ([`Self::begin_write`], under the store lock), write and fsync a
/// temporary file, and rename it into place under the one writer lock all
/// writes share, only if [`StoreFile::may_rename`] says its capture is
/// newer than the file's. A background write writes its temporary file
/// off the store lock; a synchronous one does everything under it, and
/// waits for the writer lock at most one rename long. The lock order is
/// store lock, then writer lock; a background write never takes the store
/// lock while it holds the writer lock.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FlushTracker {
    /// Revisions raised since boot, all sessions together.
    raised: u64,
    /// The value of `raised` the newest completed write captured.
    durable: u64,
    /// The generation of an unfinished write.
    in_flight: Option<u64>,
    /// Captures made since boot. Each write's generation is one more.
    generation: u64,
}

/// A write of the store that has captured its contents.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[must_use]
pub struct WriteTicket {
    captured: u64,
    generation: u64,
}

/// The capture generation of the `object_model.json` on disk. It lives
/// beside the writer lock, which guards it, not under the store lock.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct StoreFile {
    on_disk: u64,
}

impl StoreFile {
    /// Asked under the writer lock, just before renaming `t`'s temporary
    /// file into place. False means a newer capture is already on disk: a
    /// slower background write lost the race to a synchronous one. Delete
    /// the temporary file instead of renaming it, and call
    /// [`FlushTracker::superseded`].
    pub fn may_rename(&self, t: &WriteTicket) -> bool {
        t.generation > self.on_disk
    }

    /// Records the rename of `t`, still under the writer lock.
    pub fn renamed(&mut self, t: &WriteTicket) {
        self.on_disk = self.on_disk.max(t.generation);
    }
}

impl FlushTracker {
    /// Revisions in memory that no completed write holds yet.
    pub fn unwritten(&self) -> u64 {
        self.raised - self.durable
    }

    pub fn record(&mut self, change: StoreChange) -> FlushAction {
        match change {
            StoreChange::Unrevisioned => FlushAction::Sync,
            StoreChange::SyncRevision => {
                self.raised += 1;
                FlushAction::Sync
            }
            StoreChange::Revision => {
                self.raised += 1;
                if self.unwritten() >= REVISION_RESTORE_JUMP - 1 {
                    FlushAction::Sync
                } else if self.unwritten() >= REVISION_FLUSH_EVERY && self.in_flight.is_none() {
                    FlushAction::Background
                } else {
                    FlushAction::None
                }
            }
        }
    }

    /// Call when a write captures the store, under the same lock as the changes.
    pub fn begin_write(&mut self) -> WriteTicket {
        self.generation += 1;
        self.in_flight = Some(self.generation);
        WriteTicket { captured: self.raised, generation: self.generation }
    }

    /// Call when the write is on disk (renamed into place).
    pub fn finish_write(&mut self, t: WriteTicket) {
        self.durable = self.durable.max(t.captured);
        if self.in_flight.is_some_and(|g| g <= t.generation) {
            self.in_flight = None;
        }
    }

    /// Call when [`StoreFile::may_rename`] refused `t`: a newer capture,
    /// already counted by its own [`Self::finish_write`], is on disk.
    pub fn superseded(&mut self, t: WriteTicket) {
        if self.in_flight == Some(t.generation) {
            self.in_flight = None;
        }
    }

    /// Call when a write failed. The revisions stay unwritten.
    pub fn abandon_write(&mut self, t: WriteTicket) {
        if self.in_flight == Some(t.generation) {
            self.in_flight = None;
        }
    }
}

fn check_ratios(n: &TreeNode) -> Result<(), String> {
    if let TreeNode::Split { split_id, ratio, before, after, .. } = n {
        if !ratio_is_valid(*ratio) {
            return Err(format!("{split_id}: ratio {ratio} out of range"));
        }
        check_ratios(before)?;
        check_ratios(after)?;
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// session.view snapshot (rex-api/session.view.txt)
// ---------------------------------------------------------------------------

/// The revisioned structural snapshot of one session.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionView {
    pub revision: u64,
    pub session_id: SessionId,
    #[serde(default)]
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_window_id: Option<WindowId>,
    #[serde(default, deserialize_with = "null_default")]
    pub windows: Vec<WindowView>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WindowView {
    pub window_id: WindowId,
    #[serde(default)]
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub focused_block_id: Option<BlockId>,
    /// Back to front; the first is the tiled layer.
    #[serde(default, deserialize_with = "null_default")]
    pub layers: Vec<LayerView>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tiled_zoomed_block_id: Option<BlockId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub zoomed_block_id: Option<BlockId>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LayerView {
    pub layer_id: LayerId,
    pub kind: LayerKind,
    pub bounds: Rect,
    /// `null` when the layer is empty.
    #[serde(default)]
    pub layout: Option<ViewLayoutNode>,
    /// The layer's blocks in layout order.
    #[serde(default, deserialize_with = "null_default")]
    pub blocks: Vec<BlockView>,
    /// Left out for a normal layer.
    #[serde(default, deserialize_with = "lenient_layer_state", skip_serializing_if = "Option::is_none")]
    pub state: Option<LayerState>,
}

/// A layout node with its rect. Exactly one of `block_id` and `split` is set.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ViewLayoutNode {
    pub rect: Rect,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub block_id: Option<BlockId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub split: Option<Box<ViewSplit>>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ViewSplit {
    pub split_id: SplitId,
    #[serde(deserialize_with = "lenient_direction")]
    pub direction: SplitDirection,
    pub ratio: f64,
    pub before: ViewLayoutNode,
    pub after: ViewLayoutNode,
}

/// A block as the view shows it.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct BlockView {
    pub block_id: BlockId,
    #[serde(default)]
    pub label: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub creator_name: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub flavor: String,
    #[serde(default, skip_serializing_if = "HostId::is_empty")]
    pub host_id: HostId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner: Option<ClientId>,
    /// Kore-only: `false` while the block's federated node is unreachable.
    /// Left out when the node is reachable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reachable: Option<bool>,
    /// Kore-only: the node running the block, left out when it is the
    /// daemon serving the view.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node_id: Option<NodeId>,
    /// Kore-only: polymorphic panel configuration (e.g. `{"path": "..."}` for `file`,
    /// `{"url": "..."}` for `browser`). Omitted when unset for Rex backward-compatibility.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub panel_config: Option<Value>,
}

// ---------------------------------------------------------------------------
// Listings shared by several methods
// ---------------------------------------------------------------------------

/// `{session_id, label}` as `session.list` returns it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionSummary {
    pub session_id: SessionId,
    pub label: String,
}

/// A block as `session.list_blocks` and `session.describe_block` return it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlockListing {
    pub block_id: BlockId,
    pub label: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub creator_name: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub flavor: String,
    #[serde(default, skip_serializing_if = "HostId::is_empty")]
    pub host_id: HostId,
    pub placement: Placement,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_id: Option<WindowId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner: Option<ClientId>,
    /// Kore-only, as in [`BlockView::reachable`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reachable: Option<bool>,
    /// Kore-only, as in [`BlockView::node_id`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node_id: Option<NodeId>,
    /// Kore-only, as in [`BlockView::panel_config`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub panel_config: Option<Value>,
}

/// A block and its owner after an ownership call.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlockOwner {
    pub block_id: BlockId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner: Option<ClientId>,
}

/// Who a client is, as the server identified it (rex-api/session.list_clients.txt).
/// Kore principal kinds: `peer` (Unix socket), `token` (bearer token over TCP),
/// `share` (share link), `node` (a federated peer daemon), `anonymous`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Principal {
    pub kind: String,
    pub transport: String,
    pub display: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uid: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gid: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pid: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub login_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node: Option<String>,
    #[serde(default, deserialize_with = "null_default", skip_serializing_if = "Vec::is_empty")]
    pub path: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_addr: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sid: Option<String>,
    #[serde(default, deserialize_with = "null_default", skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_id: Option<String>,
}

/// What a client says about itself in `hello`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClientSelfInfo {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<ClientKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub platform: Option<Platform>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// Kore-only, `hello` only: a stable ID the client chooses once per
    /// process or tab (v2.0's `hello.client_id`). It keys input dedup across
    /// reconnects, separately from the server-minted `client_id`. The
    /// server never shows it to other clients ([`Self::public`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instance_id: Option<String>,
}

impl ClientSelfInfo {
    /// The copy `client.list`, `client.inspect`, and client events show.
    pub fn public(&self) -> Self {
        Self { instance_id: None, ..self.clone() }
    }
}

/// Max bytes of `hello.client.instance_id`.
pub const INSTANCE_ID_MAX_BYTES: usize = 64;

/// Who a client is, as the server authenticated it: the stable identity
/// behind a [`Principal`]. `Principal::display` can be out of date or shared
/// (rex-api/client.list.txt), so it never identifies anyone. Server-side
/// only: it is never sent, and it never holds a secret.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum PrincipalIdentity {
    /// `peer`: a Unix socket client, by its uid.
    Peer { uid: i64 },
    /// `token`: a bearer token over TCP, by the token's ID, never its secret.
    Token { token_id: String },
    /// `share`: a share link, by the share's ID.
    Share { share_id: String },
    /// `node`: a federated peer daemon, by its `node_id`.
    Node { node_id: NodeId },
    /// A CLI relayed from a block on another node (`peer` over transport
    /// `relay`): the uid that node attested, and the node. Never the same
    /// as a local `Peer` with that uid, since the two machines' uids are
    /// unrelated.
    Relayed { node_id: NodeId, uid: i64 },
    /// `anonymous`: not identified, so never the same as anyone else.
    Anonymous,
}

/// The key of the input-dedup cache (section 2.1.1), together with the
/// `block_id`. One `client_seq` counter per key and block covers every
/// input path: binary `TERM_INPUT`, the `term_input` message,
/// `kore.terminal.write` (also through `block.method`), and `block.event`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum InputDedupKey {
    /// A principal's client process or tab, across reconnects that end
    /// with a new `client_id`.
    Instance { principal: PrincipalIdentity, instance_id: String },
    /// No usable `instance_id`, or an anonymous principal: the
    /// server-minted `client_id`. A client that gets `resumed: false` must
    /// drop its unacked input.
    Client(ClientId),
}

impl InputDedupKey {
    /// The `instance_id` the home sends in its `RemoteBridge` hello when it
    /// forwards this key's input to the node running the block. The node
    /// sees the hub as a `node` principal, so its own key is
    /// `Instance { Node { hub }, forwarded }`: distinct per originating key,
    /// at most [`INSTANCE_ID_MAX_BYTES`], and free of the originating
    /// principal's details.
    pub fn forwarded_instance_id(&self) -> String {
        use sha2::{Digest, Sha256};
        let mut h = Sha256::new();
        let mut part = |s: &str| {
            h.update((s.len() as u32).to_be_bytes());
            h.update(s.as_bytes());
        };
        match self {
            InputDedupKey::Client(c) => {
                part("client");
                part(c.as_str());
            }
            InputDedupKey::Instance { principal, instance_id } => {
                part("instance");
                match principal {
                    PrincipalIdentity::Peer { uid } => {
                        part("peer");
                        part(&uid.to_string());
                    }
                    PrincipalIdentity::Token { token_id } => {
                        part("token");
                        part(token_id);
                    }
                    PrincipalIdentity::Share { share_id } => {
                        part("share");
                        part(share_id);
                    }
                    PrincipalIdentity::Node { node_id } => {
                        part("node");
                        part(&node_id.0);
                    }
                    PrincipalIdentity::Relayed { node_id, uid } => {
                        part("relayed");
                        part(&node_id.0);
                        part(&uid.to_string());
                    }
                    PrincipalIdentity::Anonymous => part("anonymous"),
                }
                part(instance_id);
            }
        }
        let digest = h.finalize();
        let hex: String = digest[..24].iter().map(|b| format!("{b:02x}")).collect();
        format!("fwd-{hex}")
    }
}

/// Checks `hello.client.instance_id`: 1 to 64 bytes, no control characters.
/// A hello whose `instance_id` is present but fails this is refused: the
/// server closes the connection with 1008 `bad instance_id`, as v2.0 now
/// answers a bad `client_id` with an explicit `err`. Silently keying such
/// a client by its `client_id` would make it believe its input dedup
/// survives a reconnect when it doesn't.
pub fn validate_instance_id(instance_id: &str) -> Result<(), RpcError> {
    if instance_id.is_empty() || instance_id.len() > INSTANCE_ID_MAX_BYTES || instance_id.chars().any(char::is_control) {
        return Err(RpcError::new(ErrorCode::BadRequest, "bad instance_id"));
    }
    Ok(())
}

/// `client_seq` values the input-dedup cache keeps per key and block
/// (section 2.1.1).
pub const INPUT_DEDUP_WINDOW: usize = 512;

/// One `(InputDedupKey, block_id)` entry of the input-dedup cache. It
/// follows main's reserve and rollback (`ws/dedup.rs`): a `client_seq` is
/// reserved before the write, kept when the write succeeds, and forgotten
/// when it fails, so a retry can write. A duplicate that arrives while the
/// original is still in flight is never acked as `deduped`, since the
/// original may yet fail; it gets [`InputVerdict::InFlight`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct InputDedupWindow {
    slots: BTreeMap<u64, bool>,
}

/// What to do with one input.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputVerdict {
    /// Write it; then [`InputDedupWindow::commit`] or `rollback`.
    Write,
    /// Already written: skip it, ack `ok: true, deduped: true`.
    Duplicate,
    /// The original is still being written, or every slot of the window
    /// holds a write still in flight: skip it, ack
    /// `ok: false, deduped: false, error: "in_flight"` (over a control
    /// method, `conflict` with message `in_flight`, [`Self::rpc_error`]).
    /// The client keeps it and sends it again after an ack, which then gets
    /// `Duplicate` or `Write`.
    InFlight,
}

/// The `term_input_ack` fields a verdict or a write's outcome gives.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InputAck {
    pub ok: bool,
    pub deduped: bool,
    pub error: Option<&'static str>,
}

impl InputVerdict {
    /// The error `kore.terminal.write` (direct or through `block.method`)
    /// and `block.event` answer for a verdict, if any. `Duplicate` is a
    /// success with the method's normal result (`{}` for `block.event`;
    /// `{bytes_written: 0}` for `write`, which wrote nothing this time).
    pub fn rpc_error(self) -> Option<RpcError> {
        (self == InputVerdict::InFlight).then(|| RpcError::new(ErrorCode::Conflict, "in_flight"))
    }

    /// The ack for a verdict that skips the write (`None` for `Write`,
    /// whose ack comes from the write's outcome).
    pub fn ack(self) -> Option<InputAck> {
        match self {
            InputVerdict::Write => None,
            InputVerdict::Duplicate => Some(InputAck { ok: true, deduped: true, error: None }),
            InputVerdict::InFlight => Some(InputAck { ok: false, deduped: false, error: Some("in_flight") }),
        }
    }
}

impl InputDedupWindow {
    /// Checks and reserves `client_seq`. 0 is unsequenced: always written,
    /// never recorded.
    pub fn reserve(&mut self, client_seq: u64) -> InputVerdict {
        if client_seq == 0 {
            return InputVerdict::Write;
        }
        match self.slots.get(&client_seq) {
            Some(true) => return InputVerdict::Duplicate,
            Some(false) => return InputVerdict::InFlight,
            None => {}
        }
        if self.slots.len() >= INPUT_DEDUP_WINDOW {
            // Make room by evicting the oldest written value. If every slot
            // is still in flight, refuse: the window never grows past its
            // bound, and the client retries after an ack frees a slot.
            match self.slots.iter().find(|(_, written)| **written).map(|(s, _)| *s) {
                Some(oldest) => {
                    self.slots.remove(&oldest);
                }
                None => return InputVerdict::InFlight,
            }
        }
        self.slots.insert(client_seq, false);
        InputVerdict::Write
    }

    /// The write of a reserved `client_seq` succeeded.
    pub fn commit(&mut self, client_seq: u64) {
        if let Some(w) = self.slots.get_mut(&client_seq) {
            *w = true;
        }
    }

    /// Whether any reserved `client_seq` is still being written. A cache
    /// never expires or evicts such a window.
    pub fn has_in_flight(&self) -> bool {
        self.slots.values().any(|written| !*written)
    }

    /// The write failed, or its outcome was lost: forget `client_seq` so a
    /// retry writes. (A bridged write whose ack was lost with the peer link
    /// is rolled back too; the node's own window catches the retry.)
    pub fn rollback(&mut self, client_seq: u64) {
        if self.slots.get(&client_seq) == Some(&false) {
            self.slots.remove(&client_seq);
        }
    }
}

/// The input-dedup key of a client: its principal's stable identity plus its
/// `instance_id`, so a reconnect that gets a new `client_id` still
/// deduplicates, and no principal shares a window with another. The key is
/// structured, so no choice of `instance_id` can collide with another
/// principal's key. Without a usable `instance_id`, or for an anonymous
/// principal, the server-minted `client_id` is the key.
pub fn input_dedup_key(principal: &PrincipalIdentity, instance_id: Option<&str>, client_id: &ClientId) -> InputDedupKey {
    let usable = instance_id.filter(|i| !i.is_empty() && i.len() <= INSTANCE_ID_MAX_BYTES && !i.chars().any(char::is_control));
    match (usable, principal) {
        (Some(_), PrincipalIdentity::Anonymous) | (None, _) => InputDedupKey::Client(client_id.clone()),
        (Some(i), p) => InputDedupKey::Instance { principal: p.clone(), instance_id: i.to_string() },
    }
}

/// A connected client (rex-api/client.list.txt).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClientInfo {
    pub client_id: ClientId,
    pub principal: Principal,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub info: Option<ClientSelfInfo>,
    pub connected_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub connection_state: Option<ConnectionState>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub connection_lost_at: Option<String>,
    /// Sessions the client attached to (`client.list` and `client.inspect` only).
    #[serde(default, deserialize_with = "null_default", skip_serializing_if = "Vec::is_empty")]
    pub session_ids: Vec<SessionId>,
}

/// An action a client declared (rex-api/client.inspect.txt).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ClientActionInfo {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub args: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub category: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keywords: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repeats: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
}

/// The methods and events a block or creator provides (rex-api/block_creator.list.txt).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct BlockApi {
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub methods: BTreeMap<String, BlockMethodSpec>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub events: BTreeMap<String, Value>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct BlockMethodSpec {
    #[serde(default, deserialize_with = "null_default", skip_serializing_if = "Vec::is_empty")]
    pub actions: Vec<BlockActionSpec>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_schema: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_schema: Option<Value>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BlockActionSpec {
    pub name: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub args: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub category: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keywords: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repeats: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BlockCreator {
    pub name: String,
    pub title: String,
    pub description: String,
    #[serde(default, deserialize_with = "null_default")]
    pub flavors: Vec<Flavor>,
    #[serde(default)]
    pub api: BlockApi,
    #[serde(default, skip_serializing_if = "HostId::is_empty")]
    pub host_id: HostId,
    #[serde(default, deserialize_with = "null_default", skip_serializing_if = "Vec::is_empty")]
    pub features: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Flavor {
    pub name: String,
    pub flavor: String,
    pub title: String,
    pub description: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub options_schema: Option<Value>,
}

/// One entry of the host list (rex-api/hosts.list.txt). Kore maps its
/// federation peers onto this list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostEntry {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<HostEntryId>,
    pub label: String,
    #[serde(default, deserialize_with = "null_default")]
    pub endpoints: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_id: Option<HostId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub added_from: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<String>,
    /// Kore-only, server-owned runtime state: whether the federation link
    /// to this host is up. `hosts.put` drops it, and the list `hash` doesn't
    /// cover it ([`Self::as_stored`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub online: Option<bool>,
    /// Kore-only, server-owned runtime state: the peer daemon's node,
    /// learned when the link first comes up. Dropped and unhashed like `online`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node_id: Option<NodeId>,
    /// Fields this build doesn't know. Rex stores them as sent and returns
    /// them, and a client that sends a host back must keep them
    /// (rex-api/hosts.put.txt, rex-api/hosts.list.txt).
    #[serde(flatten)]
    pub extra: serde_json::Map<String, Value>,
}

impl HostEntry {
    /// What `hosts.put` stores from a request's `host`: every field as sent,
    /// including unknown ones, except `updated_at` (the server sets it),
    /// `source` (dropped, as in Rex), and Kore's server-owned `online` and
    /// `node_id`, which a client can't set. The same shape is what the list
    /// `hash` covers and what "matches the stored host" compares, so a
    /// reachability change never changes the hash or sends `hosts_changed`.
    pub fn as_stored(&self) -> HostEntry {
        HostEntry { source: None, updated_at: None, online: None, node_id: None, ..self.clone() }
    }
}

/// `hosts.put` request (rex-api/hosts.put.txt).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HostsPutRequest {
    pub host: HostEntry,
}

/// `hosts.put` result: the stored host and the list's new hash.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostsPutResponse {
    pub host: HostEntry,
    pub hash: String,
}

/// `hosts.remove` request. Leaving `id` out removes nothing (rex-api/hosts.remove.txt).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HostsRemoveRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<HostEntryId>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostsRemoveResponse {
    pub removed: bool,
    pub hash: String,
}

// ---------------------------------------------------------------------------
// Requests and responses
// ---------------------------------------------------------------------------

/// `{}`: the request of parameterless methods and the result of many others.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Empty {}

/// `{revision}`: the session's revision after the call.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct RevisionResponse {
    pub revision: u64,
}

/// `{session_id}`: session.attach, detach, view, list_blocks, list_clients, help.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SessionRequest {
    pub session_id: SessionId,
}

/// `{session_id, wrap?}`: session.focus_{next,previous}_{pane,window}.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WrapRequest {
    pub session_id: SessionId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wrap: Option<bool>,
}

// --- session lifecycle -----------------------------------------------------

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SessionCreateRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idempotency_key: Option<String>,
    #[serde(default, deserialize_with = "null_default", skip_serializing_if = "Vec::is_empty")]
    pub initial_windows: Vec<InitialWindowSpec>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InitialWindowSpec {
    pub layout: LayoutSpec,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_label: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionCreateResponse {
    pub session_id: SessionId,
    #[serde(default, deserialize_with = "null_default", skip_serializing_if = "Vec::is_empty")]
    pub initial_windows: Vec<CreatedWindow>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreatedWindow {
    pub window_id: WindowId,
    #[serde(default, deserialize_with = "null_default")]
    pub block_ids: Vec<BlockId>,
    pub revision: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SessionDestroyRequest {
    pub session_id: SessionId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub undoable: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SessionMoveRequest {
    pub session_id: SessionId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before_session_id: Option<SessionId>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SessionSetLabelRequest {
    pub session_id: SessionId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionListResponse {
    #[serde(default, deserialize_with = "null_default")]
    pub sessions: Vec<SessionSummary>,
}

// --- attachment and bootstrap ----------------------------------------------

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionAttachResponse {
    pub client_id: ClientId,
    pub view: SessionView,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AttachAllRequest {
    pub event_scope: EventScope,
}

/// `Principal::kind` of a share link's client.
pub const PRINCIPAL_KIND_SHARE: &str = "share";

/// What `session.attach_all` returns: the sessions when events started.
pub type AttachAllResponse = SessionListResponse;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BootstrapRequest {
    pub event_scope: EventScope,
    /// `None` lets the server pick one session; `Some(vec![])` attaches none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attach_session_ids: Option<Vec<SessionId>>,
    #[serde(default, deserialize_with = "null_default", skip_serializing_if = "Vec::is_empty")]
    pub data_tickets: Vec<DataTicketRequest>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preferred_session_id: Option<SessionId>,
}

impl BootstrapRequest {
    /// The checks a share principal's `session.bootstrap` gets on top of
    /// [`Access::Share`], all `refused`: `event_scope: all` (it would carry
    /// other clients and every session's block events), and any session
    /// other than the shared one in `attach_session_ids` or
    /// `preferred_session_id`.
    pub fn check_share(&self, shared: &SessionId) -> Result<(), RpcError> {
        if self.event_scope == EventScope::All {
            return Err(RpcError::new(ErrorCode::Refused, "a share link can't receive event_scope all"));
        }
        let named = self.attach_session_ids.iter().flatten().chain(self.preferred_session_id.as_ref());
        if named.into_iter().any(|s| s != shared) {
            return Err(RpcError::new(ErrorCode::Refused, "a share link can attach only the shared session"));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DataTicketRequest {
    pub creator_name: String,
    pub data_ref_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subprotocol: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BootstrapResponse {
    pub client_id: ClientId,
    pub server_status: ServerStatus,
    pub attach_all: AttachAllResponse,
    /// Null when `attach_session_ids` was sent or no session could be attached.
    pub selected_session: Option<AttachedSession>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attached_sessions: Option<Vec<AttachedSession>>,
    #[serde(default, deserialize_with = "null_default", skip_serializing_if = "Vec::is_empty")]
    pub data_tickets: Vec<DataTicket>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AttachedSession {
    pub session: SessionSummary,
    pub view: SessionView,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DataTicket {
    pub session_id: SessionId,
    pub block_id: BlockId,
    pub data_ref_id: String,
    pub ticket: String,
    pub expires_in_ms: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subprotocol: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DataConnectRequest {
    pub session_id: SessionId,
    pub block_id: BlockId,
    pub data_ref_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subprotocol: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DataConnectResponse {
    pub ticket: String,
    pub expires_in_ms: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListBlocksResponse {
    #[serde(default, deserialize_with = "null_default")]
    pub blocks: Vec<BlockListing>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListClientsResponse {
    #[serde(default, deserialize_with = "null_default")]
    pub clients: Vec<ClientInfo>,
}

// --- windows ---------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewWindowRequest {
    pub session_id: SessionId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub focus: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idempotency_key: Option<String>,
    /// Layout to create. May be omitted only when `flavor` or `panel_config` shorthand is given.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub layout: Option<LayoutSpec>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_label: Option<String>,
    /// Kore-only shorthand: panel flavor when `layout` is omitted (e.g. `"terminal"`, `"file"`, `"browser"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub flavor: Option<String>,
    /// Kore-only shorthand: panel configuration for single-block creation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub panel_config: Option<Value>,
    /// Kore-only shorthand: block label when `layout` is omitted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
}

impl NewWindowRequest {
    /// Resolves `layout`, synthesizing a single-block layout from top-level `flavor`/`panel_config`
    /// shorthand when `layout` is omitted, or filling missing `panel_config` on a single-block layout.
    pub fn resolved_layout(&self) -> Option<LayoutSpec> {
        resolve_layout_shorthand(
            self.layout.as_ref(),
            self.flavor.as_deref(),
            self.panel_config.as_ref(),
            self.label.as_deref(),
        )
    }
}

fn resolve_layout_shorthand(
    layout: Option<&LayoutSpec>,
    flavor: Option<&str>,
    panel_config: Option<&Value>,
    label: Option<&str>,
) -> Option<LayoutSpec> {
    match layout {
        Some(LayoutSpec::Block(b)) => {
            let mut merged = b.clone();
            if merged.panel_config.is_none() {
                merged.panel_config = panel_config.cloned();
            }
            if merged.label.is_none() {
                merged.label = label.map(ToString::to_string);
            }
            Some(LayoutSpec::Block(merged))
        }
        Some(other) => Some(other.clone()),
        None => {
            if flavor.is_some() || panel_config.is_some() {
                Some(LayoutSpec::Block(BlockSpec {
                    flavor: flavor.unwrap_or(TERMINAL_SHELL_FLAVOR).to_string(),
                    label: label.map(ToString::to_string),
                    options: None,
                    panel_config: panel_config.cloned(),
                    host: None,
                }))
            } else {
                None
            }
        }
    }
}

/// The result of creating blocks in a new window.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NewWindowResponse {
    pub window_id: WindowId,
    #[serde(default, deserialize_with = "null_default")]
    pub block_ids: Vec<BlockId>,
    pub revision: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CloseWindowRequest {
    pub session_id: SessionId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub undoable: Option<bool>,
    /// Left out closes the active window.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_id: Option<WindowId>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FocusWindowRequest {
    pub session_id: SessionId,
    pub window_id: WindowId,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MoveWindowRequest {
    pub session_id: SessionId,
    pub window_id: WindowId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before_window_id: Option<WindowId>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SetWindowLabelRequest {
    pub session_id: SessionId,
    pub window_id: WindowId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TransferWindowRequest {
    pub session_id: SessionId,
    pub window_id: WindowId,
    pub to_session_id: SessionId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before_window_id: Option<WindowId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub focus: Option<bool>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct TransferWindowResponse {
    pub revision: u64,
    pub to_revision: u64,
}

// --- splits, blocks, panes -------------------------------------------------

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewSplitRequest {
    pub session_id: SessionId,
    /// A block or split ID. Don't send it with `window_id`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub anchor_id: Option<AnyId>,
    pub direction: SplitDirection,
    pub side: Side,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub layout: Option<LayoutSpec>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ratio: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub focus: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idempotency_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_id: Option<WindowId>,
    /// Kore-only shorthand: panel flavor when `layout` is omitted (e.g. `"terminal"`, `"file"`, `"browser"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub flavor: Option<String>,
    /// Kore-only shorthand: panel configuration for single-block split creation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub panel_config: Option<Value>,
    /// Kore-only shorthand: block label when `layout` is omitted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
}

impl NewSplitRequest {
    pub fn resolved_layout(&self) -> Option<LayoutSpec> {
        resolve_layout_shorthand(
            self.layout.as_ref(),
            self.flavor.as_deref(),
            self.panel_config.as_ref(),
            self.label.as_deref(),
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NewSplitResponse {
    pub anchor_id: AnyId,
    #[serde(default, deserialize_with = "null_default")]
    pub block_ids: Vec<BlockId>,
    /// The split at the anchor first, then the layout's own splits in layout order.
    #[serde(default, deserialize_with = "null_default")]
    pub split_ids: Vec<SplitId>,
    pub revision: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewBlockRequest {
    pub session_id: SessionId,
    #[serde(default = "default_terminal_flavor")]
    pub flavor: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idempotency_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub options: Option<Value>,
    /// Kore-only: polymorphic panel configuration (`path`, `url`, etc.).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub panel_config: Option<Value>,
    /// Kore-only, as in [`BlockSpec::host`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NewBlockResponse {
    pub block_id: BlockId,
    pub revision: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BlockRequest {
    pub session_id: SessionId,
    pub block_id: BlockId,
}

/// `session.describe_block` result.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DescribeBlockResponse {
    pub block: BlockListing,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api: Option<BlockApi>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command_history: Option<Value>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MoveBlockRequest {
    pub session_id: SessionId,
    pub block_id: BlockId,
    pub anchor_block_id: BlockId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub direction: Option<SplitDirection>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ratio: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub side: Option<Side>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MoveBlockResponse {
    pub created_split_id: SplitId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub removed_split_id: Option<SplitId>,
    pub revision: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SwapBlocksRequest {
    pub session_id: SessionId,
    pub block_id: BlockId,
    pub other_block_id: BlockId,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResizePaneRequest {
    pub session_id: SessionId,
    pub direction: SplitDirection,
    pub before_block_id: BlockId,
    pub after_block_id: BlockId,
    pub ratio: f64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ZoomBlockRequest {
    pub session_id: SessionId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub block_id: Option<BlockId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_id: Option<WindowId>,
    /// `None` toggles.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub zoom: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ZoomBlockResponse {
    pub block_id: BlockId,
    pub zoomed: bool,
    pub revision: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SetBlockLabelRequest {
    pub session_id: SessionId,
    pub block_id: BlockId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
}

/// Kore-only: `session.set_block_config` request to update a panel's `panel_config`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SetBlockConfigRequest {
    pub session_id: SessionId,
    pub block_id: BlockId,
    /// JSON object to set, or `null`/omitted to clear `panel_config`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub panel_config: Option<Value>,
    /// When `true`, shallow-merge object keys into existing `panel_config` instead of replacing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub merge: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OwnBlockRequest {
    pub session_id: SessionId,
    /// Empty claims every block in the session.
    #[serde(default, deserialize_with = "null_default", skip_serializing_if = "Vec::is_empty")]
    pub block_ids: Vec<BlockId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<OwnMode>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DisownBlockRequest {
    pub session_id: SessionId,
    #[serde(default, deserialize_with = "null_default", skip_serializing_if = "Vec::is_empty")]
    pub block_ids: Vec<BlockId>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlockOwnersResponse {
    #[serde(default, deserialize_with = "null_default")]
    pub blocks: Vec<BlockOwner>,
}

// --- floating layers -------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewLayerRequest {
    pub session_id: SessionId,
    pub bounds: BoundsInput,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub layout: Option<LayoutSpec>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub focus: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idempotency_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_id: Option<WindowId>,
    /// Kore-only shorthand: panel flavor when `layout` is omitted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub flavor: Option<String>,
    /// Kore-only shorthand: panel configuration for single-block floating layer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub panel_config: Option<Value>,
    /// Kore-only shorthand: block label when `layout` is omitted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
}

impl NewLayerRequest {
    pub fn resolved_layout(&self) -> Option<LayoutSpec> {
        resolve_layout_shorthand(
            self.layout.as_ref(),
            self.flavor.as_deref(),
            self.panel_config.as_ref(),
            self.label.as_deref(),
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NewLayerResponse {
    pub layer_id: LayerId,
    #[serde(default, deserialize_with = "null_default")]
    pub block_ids: Vec<BlockId>,
    pub revision: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FloatBlockRequest {
    pub session_id: SessionId,
    pub block_id: BlockId,
    pub bounds: BoundsInput,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LayerResponse {
    pub layer_id: LayerId,
    pub revision: u64,
}

/// `{session_id, layer_id}`: session.close_layer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LayerRequest {
    pub session_id: SessionId,
    pub layer_id: LayerId,
}

/// session.raise_layer and session.lower_layer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RestackLayerRequest {
    pub session_id: SessionId,
    pub layer_id: LayerId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relative_layer_id: Option<LayerId>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResizeLayerRequest {
    pub session_id: SessionId,
    pub layer_id: LayerId,
    pub bounds: BoundsInput,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SetLayerStateRequest {
    pub session_id: SessionId,
    pub layer_id: LayerId,
    pub state: LayerState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub focus: Option<bool>,
}

// --- focus -----------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FocusDirectionRequest {
    pub session_id: SessionId,
    pub direction: FocusDirection,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wrap: Option<bool>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FocusHistoryReverseRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub not_session_id: Option<SessionId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub not_window_id: Option<WindowId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<SessionId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_id: Option<WindowId>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FocusHistoryReverseResponse {
    pub reversed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub block_id: Option<BlockId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<SessionId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_id: Option<WindowId>,
}

/// Entries one principal's focus history keeps; older ones are dropped.
pub const FOCUS_HISTORY_MAX: usize = 256;

/// Where focus is: a block, its window, and its session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FocusPlace {
    pub session_id: SessionId,
    pub window_id: WindowId,
    pub block_id: BlockId,
}

/// One entry of a focus history. `seq` counts the principal's entries and
/// is the `cursor` `focus_history.reverse` returns for it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FocusEntry {
    pub seq: u64,
    pub place: FocusPlace,
}

/// One principal's focus history, across sessions and windows
/// (rex-api/focus_history.reverse.txt: "the focus changes the calling
/// principal made"). Runtime-only, keyed by [`PrincipalIdentity`].
///
/// The daemon calls [`Self::push`] after every call by the principal that
/// leaves a different block focused in the active window of the session it
/// acted on: the `session.focus_*` methods, creating methods with focus,
/// `session.set_layer_state` with `focus`, `session.zoom_block`'s focus,
/// a close or `detach_block` whose fallback moves focus,
/// `session.transfer_window` with `focus`, and `client.undo_close`
/// ("the place becomes the newest in the caller's focus history").
/// `focus_history.reverse` moves focus without pushing, so successive
/// calls with the returned `cursor` walk back, and a call without a
/// cursor goes to the newest place that isn't the current one, so two
/// such calls toggle between the last two places.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FocusHistory {
    entries: std::collections::VecDeque<FocusEntry>,
    next_seq: u64,
    /// Where the latest `focus_history.reverse` landed, until the next
    /// push. It isn't an entry yet, so successive reverses walk on.
    landed: Option<FocusPlace>,
}

impl FocusHistory {
    /// Records that the principal's call left focus at `place`. If a
    /// reverse landed somewhere since the last push, that place is pushed
    /// first, so after A, B, reverse (to A), C the next reverse goes back
    /// to A, as alt-tab does. A repeat of the newest entry adds nothing.
    pub fn push(&mut self, place: FocusPlace) {
        if let Some(landed) = self.landed.take() {
            self.push_entry(landed);
        }
        self.push_entry(place);
    }

    fn push_entry(&mut self, place: FocusPlace) {
        if self.entries.back().is_some_and(|e| e.place == place) {
            return;
        }
        self.next_seq += 1;
        self.entries.push_back(FocusEntry { seq: self.next_seq, place });
        while self.entries.len() > FOCUS_HISTORY_MAX {
            self.entries.pop_front();
        }
    }

    /// Records where a `focus_history.reverse` moved focus, once the move
    /// is applied. It pushes nothing ([`Self::push`] does, later).
    pub fn reversed_to(&mut self, place: FocusPlace) {
        self.landed = Some(place);
    }

    /// The principal's current place: where its latest reverse landed, or
    /// else its newest entry. A reverse without `session_id` compares
    /// against the focused block of the active window of this place's
    /// session, since focus history spans sessions and "current focus"
    /// otherwise has no single meaning; with `session_id`, against that
    /// session's.
    pub fn current_place(&self) -> Option<&FocusPlace> {
        self.landed.as_ref().or_else(|| self.entries.back().map(|e| &e.place))
    }

    /// The step `focus_history.reverse` takes. Entries are tried newest
    /// first, below `req.cursor` when it is set. `locate` gives a block's
    /// current place, or `None` if it was closed or detached since; an
    /// entry is resolved to the block's current window, so a block that
    /// moved is found where it is now. An entry is skipped if its block is
    /// gone, is the `current` focus, or fails `req`'s filters. The result's
    /// `seq` is the next `cursor`; `None` means `reversed: false`.
    pub fn reverse(
        &self,
        req: &FocusHistoryReverseRequest,
        current: Option<&BlockId>,
        locate: impl Fn(&BlockId) -> Option<FocusPlace>,
    ) -> Option<FocusEntry> {
        let below_cursor = |seq: u64| !req.cursor.is_some_and(|c| seq >= c);
        self.entries.iter().rev().filter(|e| below_cursor(e.seq)).find_map(|e| {
            let place = locate(&e.place.block_id)?;
            let ok = Some(&place.block_id) != current
                && (req.session_id.is_none() || req.session_id.as_ref() == Some(&place.session_id))
                && (req.window_id.is_none() || req.window_id.as_ref() == Some(&place.window_id))
                && req.not_session_id.as_ref() != Some(&place.session_id)
                && req.not_window_id.as_ref() != Some(&place.window_id);
            ok.then_some(FocusEntry { seq: e.seq, place })
        })
    }
}

// --- block.* ---------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BlockCloseRequest {
    pub session_id: SessionId,
    /// Send this or `window_id`, not both.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub block_id: Option<BlockId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_id: Option<WindowId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keep_last: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub undoable: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlockCloseResponse {
    pub block_id: BlockId,
    pub revision: u64,
}

/// An input event: `key`, `paste`, `mouse`, `wheel`, or `focus` (rex-api/block.event.txt).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct InputEvent {
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub payload: Option<Value>,
}

impl InputEvent {
    pub const CLIENT_TYPES: [&'static str; 5] = ["key", "paste", "mouse", "wheel", "focus"];

    pub fn paste(text: impl Into<String>) -> Self {
        Self { kind: "paste".into(), payload: Some(serde_json::json!({ "text": text.into() })) }
    }

    pub fn focus(focused: bool) -> Self {
        Self { kind: "focus".into(), payload: Some(serde_json::json!({ "action": if focused { "in" } else { "out" } })) }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BlockEventRequest {
    pub session_id: SessionId,
    pub block_id: BlockId,
    pub event: InputEvent,
    /// Kore-only: at-most-once input dedup, shared with `TERM_INPUT` `client_seq`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_seq: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BlockMethodRequest {
    pub session_id: SessionId,
    pub block_id: BlockId,
    pub method: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub args: Option<Value>,
    /// Kore-only, as in [`NamedBlockMethodRequest::client_seq`], when
    /// `method` is `write`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_seq: Option<u64>,
}

/// The body of a full-name block method call such as `kore.terminal.write`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NamedBlockMethodRequest {
    pub session_id: SessionId,
    pub block_id: BlockId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub args: Option<Value>,
    /// Kore-only: at-most-once input dedup for `kore.terminal.write`,
    /// shared with every other input path's `client_seq`. It sits beside
    /// `args`, never inside, so `args` stays Rex's `{data}`. Sent with any
    /// other block method, the call fails with `bad_request`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_seq: Option<u64>,
}

/// The block method that takes [`NamedBlockMethodRequest::client_seq`].
pub const DEDUP_BLOCK_METHOD: &str = "write";

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BlockCreatorListResponse {
    #[serde(default, deserialize_with = "null_default")]
    pub creators: Vec<BlockCreator>,
}

// --- clients ---------------------------------------------------------------

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClientListRequest {
    #[serde(default, deserialize_with = "null_default", skip_serializing_if = "Vec::is_empty")]
    pub kinds: Vec<ClientKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<SessionId>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClientInspectRequest {
    pub client_id: ClientId,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ClientInspectResponse {
    pub client: ClientInfo,
    #[serde(default, deserialize_with = "null_default", skip_serializing_if = "Vec::is_empty")]
    pub actions: Vec<ClientActionInfo>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClientSetLabelRequest {
    pub label: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UndoCloseResponse {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub block_id: Option<BlockId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<SessionId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_id: Option<WindowId>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClientPerformRequest {
    pub client_id: ClientId,
    pub action: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub args: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<SessionId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub block_id: Option<BlockId>,
    /// Any non-negative integer; a negative one fails to parse, so the call
    /// fails with `bad_request`. See [`Self::effective_timeout_ms`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u64>,
}

/// `client.perform`'s default `timeout_ms` (rex-api/client.perform.txt).
pub const PERFORM_TIMEOUT_DEFAULT_MS: u64 = 10_000;
/// Larger `timeout_ms` values count as this.
pub const PERFORM_TIMEOUT_MAX_MS: u64 = 30_000;

impl ClientPerformRequest {
    /// "Defaults to 10000. Values over 30000 count as 30000."
    pub fn effective_timeout_ms(&self) -> u64 {
        self.timeout_ms.unwrap_or(PERFORM_TIMEOUT_DEFAULT_MS).min(PERFORM_TIMEOUT_MAX_MS)
    }
}

/// Reads a request payload as `method`'s request type. A missing payload is
/// `{}`. Any payload that doesn't deserialize, whether for an unknown
/// field, a missing required field, a wrong type, or an unknown enum value,
/// fails with `bad_request` (400) carrying serde's message, over `/ws` and
/// REST alike, before any lookup ("Errors and CLI exit codes", order of checks).
pub fn parse_payload<T: serde::de::DeserializeOwned>(payload: Option<&Value>) -> Result<T, RpcError> {
    let empty = Value::Object(serde_json::Map::new());
    T::deserialize(payload.unwrap_or(&empty)).map_err(|e| RpcError::new(ErrorCode::BadRequest, e.to_string()))
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ClientPerformResponse {
    pub performed_by: ClientId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClientReplyRequest {
    pub call_id: String,
    /// `Some(Value::Null)` is an explicit `"result": null`.
    #[serde(default, deserialize_with = "present_value", skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<ReplyError>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReplyError {
    pub code: String,
    pub message: String,
}

// --- target resolution -----------------------------------------------------

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TargetContext {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub block_id: Option<BlockId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_id: Option<ClientId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<SessionId>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TargetScope {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TargetResolveRequest {
    pub kinds: Vec<TargetKind>,
    pub queries: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context: Option<TargetContext>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<TargetScope>,
    /// When explicitly `Some(false)` (used by destructive / mutating CLI paths),
    /// empty or whitespace-only target queries are rejected with `bad_request`
    /// instead of silently falling back to the default session / active window /
    /// focused block.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allow_implicit_default: Option<bool>,
}

/// A session, window, block, or client that a query named.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TargetRef {
    pub kind: TargetKind,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<SessionId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_id: Option<WindowId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub block_id: Option<BlockId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_id: Option<ClientId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ordinal: Option<u32>,
    #[serde(rename = "where", default, skip_serializing_if = "Option::is_none")]
    pub location: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResolveResult {
    pub query: String,
    pub status: ResolveStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<TargetRef>,
    #[serde(default, deserialize_with = "null_default", skip_serializing_if = "Vec::is_empty")]
    pub candidates: Vec<TargetRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TargetResolveResponse {
    #[serde(default, deserialize_with = "null_default")]
    pub results: Vec<ResolveResult>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TargetCompleteRequest {
    pub kinds: Vec<TargetKind>,
    pub prefix: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context: Option<TargetContext>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<TargetScope>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Completion {
    pub value: String,
    pub form: CompletionForm,
    pub target: TargetRef,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TargetCompleteResponse {
    #[serde(default, deserialize_with = "null_default")]
    pub completions: Vec<Completion>,
}

// --- server ----------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ServerStatus {
    pub pid: i64,
    pub instance_id: String,
    #[serde(default, skip_serializing_if = "HostId::is_empty")]
    pub host_id: HostId,
    pub started_at: String,
    pub exit_empty: bool,
    pub session_count: u64,
    pub config: ConfigStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_revision: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_min_revision: Option<u32>,
    #[serde(default, deserialize_with = "null_default", skip_serializing_if = "Vec::is_empty")]
    pub listeners: Vec<Listener>,
    /// Rex-only; Kore never sets it. Kept so Rex payloads parse unchanged.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tailscale: Option<Value>,
    /// Rex-only; Kore never sets it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pairing: Option<Value>,
    /// Kore-only: the daemon version, such as `2.1.0`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// Kore-only: the per-boot ID also sent in `welcome`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub boot_id: Option<String>,
    /// Kore-only: the daemon's federation node.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node_id: Option<NodeId>,
    /// Kore-only: count of foreign PTYs/checkpoints preserved for absent home daemons
    /// (boot step 4; omitted when zero).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub foreign_blocks: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConfigStatus {
    pub generation: u64,
    pub hash: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Listener {
    pub endpoint: String,
    pub transport: String,
    #[serde(default, deserialize_with = "null_default", skip_serializing_if = "Vec::is_empty")]
    pub addresses: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub admission: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub primary: Option<bool>,
}

/// `server.config_reload` result (rex-api/server.config_reload.txt).
/// `diagnostics` is required and empty when there are none.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ConfigReloadResponse {
    pub generation: u64,
    #[serde(deserialize_with = "null_default")]
    pub diagnostics: Vec<Value>,
}

/// `kore.terminal.format` arguments (rex-api/com.superlogical.terminal.format.txt).
/// The `extra_*` flags apply only to the `vt` format.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TerminalFormatArgs {
    /// `text` (default), `html`, or `vt`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub format: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trim: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unwrap: Option<bool>,
    /// Zero or left out: the whole output, or `too_large` if it doesn't fit
    /// in one reply. Values above [`FORMAT_MAX_BYTES`] are lowered to it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extra_charsets: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extra_cursor: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extra_hyperlink: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extra_keyboard: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extra_kitty_keyboard: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extra_modes: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extra_palette: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extra_protection: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extra_pwd: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extra_scrolling_region: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extra_style: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extra_tabstops: Option<bool>,
}

/// The cap on `format` and `blob_read` `max_bytes` (960 KiB).
pub const FORMAT_MAX_BYTES: u64 = 983_040;

/// `kore.terminal.format` result. With `id` set, `content` is the first
/// part; read the rest with `blob_read` from offset `content.len()`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TerminalFormatResult {
    pub content: String,
    /// Sent only when the request set `max_bytes`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub eof: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<u64>,
    /// Sent only when the request set `max_bytes`; left out when 0.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total: Option<u64>,
}

/// `kore.terminal.write` args (rex-api/com.superlogical.terminal.write.txt:
/// `{data}`, no other field). Kore's dedup `client_seq` is not here: it is
/// a top-level field of the call ([`NamedBlockMethodRequest::client_seq`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TerminalWriteArgs {
    pub data: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct TerminalWriteResult {
    pub bytes_written: u64,
}

/// One client's size request, in `kore.terminal.size`'s `desired`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DesiredSize {
    /// Required, `null` for a request that no client made.
    pub client_id: Option<ClientId>,
    pub columns: u32,
    pub rows: u32,
    pub updated_at: String,
}

/// `kore.terminal.size` result (rex-api/com.superlogical.terminal.size.txt).
/// The `size_changed` event has its own shape ([`SizeChangedPayload`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TerminalSizeResult {
    pub columns: u32,
    pub rows: u32,
    pub cell_width_px: u32,
    pub cell_height_px: u32,
    /// Required, `null` when the block has no owner.
    pub owner: Option<ClientId>,
    #[serde(deserialize_with = "null_default")]
    pub desired: Vec<DesiredSize>,
}

/// A process, as `process`, `ports`, and `process_changed` report it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProcessInfo {
    pub pid: i64,
    pub user_id: i64,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub invoked_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub argv0: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub script: Option<String>,
}

/// `kore.terminal.process` result (rex-api/com.superlogical.terminal.process.txt).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TerminalProcessResult {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub foreground: Option<ProcessInfo>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub child: Option<ProcessInfo>,
    #[serde(default, deserialize_with = "null_default", skip_serializing_if = "Vec::is_empty")]
    pub ancestors: Vec<ProcessInfo>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub home: Option<String>,
    /// Required: `null` while the program runs, and always for a terminal
    /// that didn't start a program of its own.
    pub last_exit: Option<LastExit>,
}

/// The `process_changed` block event's payload: a generation counter and
/// the foreground process as `process` reports it (measured: Rex 1.0.1
/// frames and `api.events.process_changed`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProcessChangedPayload {
    /// Counts the block's `process_changed` events, from 1.
    pub generation: u64,
    /// Required, `null` when there is no foreground process or it can't be
    /// read, as after the program exits.
    #[serde(deserialize_with = "Option::deserialize")]
    pub foreground: Option<ProcessInfo>,
    /// The processes between `foreground` and the terminal's program. Left
    /// out when `foreground` is null or is the program itself.
    #[serde(default, deserialize_with = "null_default", skip_serializing_if = "Vec::is_empty")]
    pub ancestors: Vec<ProcessInfo>,
}

/// The `bell` block event's payload: always `{}`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BellPayload {}

/// The `clipboard_written` block event's payload (OSC 52). Every field is
/// optional: `text` is left out when empty or too large, then read it with
/// `clipboard_read` and `id`; `bytes` is its length whether or not `text`
/// is included.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClipboardWrittenPayload {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bytes: Option<u64>,
}

/// The `desktop_notification` block event's payload (OSC 9 or OSC 777).
/// `title` is empty for OSC 9, which sends only a body.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DesktopNotificationPayload {
    pub title: String,
    pub body: String,
}

/// One program status record (OSC 7501), as `program_status` lists it and
/// `program_status_changed` carries it. Rex's record is closed
/// (`additionalProperties: false`): its one-line text is `msg`, and it has
/// no `seq` (v2.0 `TERM_EVENT` `program_status` sends `message` and `seq`,
/// which v2.1 never puts here).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProgramStatusRecord {
    /// Left out for the root record. A slash separates parent and child.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    /// `idle`, `working`, `done`, `blocked`, or `error`; read an unknown
    /// value as `idle`.
    pub state: String,
    /// What a blocked program waits for: `permission`, `question`, `auth`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    /// 0 to 100, only on working and blocked records that reported one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub progress: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effective_app: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub msg: Option<String>,
    pub updated_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner: Option<ProgramOwner>,
}

/// The `program_status_changed` block event's payload. `id` is always
/// present, `""` for the root record; `reason` is `report` today, and a
/// reader applies the record whatever it says.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProgramStatusChangedPayload {
    pub id: String,
    pub record: ProgramStatusRecord,
    pub reason: String,
}

/// The `program_status_removed` block event's payload. `ids` is never
/// empty; `reason` is `clear`, `child_exited`, `reset`, `prompt`,
/// `foreground`, or `evicted`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProgramStatusRemovedPayload {
    pub ids: Vec<String>,
    pub reason: String,
}

/// The `progress_report` block event's payload (OSC 9;4). `state` is
/// `set`, `indeterminate`, `pause`, `error`, or the like; `progress` is
/// left out when the program didn't say.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProgressReportPayload {
    pub state: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub progress: Option<u8>,
}

/// The `pwd_changed` block event's payload. Unlike the `pwd` method's
/// result ([`TerminalPwdResult`]), `pwd` is required: the event is only
/// sent when a program reported a directory.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PwdChangedPayload {
    pub pwd: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner: Option<ProgramOwner>,
}

/// The `size_changed` block event's payload. It is not the `size`
/// method's result: it has no `desired`, its `owner` is the client whose
/// size was applied (usually the caller of `resize`, not always the
/// block's owner), `null` when the server made the change, and
/// `principal` names who called `resize`, left out when no call caused it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SizeChangedPayload {
    pub columns: u32,
    pub rows: u32,
    pub cell_width_px: u32,
    pub cell_height_px: u32,
    #[serde(deserialize_with = "Option::deserialize")]
    pub owner: Option<ClientId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub principal: Option<Principal>,
}

/// The `program_resume_changed` block event's payload (OSC 7577).
/// Carries the verified resume record summaries without `command` or `env` secrets.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProgramResumeChangedPayload {
    #[serde(default, deserialize_with = "null_default")]
    pub records: Vec<Value>,
    pub reason: String,
}

/// A `kore.terminal` `block_event`, typed by its `name`
/// ([`BlockEventPayload::terminal`]). The shapes are Rex 1.0.1's, measured
/// from live frames and the terminal creator's `api.events` schemas.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "name", content = "payload", rename_all = "snake_case")]
pub enum TerminalEvent {
    Bell(BellPayload),
    ChildExited(LastExit),
    ClipboardWritten(ClipboardWrittenPayload),
    DesktopNotification(DesktopNotificationPayload),
    PortsChanged(TerminalPortsResult),
    ProcessChanged(ProcessChangedPayload),
    ProgramResumeChanged(ProgramResumeChangedPayload),
    ProgramStatusChanged(ProgramStatusChangedPayload),
    ProgramStatusRemoved(ProgramStatusRemovedPayload),
    ProgressReport(ProgressReportPayload),
    PwdChanged(PwdChangedPayload),
    /// Kore-only: section 2.1.2 `semantic_prompt`.
    SemanticPrompt(Value),
    SizeChanged(SizeChangedPayload),
    TitleChanged(TerminalTitleResult),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListeningPort {
    pub port: u16,
    pub address: String,
    pub protocol: String,
    pub first_seen_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pid: Option<i64>,
}

/// `kore.terminal.ports` result, and the `ports_changed` event's payload
/// (rex-api/com.superlogical.terminal.ports.txt).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TerminalPortsResult {
    pub status: String,
    #[serde(deserialize_with = "null_default")]
    pub ports: Vec<ListeningPort>,
    #[serde(deserialize_with = "null_default")]
    pub processes: Vec<ProcessInfo>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub truncated: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<u64>,
}

/// The program that set a terminal's title or working directory.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProgramOwner {
    pub pid: i64,
    pub name: String,
}

/// `kore.terminal.pwd` result. The `pwd_changed` event has its own shape,
/// with `pwd` required ([`PwdChangedPayload`]).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TerminalPwdResult {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pwd: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner: Option<ProgramOwner>,
}

/// `kore.terminal.title` result, and the `title_changed` event's payload.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TerminalTitleResult {
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner: Option<ProgramOwner>,
}

/// `kore.terminal.wake` (Kore-only) result: `woken` is false if the block
/// wasn't dormant, which is not an error.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct TerminalWakeResult {
    pub woken: bool,
}

/// `kore.terminal.set_ephemeral` (Kore-only) args. The result is `{}`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TerminalSetEphemeralArgs {
    pub ephemeral: bool,
}

/// `kore.terminal.resize` args (accepts Rex `columns`/`cell_width_px` and Kore `cols`/`pixel_w` aliases).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TerminalResizeArgs {
    #[serde(alias = "cols")]
    pub columns: u32,
    pub rows: u32,
    #[serde(default, alias = "pixel_w")]
    pub cell_width_px: Option<u32>,
    #[serde(default, alias = "pixel_h")]
    pub cell_height_px: Option<u32>,
}

/// `kore.terminal.capture` (Kore-only) args: capture tail lines or delegate to `format`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TerminalCaptureArgs {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lines: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ansi: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub screen: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub format: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trim: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unwrap: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_bytes: Option<u64>,
}

/// `kore.terminal.send_key` (Kore-only) args: send one or more named keys (`Enter`, `C-c`, `Up`, ...).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TerminalSendKeyArgs {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub keys: Vec<String>,
}

/// `kore.terminal.rename` (Kore-only) args: rename a terminal block label/title.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TerminalRenameArgs {
    #[serde(alias = "title")]
    pub label: String,
}

/// `kore.terminal.blob_read` args: read a paginated chunk from a prior `format` call.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TerminalBlobReadArgs {
    pub id: u64,
    #[serde(default)]
    pub offset: u64,
    #[serde(default)]
    pub max_bytes: Option<u64>,
}

/// `server.version` result (rex-api/server.version.txt). Kore puts its own
/// version, as `kore version` prints it, in `rex_version`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServerVersion {
    pub rex_version: String,
    pub platform: String,
    pub dirty: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub built_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_revision: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_min_revision: Option<u32>,
}

/// `server.whoami` result (rex-api/server.whoami.txt).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServerWhoami {
    pub principal: Principal,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account: Option<String>,
}

/// `server.stop` request (study). The result is `{}`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ServerStopRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub if_idle: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HostsListResponse {
    #[serde(default, deserialize_with = "null_default")]
    pub hosts: Vec<HostEntry>,
    pub hash: String,
    #[serde(default, deserialize_with = "null_default", skip_serializing_if = "Vec::is_empty")]
    pub diagnostics: Vec<Value>,
}

// ---------------------------------------------------------------------------
// Event stream
// ---------------------------------------------------------------------------

/// The payload of a `{"t":"event"}` frame: a server-wide event, or a
/// `session_event` wrapping one session's event
/// (rex-cli-study/03 section 4.3, live frames).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
// Wire messages are built once and sent; boxing variants buys nothing.
#[allow(clippy::large_enum_variant)]
#[serde(remote = "Self", tag = "type", content = "payload", rename_all = "snake_case")]
pub enum Event {
    SessionEvent(SessionEventEnvelope),
    SessionCreated(SessionCreatedPayload),
    SessionDestroyed(SessionRef),
    SessionMoved(SessionMovedPayload),
    HostsChanged(HostsChangedPayload),
    KeymapChanged(KeymapChangedPayload),
    /// Replaces an event larger than the message limit, keeping its `seq`.
    EventDropped(EventDroppedPayload),
    // Client events: delivered only with `event_scope: all`.
    ClientJoined(ClientPayload),
    ClientLeft(ClientRef),
    ClientChanged(ClientPayload),
    ClientPerformed(ClientPerformedPayload),
    ClientScriptEventsDropped(ClientScriptEventsDroppedPayload),
    // Requests addressed to this connection's client. Answer with `client.reply`.
    ClientPerformRequested(ClientPerformRequestedPayload),
    ClientCallRequested(ClientCallRequestedPayload),
    ClientPromptRequested(ClientPromptRequestedPayload),
    ClientPromptEnded(ClientPromptEndedPayload),
    /// Kore-only: a federated host's link went up or down.
    HostReachabilityChanged(HostReachabilityPayload),
    /// An event type this build doesn't know. Skip it; its `seq` still counts.
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionEventEnvelope {
    pub session_id: SessionId,
    pub event: SessionEvent,
}

/// One session's event. Structural events arrive before the
/// `session_view_changed` of the same change (rex-api/session.view.txt).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
// Wire messages are built once and sent; boxing variants buys nothing.
#[allow(clippy::large_enum_variant)]
#[serde(remote = "Self", tag = "type", content = "payload", rename_all = "snake_case")]
pub enum SessionEvent {
    /// Carries only the new revision. Re-fetch `session.view` when it is
    /// higher than the view you hold.
    SessionViewChanged(RevisionPayload),
    SessionLabelChanged(LabelPayload),
    WindowCreated(WindowLabelPayload),
    WindowClosed(WindowRef),
    WindowLabelChanged(WindowLabelPayload),
    ActiveWindowChanged(ActiveWindowPayload),
    /// Only the block's ID (measured); read the rest with
    /// `session.list_blocks` or `session.describe_block`.
    BlockCreated(BlockRef),
    BlockClosed(BlockRef),
    /// Kore-only: emitted when `session.set_block_config` updates a block's `panel_config`.
    BlockConfigChanged(BlockConfigChangedPayload),
    BlockOwnerChanged(BlockOwnerChangedPayload),
    /// An event a block emitted, such as `kore.terminal` `title_changed`.
    /// Sent only with `event_scope: all` or a `session.attach` attachment.
    BlockEvent(BlockEventPayload),
    ClientConnected(ClientConnectedPayload),
    ClientDisconnected(ClientDisconnectedPayload),
    ClientConnectionChanged(ClientConnectionPayload),
    CreatorChanged(CreatorChangedPayload),
    Unknown,
}

/// The `type` values [`Event`] knows. Any other type reads as `Event::Unknown`.
pub const EVENT_TYPES: &[&str] = &[
    "session_event",
    "session_created",
    "session_destroyed",
    "session_moved",
    "hosts_changed",
    "keymap_changed",
    "event_dropped",
    "client_joined",
    "client_left",
    "client_changed",
    "client_performed",
    "client_script_events_dropped",
    "client_perform_requested",
    "client_call_requested",
    "client_prompt_requested",
    "client_prompt_ended",
    "host_reachability_changed",
];

/// The `type` values [`SessionEvent`] knows.
pub const SESSION_EVENT_TYPES: &[&str] = &[
    "session_view_changed",
    "session_label_changed",
    "window_created",
    "window_closed",
    "window_label_changed",
    "active_window_changed",
    "block_created",
    "block_closed",
    "block_config_changed",
    "block_owner_changed",
    "block_event",
    "client_connected",
    "client_disconnected",
    "client_connection_changed",
    "creator_changed",
];

/// Reads a `{type, payload}` object, mapping a type outside `known` to `unknown`
/// whatever its payload is.
fn lenient_tagged<'de, D, T>(
    d: D,
    known: &[&str],
    parse: fn(Value) -> Result<T, serde_json::Error>,
    unknown: T,
) -> Result<T, D::Error>
where
    D: Deserializer<'de>,
{
    use serde::de::Error as _;
    let v = Value::deserialize(d)?;
    let t = v.get("type").and_then(Value::as_str).ok_or_else(|| D::Error::custom("event has no type"))?;
    if !known.contains(&t) {
        return Ok(unknown);
    }
    parse(v).map_err(D::Error::custom)
}

impl Serialize for Event {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        Event::serialize(self, s)
    }
}

impl<'de> Deserialize<'de> for Event {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        lenient_tagged(d, EVENT_TYPES, Event::deserialize, Event::Unknown)
    }
}

impl Serialize for SessionEvent {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        SessionEvent::serialize(self, s)
    }
}

impl<'de> Deserialize<'de> for SessionEvent {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        lenient_tagged(d, SESSION_EVENT_TYPES, SessionEvent::deserialize, SessionEvent::Unknown)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionRef {
    pub session_id: SessionId,
}

/// `session_created` (measured: Rex 1.0.1 frames): the session as
/// `session.list` lists it, under `session`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionCreatedPayload {
    pub session: SessionSummary,
}

/// `block_config_changed` (Kore-only): emitted on `session.set_block_config`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BlockConfigChangedPayload {
    pub block_id: BlockId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub panel_config: Option<Value>,
}

/// `block_owner_changed` (measured). `owner` is left out when the block
/// has no owner after the change, `previous` when it had none before.
/// `reason` says why, such as `create` or `disconnect`; a reader applies
/// the change whatever it says.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlockOwnerChangedPayload {
    pub block_id: BlockId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner: Option<ClientId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous: Option<ClientId>,
    pub reason: String,
}

/// `client_connected`, a session event (measured): the client that joined
/// the session, flat, not a [`ClientInfo`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClientConnectedPayload {
    pub client_id: ClientId,
    pub principal: Principal,
    pub connected_at: String,
}

/// `client_disconnected`, a session event (measured).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClientDisconnectedPayload {
    pub client_id: ClientId,
    pub principal: Principal,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionMovedPayload {
    pub session_id: SessionId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before_session_id: Option<SessionId>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostsChangedPayload {
    pub hash: String,
}

/// The reloaded configuration's `generation` and `hash` (rex-api/server.config_reload.txt).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeymapChangedPayload {
    pub generation: u64,
    pub hash: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EventDroppedPayload {
    /// The `type` of the event that was too large (the inner type for a `session_event`).
    pub event_type: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<SessionId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub block_id: Option<BlockId>,
    pub size_bytes: u64,
    /// Why the event was replaced. Left out (or `too_large`): it exceeded
    /// `max_message_bytes`; re-fetch what it describes. `call_ended`: a
    /// replayed `client_*_requested` whose call already failed while the
    /// client was lost; don't act on it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// [`EventDroppedPayload::reason`] of a call that ended while its client was lost.
pub const DROP_REASON_CALL_ENDED: &str = "call_ended";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClientPayload {
    pub client: ClientInfo,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClientRef {
    pub client_id: ClientId,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClientConnectionPayload {
    pub client_id: ClientId,
    pub connection_state: ConnectionState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub connection_lost_at: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ClientPerformedPayload {
    pub client_id: ClientId,
    pub requested_by: ClientId,
    pub action: String,
    /// Left out on success; otherwise the error code the caller got.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<ErrorCode>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClientScriptEventsDroppedPayload {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<SessionId>,
    pub count: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ClientPerformRequestedPayload {
    pub call_id: String,
    pub action: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub args: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<SessionId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub block_id: Option<BlockId>,
    pub requested_by: ClientId,
    pub timeout_ms: u32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ClientCallRequestedPayload {
    pub call_id: String,
    pub server: String,
    pub method: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub payload: Option<Value>,
}

/// Kore keeps today's `ui_prompt` shape (`title`, `message`, `kind`) inside the prompt.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ClientPromptRequestedPayload {
    pub call_id: String,
    pub prompt: Value,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClientPromptEndedPayload {
    pub call_id: String,
    /// `answered`, `cancelled`, or `timeout`. Close the prompt whatever it is.
    #[serde(default)]
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostReachabilityPayload {
    pub node_id: NodeId,
    /// The node's Rex-style `host_id`, once known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_id: Option<HostId>,
    pub online: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct RevisionPayload {
    pub revision: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LabelPayload {
    pub label: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WindowRef {
    pub window_id: WindowId,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WindowLabelPayload {
    pub window_id: WindowId,
    pub label: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActiveWindowPayload {
    /// Left out when the session has no windows left.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_id: Option<WindowId>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlockRef {
    pub block_id: BlockId,
}

/// `block_event` (measured: Rex 1.0.1 frames). The event's name is `name`,
/// not `type`, beside the block's `creator_name`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BlockEventPayload {
    pub block_id: BlockId,
    pub creator_name: String,
    pub name: String,
    #[serde(default)]
    pub payload: Value,
}

impl BlockEventPayload {
    /// The typed payload of a terminal block's event. `None` for another
    /// creator or a name [`TerminalEvent`] doesn't know, which a reader
    /// skips; `Some(Err)` for a known name whose payload doesn't fit.
    /// Rex's `com.superlogical.terminal` counts as the terminal creator.
    pub fn terminal(&self) -> Option<Result<TerminalEvent, serde_json::Error>> {
        let known = TERMINAL_EVENTS.iter().any(|e| e.name == self.name && e.supported);
        if !(is_terminal_creator(&self.creator_name) && known) {
            return None;
        }
        Some(serde_json::from_value(serde_json::json!({"name": self.name, "payload": self.payload})))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreatorChangedPayload {
    pub creator_name: String,
}

impl Event {
    /// The snapshot this event falls under, for [`SeqTracker`]. Events
    /// without one are never suppressed by a snapshot.
    ///
    /// Rex's rule, taken literally: a session snapshot (`session.attach`,
    /// and each session `session.bootstrap` attaches) holds back every
    /// event of that session, `block_event`, `block_*`, and `client_*`
    /// included ("every event from the session, including `block_event`",
    /// rex-api/session.attach.txt). The client drops those at or below the
    /// response's `seq` and applies the rest after the snapshot. What it
    /// drops is history: a bell or notification from before the attach
    /// shouldn't fire, and lasting terminal state is re-read with block
    /// methods.
    pub fn snapshot_scope(&self) -> Option<SnapshotScope> {
        match self {
            Event::SessionEvent(e) => Some(SnapshotScope::Session(e.session_id.clone())),
            // A replacement falls under the original's snapshot: it sits at
            // the original's seq, so it is deferred and dropped the same way.
            Event::EventDropped(d) => match d.event_type.as_str() {
                "session_created" | "session_destroyed" | "session_moved" => Some(SnapshotScope::SessionList),
                t if EVENT_TYPES.contains(&t) => None,
                _ => d.session_id.clone().map(SnapshotScope::Session),
            },
            Event::SessionCreated(_) | Event::SessionDestroyed(_) | Event::SessionMoved(_) => Some(SnapshotScope::SessionList),
            _ => None,
        }
    }

    /// Whether a connection receives this event (rex-api/session.attach_all.txt,
    /// rex-api/session.attach.txt, rex-api/session.destroy.txt,
    /// rex-api/client.reply.txt).
    ///
    /// `addressee` is the client the server built the event for. The
    /// `client_*_requested` events and `client_prompt_ended` carry a
    /// `call_id` that belongs to one client, so they go only to their
    /// addressee and never to anyone when it is `None`. The server makes one
    /// `client_prompt_requested`, with its own `call_id`, for every connected
    /// app ([`prompt_recipients`]). Other events are not addressed; pass `None`.
    pub fn delivered_to(&self, addressee: Option<&ClientId>, rx: &Receiver<'_>) -> bool {
        if let Some(share) = rx.share {
            return addressee.is_none() && self.delivered_to_share(share, rx);
        }
        match self {
            Event::ClientPerformRequested(_) | Event::ClientCallRequested(_) | Event::ClientPromptEnded(_) => {
                addressee == Some(rx.client_id)
            }
            Event::ClientPromptRequested(_) => addressee == Some(rx.client_id) && rx.kind == Some(ClientKind::App),
            _ if addressee.is_some() => false,
            Event::SessionEvent(e) => {
                if rx.joined.contains(&e.session_id) {
                    return true;
                }
                match rx.scope {
                    Some(EventScope::All) => true,
                    Some(EventScope::Session) => !matches!(e.event, SessionEvent::BlockEvent(_)),
                    None => false,
                }
            }
            // Destroying a session detaches every client, and each one hears
            // about it, including one joined only with `session.attach`.
            Event::SessionDestroyed(r) => rx.scope.is_some() || rx.joined.contains(&r.session_id),
            // An undone session comes back with no client attached.
            Event::SessionCreated(_) | Event::SessionMoved(_) => rx.scope.is_some(),
            // Any attachment: a connection joined only with session.attach
            // can hold a detached block on that node in list_blocks, whose
            // `reachable` no revision covers.
            Event::HostReachabilityChanged(_) => rx.scope.is_some() || !rx.joined.is_empty(),
            Event::ClientJoined(_)
            | Event::ClientLeft(_)
            | Event::ClientChanged(_)
            | Event::ClientPerformed(_)
            | Event::ClientScriptEventsDropped(_) => rx.scope == Some(EventScope::All),
            // Every connection hears these.
            Event::HostsChanged(_) | Event::KeymapChanged(_) => true,
            // Never decided on the replacement: the server decides on the
            // original event and substitutes `event_dropped` for each
            // receiving connection afterwards ([`Event::dropped`]).
            Event::EventDropped(_) => false,
            Event::Unknown => false,
        }
    }

    /// A share connection's rule ([`ShareScope`]): never addressed, never a
    /// server-wide event, and only the shared session's events once it is
    /// attached, without the client events that carry principals and with
    /// `block_event` only of the shared block.
    fn delivered_to_share(&self, share: ShareScope<'_>, rx: &Receiver<'_>) -> bool {
        let on = rx.joined.contains(share.session_id) || rx.scope.is_some();
        match self {
            Event::SessionEvent(e) if on && &e.session_id == share.session_id => match &e.event {
                SessionEvent::BlockEvent(be) => &be.block_id == share.block_id,
                SessionEvent::BlockConfigChanged(cfg) => &cfg.block_id == share.block_id,
                SessionEvent::ClientConnected(_)
                | SessionEvent::ClientDisconnected(_)
                | SessionEvent::ClientConnectionChanged(_) => false,
                _ => true,
            },
            Event::SessionDestroyed(r) => on && &r.session_id == share.session_id,
            _ => false,
        }
    }

    /// The `event_dropped` that replaces this event, at the same `seq`, on
    /// one connection that [`Self::delivered_to`] chose for the original,
    /// when the event's frame would exceed `max_message_bytes`.
    pub fn dropped(&self, size_bytes: u64) -> Event {
        let v = serde_json::to_value(self).unwrap_or(Value::Null);
        let inner = if v["type"] == "session_event" { &v["payload"]["event"] } else { &v };
        let str_at = |p: &Value, k: &str| p.get(k).and_then(Value::as_str).map(str::to_owned);
        Event::EventDropped(EventDroppedPayload {
            event_type: str_at(inner, "type").unwrap_or_default(),
            session_id: str_at(&v["payload"], "session_id")
                .or_else(|| str_at(&v["payload"]["session"], "session_id"))
                .map(SessionId::new),
            block_id: str_at(&inner["payload"], "block_id").map(BlockId::new),
            size_bytes,
            reason: None,
        })
    }

    /// The tombstone that replaces a `client_*_requested` event in a lost
    /// client's replay ring, at the same `seq`, once its call failed with
    /// `client_unavailable`. `None` for other events.
    pub fn call_ended(&self) -> Option<Event> {
        let event_type = match self {
            Event::ClientPerformRequested(_) => "client_perform_requested",
            Event::ClientCallRequested(_) => "client_call_requested",
            Event::ClientPromptRequested(_) => "client_prompt_requested",
            _ => return None,
        };
        Some(Event::EventDropped(EventDroppedPayload {
            event_type: event_type.into(),
            session_id: None,
            block_id: None,
            size_bytes: 0,
            reason: Some(DROP_REASON_CALL_ENDED.into()),
        }))
    }
}

/// The receiving side of [`Event::delivered_to`]: one connection's client.
#[derive(Debug, Clone, Copy)]
pub struct Receiver<'a> {
    pub client_id: &'a ClientId,
    /// `hello.client.kind`; `None` if it sent none.
    pub kind: Option<ClientKind>,
    /// Its `session.attach_all` (or `session.bootstrap`) scope, if any.
    pub scope: Option<EventScope>,
    /// Sessions it joined with `session.attach` or `session.bootstrap`.
    pub joined: &'a BTreeSet<SessionId>,
    /// Set when the connection's principal is a share link: what it shares.
    pub share: Option<ShareScope<'a>>,
}

/// What a share link shares: one session, and one block in it. A share
/// connection gets only that session's events, `block_event` only of that
/// block, and no event that names other clients' principals or other
/// nodes.
#[derive(Debug, Clone, Copy)]
pub struct ShareScope<'a> {
    pub session_id: &'a SessionId,
    pub block_id: &'a BlockId,
}

/// What a data stream may send to its block. A share link's stream is
/// read-only: its `TERM_INPUT` and `term_input` get `term_input_ack`
/// `{ok: false, deduped: false, error: "refused"}` and write nothing, and its
/// `TERM_RESIZE` and `resize` get `err` with code `refused` and change no
/// size. The ticket records the access of the principal that asked for it,
/// so the stream keeps it on whichever connection carries the `sub`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DataAccess {
    ReadWrite,
    ReadOnly,
}

impl DataAccess {
    pub fn for_caller(caller: CallerKind) -> Self {
        if caller == CallerKind::Share { DataAccess::ReadOnly } else { DataAccess::ReadWrite }
    }

    /// Whether input and size requests on the stream reach the block.
    pub fn allows_input(self) -> bool {
        self == DataAccess::ReadWrite
    }
}

/// The clients a `client_prompt_requested` goes to: every connected app,
/// each with its own `call_id` (rex-api/client.reply.txt). A client whose
/// connection is lost is skipped, and so is a share link's client, which
/// may answer nothing.
pub fn prompt_recipients<'a>(clients: impl IntoIterator<Item = &'a ClientInfo>) -> Vec<&'a ClientId> {
    clients
        .into_iter()
        .filter(|c| c.info.as_ref().and_then(|i| i.kind) == Some(ClientKind::App))
        .filter(|c| c.principal.kind != PRINCIPAL_KIND_SHARE)
        .filter(|c| c.connection_state != Some(ConnectionState::Lost))
        .map(|c| &c.client_id)
        .collect()
}

// ---------------------------------------------------------------------------
// Control frames on `/ws` (text). Rex frames with `type` renamed to `t`.
// ---------------------------------------------------------------------------

/// v2.0 client -> server text messages (`kore_proto::wire::ClientControl`)
/// that v2.1 keeps, for terminal data subscriptions. They share `/ws` with
/// [`ClientFrame`] and are told apart by `t`.
pub const RETAINED_V2_0_CLIENT_MESSAGES: &[&str] =
    &["sub", "unsub", "focus", "term_pause", "term_resume", "term_input", "resize", "ping"];
/// v2.0 server -> client text messages (`kore_proto::wire::ServerControl`)
/// that v2.1 keeps. `term_input_ack`, `pong`, and `err` stay on outbox
/// Tier 0; `geom` stays on its subscription's tier, ordered with its
/// `TERM_DATA`. None is part of the control lane's `seq` order.
pub const RETAINED_V2_0_SERVER_MESSAGES: &[&str] = &["term_input_ack", "pong", "geom", "err"];
/// v2.0 text messages v2.1 removes, client -> server and server -> client.
/// The server `hello` is replaced by `welcome`, which only answers a client
/// `hello`; the server never sends one unsolicited.
pub const REMOVED_V2_0_CLIENT_MESSAGES: &[&str] = &["own_block", "roster_sub", "roster_unsub", "events_sub", "layout_sync"];
pub const REMOVED_V2_0_SERVER_MESSAGES: &[&str] =
    &["hello", "roster", "layout_sync", "layout_tree", "undo_close", "activity", "ui_prompt", "open_url"];

/// Client -> server frames of the v2.1 control protocol.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "snake_case")]
pub enum ClientFrame {
    Hello(ControlHello),
    Request(RequestFrame),
}

/// Server -> client frames of the v2.1 control protocol.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
// Wire messages are built once and sent; boxing variants buys nothing.
#[allow(clippy::large_enum_variant)]
#[serde(tag = "t", rename_all = "snake_case")]
pub enum ServerFrame {
    Welcome(ControlWelcome),
    Response(ResponseFrame),
    Event(EventFrame),
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ControlHello {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_revision: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_min_revision: Option<u32>,
    /// From an earlier welcome, to resume the same client within the grace period.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reconnect_token: Option<String>,
    /// Kore-only: the last event `seq` the client applied, to replay the rest on resume.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_seq: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client: Option<ClientSelfInfo>,
    /// Optional client feature flags (e.g. `["snapshot.ghostty.v1"]`, PROTOCOL_V2.md §2.5).
    #[serde(default, deserialize_with = "null_default", skip_serializing_if = "Vec::is_empty")]
    pub features: Vec<String>,
    /// Optional client VT library ABI string (e.g. `"libghostty-vt-1.1"`, PROTOCOL_V2.md §2.5).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vt_abi: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ControlWelcome {
    pub protocol: String,
    /// The negotiated revision.
    pub api_revision: u32,
    /// The newest revision the server speaks (Rex field).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_server_revision: Option<u32>,
    pub api_min_revision: u32,
    pub limits: Limits,
    pub client: WelcomeClient,
    pub host_id: HostId,
    /// Kore-only: the daemon's federation node.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node_id: Option<NodeId>,
    pub boot_id: String,
    #[serde(default, deserialize_with = "null_default", skip_serializing_if = "Vec::is_empty")]
    pub carriers: Vec<Carrier>,
    #[serde(default, deserialize_with = "null_default", skip_serializing_if = "Vec::is_empty")]
    pub features: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Limits {
    pub max_message_bytes: u32,
    /// Kore-only. Rex's welcome has only `max_message_bytes` (study); a
    /// reader that gets no value assumes [`EVENT_BACKLOG_MAX_BYTES`].
    #[serde(default = "default_event_backlog_bytes")]
    pub event_backlog_bytes: u32,
}

fn default_event_backlog_bytes() -> u32 {
    EVENT_BACKLOG_MAX_BYTES as u32
}

impl Default for Limits {
    fn default() -> Self {
        Self { max_message_bytes: MAX_MESSAGE_BYTES as u32, event_backlog_bytes: EVENT_BACKLOG_MAX_BYTES as u32 }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WelcomeClient {
    pub id: ClientId,
    pub reconnect_token: String,
    /// True when a valid `reconnect_token` kept the client: same ID,
    /// attachments, scripts, owned blocks, and undo history (Rex).
    pub resumed: bool,
    /// Kore-only, set when `resumed`. True: the events after `hello.last_seq`
    /// follow at once and `seq` continues. False: nothing is replayed, `seq`
    /// restarts at 1, and the client must call `session.bootstrap`, as a
    /// Rex client always does.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replayed: Option<bool>,
    /// Kore-only, set when `replayed`: `hello.last_seq + 1`, the `seq` of
    /// the first replayed event. The server re-sends every ringed event
    /// above `last_seq`, including ones it had already written to the old
    /// connection, which may never have arrived.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_seq: Option<u64>,
}

/// The reconnect tokens the server accepts for one client during its grace
/// period. Every welcome rotates the token, but a connection can drop after
/// the server used the old token and before the client read the welcome
/// with the new one. So the token the client presented stays valid, beside
/// the new one, until the client proves it has the new one: by sending any
/// frame on the connection that got the welcome ([`Self::confirm`]), or by
/// presenting the new token. At most one predecessor is ever kept.
///
/// A client has at most one connection. A resume takes the client over:
/// the connection that had it is closed (a quick retry, or a half-open old
/// connection, never leaves two connections acting as one client), and
/// only frames on the connection that got the latest welcome confirm.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReconnectTokens {
    current: String,
    previous: Option<String>,
    /// Numbers the client's connections; the newest welcome's is current.
    connection: u64,
}

/// What a resume did ([`ReconnectTokens::rotate`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[must_use = "close the replaced connection"]
pub struct Takeover {
    /// The number of the connection that got this welcome. Pass it to
    /// [`ReconnectTokens::confirm`] with that connection's frames.
    pub connection: u64,
    /// The connection that had the client until now. If it is still open,
    /// the server stops reading it and closes it with 1008
    /// `resumed on another connection` before it sends the welcome.
    pub replaces: u64,
}

impl ReconnectTokens {
    /// The token of a new client's first welcome, on connection 1.
    pub fn new(first: impl Into<String>) -> Self {
        Self { current: first.into(), previous: None, connection: 1 }
    }

    /// The connection that got the latest welcome.
    pub fn connection(&self) -> u64 {
        self.connection
    }

    /// The token the latest welcome carried.
    pub fn current(&self) -> &str {
        &self.current
    }

    /// Whether a `hello.reconnect_token` resumes this client. Compared in
    /// constant time.
    pub fn accepts(&self, token: &str) -> bool {
        use subtle::ConstantTimeEq;
        let eq = |a: &str| bool::from(a.as_bytes().ct_eq(token.as_bytes()));
        eq(&self.current) | self.previous.as_deref().is_some_and(eq)
    }

    /// A welcome carrying `new` answers a hello that presented `used`, a
    /// token [`Self::accepts`] took. `used` is the one token the client is
    /// known to hold, so it stays valid until [`Self::confirm`]. The new
    /// connection takes the client over.
    pub fn rotate(&mut self, used: &str, new: impl Into<String>) -> Takeover {
        self.previous = Some(used.to_string());
        self.current = new.into();
        let replaces = self.connection;
        self.connection += 1;
        Takeover { connection: self.connection, replaces }
    }

    /// The client sent a frame on `connection`. Only the connection that
    /// got the latest welcome proves the client holds [`Self::current`],
    /// and then the predecessor stops working. Returns whether it did.
    pub fn confirm(&mut self, connection: u64) -> bool {
        let latest = connection == self.connection;
        if latest {
            self.previous = None;
        }
        latest
    }
}

/// What a `hello` gets (section "Resume").
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResumeDecision {
    /// No usable token: a new client, `seq` from 1.
    NewClient,
    /// The same client. `replayed` as in [`WelcomeClient::replayed`].
    Resumed { replayed: bool },
}

/// The old connection's event ring, as the server holds it at reconnect.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EventRing {
    /// The lowest `seq` still held; `None` if the ring was discarded, as
    /// after a backlog-overflow close.
    pub first_seq: Option<u64>,
    /// The `seq` the next event would have had.
    pub next_seq: u64,
}

/// Rex's rule first: a valid token within the grace period always keeps the
/// client. Replay is a separate, Kore-only step that needs `last_seq` and a
/// ring still holding `last_seq + 1`.
pub fn decide_resume(token_valid: bool, last_seq: Option<u64>, ring: Option<EventRing>) -> ResumeDecision {
    if !token_valid {
        return ResumeDecision::NewClient;
    }
    let replayed = match (last_seq, ring) {
        (Some(last), Some(EventRing { first_seq, next_seq })) if last < next_seq => {
            last + 1 == next_seq || first_seq.is_some_and(|f| f <= last + 1)
        }
        _ => false,
    };
    ResumeDecision::Resumed { replayed }
}

/// An extra transport the server offers, such as the mosh-style UDP carrier.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Carrier {
    pub carrier: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
    #[serde(default, deserialize_with = "null_default", skip_serializing_if = "Vec::is_empty")]
    pub subprotocols: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RequestFrame {
    pub id: String,
    pub method: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub payload: Option<Value>,
}

/// Exactly one of `payload` and `error` is set.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ResponseFrame {
    pub id: String,
    /// The `seq` of the last event queued to this connection before the
    /// server read the state the response describes, captured under the
    /// store lock that also covers applying a change and queuing its events
    /// (ordering rule 2), so the read and the events agree. The response is
    /// queued behind every event at or below it. For a snapshot response,
    /// drop the events of the covered state at or below it ([`SeqTracker`]).
    pub seq: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub payload: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<RpcError>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EventFrame {
    /// Starts at 1 and goes up by one per event on this client, with no gaps.
    pub seq: u64,
    pub payload: Event,
}

/// The state a snapshot response covers. Only Rex's three snapshot methods
/// suppress events, and only events about the state they cover
/// (rex-api/session.attach.txt, rex-api/session.attach_all.txt,
/// rex-api/session.bootstrap.txt). `session.view` and `session.list` are not
/// snapshots: a view refresh follows the revision rule, and a list result
/// never overwrites a newer event ([`ReplacingRead`]).
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum SnapshotScope {
    /// The session list and its order: `session.attach_all` and the
    /// `attach_all` part of `session.bootstrap`. Covers `session_created`,
    /// `session_destroyed`, and `session_moved`.
    SessionList,
    /// One session: `session.attach` and each session that
    /// `session.bootstrap` attaches. Covers every `session_event` of the
    /// session, `block_event` and the client events included
    /// ([`Event::snapshot_scope`]).
    Session(SessionId),
}

impl SnapshotScope {
    /// What a successful response of `method` covers, given its request and
    /// result. Empty for methods that aren't snapshots. For
    /// `session.bootstrap`, the covered sessions come from the result.
    pub fn covered_by(method: &str, request: &Value, result: &Value) -> Vec<SnapshotScope> {
        let session = |v: &Value| v.get("session_id").and_then(Value::as_str).map(|s| SnapshotScope::Session(SessionId::new(s)));
        match method {
            "session.attach" => session(request).into_iter().collect(),
            "session.attach_all" => vec![SnapshotScope::SessionList],
            "session.bootstrap" => {
                let mut out = vec![SnapshotScope::SessionList];
                if let Some(s) = result.get("selected_session").and_then(|s| s.get("session")) {
                    out.extend(session(s));
                }
                if let Some(list) = result.get("attached_sessions").and_then(Value::as_array) {
                    out.extend(list.iter().filter_map(|a| a.get("session").and_then(session)));
                }
                out
            }
            _ => Vec::new(),
        }
    }
}

/// A snapshot request in flight. Events of its scope that arrive before the
/// response are held back (`SeqVerdict::Defer`) and settled once it arrives.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PendingSnapshot {
    Scope(SnapshotScope),
    /// `session.bootstrap`, which may attach sessions the client can't name
    /// before the result: every scoped event is held back.
    Everything,
}

impl PendingSnapshot {
    /// The pending snapshot a request starts, if it is a snapshot method.
    pub fn for_request(method: &str, request: &Value) -> Option<PendingSnapshot> {
        match method {
            "session.bootstrap" => Some(PendingSnapshot::Everything),
            "session.attach_all" => Some(PendingSnapshot::Scope(SnapshotScope::SessionList)),
            "session.attach" => request
                .get("session_id")
                .and_then(Value::as_str)
                .map(|s| PendingSnapshot::Scope(SnapshotScope::Session(SessionId::new(s)))),
            _ => None,
        }
    }
}

/// Tracks the gapless `seq` contract and snapshot coverage on the receiving
/// side of one control connection.
///
/// Events and responses share one FIFO lane, so a response always follows
/// every event whose `seq` is at or below its own. Events with a higher `seq`
/// can arrive before it. Use:
/// 1. `begin_snapshot` when sending a snapshot request,
/// 2. `observe` for each event in arrival order; keep `Defer`red events in
///    arrival order,
/// 3. `end_snapshot` when its response (or error) arrives, apply the parts
///    of the snapshot it returns, then `settle` each deferred event in order.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SeqTracker {
    applied: u64,
    covered: BTreeMap<SnapshotScope, u64>,
    pending: BTreeMap<SnapshotScope, u32>,
    pending_everything: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SeqVerdict {
    /// Apply the event.
    Apply,
    /// A snapshot of the event's scope is in flight. Hold the event and
    /// `settle` it after the response.
    Defer,
    /// Already covered by a snapshot, or already seen. Drop it.
    Stale,
    /// A gap: the contract was broken. Close, reconnect, and bootstrap again.
    Gap { expected: u64, got: u64 },
}

impl SeqTracker {
    /// A tracker for a resumed connection whose events continue after `last_seq`.
    pub fn resume_from(last_seq: u64) -> Self {
        Self { applied: last_seq, ..Self::default() }
    }

    /// The highest `seq` observed, deferred events included. Send it as
    /// `hello.last_seq` on reconnect, and keep the deferred events: the
    /// server replays only what comes after it.
    pub fn applied(&self) -> u64 {
        self.applied
    }

    /// The tracker to continue with after a resume with `replayed: true`.
    /// Responses aren't replayed, so a snapshot that was in flight on the
    /// dropped connection never answers. The client sends each of them
    /// again before it reads any replayed event and passes them here as
    /// `reissued`. Coverage and the `seq` position carry over, and the
    /// events the client still holds stay deferred until the new responses
    /// arrive. After `replayed: false`, start from `SeqTracker::default()`.
    pub fn resumed(&self, reissued: &[PendingSnapshot]) -> SeqTracker {
        let mut t = SeqTracker { applied: self.applied, covered: self.covered.clone(), ..SeqTracker::default() };
        for p in reissued {
            t.begin_snapshot(p);
        }
        t
    }

    /// The `seq` of the newest snapshot of `scope`, 0 if none.
    pub fn covered(&self, scope: &SnapshotScope) -> u64 {
        self.covered.get(scope).copied().unwrap_or(0)
    }

    fn is_pending(&self, scope: &SnapshotScope) -> bool {
        self.pending_everything > 0 || self.pending.get(scope).is_some_and(|n| *n > 0)
    }

    pub fn begin_snapshot(&mut self, p: &PendingSnapshot) {
        match p {
            PendingSnapshot::Everything => self.pending_everything += 1,
            PendingSnapshot::Scope(s) => *self.pending.entry(s.clone()).or_default() += 1,
        }
    }

    /// Ends a snapshot request. `seq` is the response's `seq`; `covers` is
    /// what the result covers ([`SnapshotScope::covered_by`]), empty for an
    /// error response, which covers nothing.
    ///
    /// Returns the scopes whose part of the result to apply. Snapshot
    /// methods are unordered, so two snapshots of one scope can arrive in
    /// the opposite order to their `seq`. A scope whose coverage is already
    /// above `seq` is left out: that part of the result is older than state
    /// the client holds, and the client discards it.
    pub fn end_snapshot(&mut self, p: &PendingSnapshot, seq: u64, covers: &[SnapshotScope]) -> Vec<SnapshotScope> {
        match p {
            PendingSnapshot::Everything => self.pending_everything = self.pending_everything.saturating_sub(1),
            PendingSnapshot::Scope(s) => {
                if let Some(n) = self.pending.get_mut(s) {
                    *n = n.saturating_sub(1);
                    if *n == 0 {
                        self.pending.remove(s);
                    }
                }
            }
        }
        let mut fresh = Vec::new();
        for c in covers {
            let e = self.covered.entry(c.clone()).or_default();
            if seq >= *e {
                *e = seq;
                fresh.push(c.clone());
            }
        }
        fresh
    }

    /// Checks one event in arrival order. `scope` is
    /// [`Event::snapshot_scope`] of its payload.
    pub fn observe(&mut self, seq: u64, scope: Option<&SnapshotScope>) -> SeqVerdict {
        if seq <= self.applied {
            return SeqVerdict::Stale;
        }
        if seq != self.applied + 1 {
            return SeqVerdict::Gap { expected: self.applied + 1, got: seq };
        }
        self.applied = seq;
        self.settle(seq, scope)
    }

    /// Decides an event already counted by `observe`, such as a deferred one
    /// after its snapshot arrived.
    pub fn settle(&self, seq: u64, scope: Option<&SnapshotScope>) -> SeqVerdict {
        let Some(scope) = scope else { return SeqVerdict::Apply };
        if self.is_pending(scope) {
            SeqVerdict::Defer
        } else if seq <= self.covered(scope) {
            SeqVerdict::Stale
        } else {
            SeqVerdict::Apply
        }
    }
}

/// The client side of a result that replaces state but is not a snapshot:
/// `session.list`, `session.list_blocks`, `session.list_clients`, and
/// block methods such as `title`, `pwd`, or `size`. (`session.view`
/// follows the revision rule instead.) Such a result never
/// overwrites a newer event. While the request is in flight, [`Self::note`]
/// every event of the state it replaces that the client applies; when the
/// result arrives, apply it, then apply again, in order, the events
/// [`Self::finish`] returns: those with a `seq` above the result's, which
/// arrived before it and which the result may not reflect.
///
/// Object-model reads are queued under the store lock (ordering rule 2),
/// so for them no such event can arrive first and `finish` returns
/// nothing. Block methods read terminal state outside that lock, and
/// `block_event` is queued outside it, so for them it can.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReplacingRead {
    seen: Vec<u64>,
}

impl ReplacingRead {
    pub fn note(&mut self, seq: u64) {
        self.seen.push(seq);
    }

    /// The noted events to apply again on top of a result with `result_seq`.
    pub fn finish(self, result_seq: u64) -> Vec<u64> {
        self.seen.into_iter().filter(|s| *s > result_seq).collect()
    }
}

/// Rex 1.0.1's default server limits (rex-probe: `rex server --help` and
/// the 65th create of each kind). Each is configurable; 0 means no limit.
/// Exceeding one fails with `conflict` (409), and the CLI exits 1.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServerLimits {
    /// Sessions on this daemon.
    pub max_sessions: u32,
    /// Windows in one session.
    pub max_windows: u32,
    /// Blocks placed in one window, tiled and floating.
    pub max_panes: u32,
    /// Blocks in this daemon's store and its undo holds, across all
    /// sessions, wherever they run.
    pub max_blocks: u32,
}

impl Default for ServerLimits {
    fn default() -> Self {
        Self { max_sessions: 64, max_windows: 64, max_panes: 64, max_blocks: 1024 }
    }
}

impl ServerLimits {
    fn over(max: u32, after: usize) -> bool {
        max != 0 && after > max as usize
    }

    /// Before `session.create`, with the daemon's session count.
    pub fn check_sessions(&self, sessions: usize) -> Result<(), RpcError> {
        if Self::over(self.max_sessions, sessions + 1) {
            let m = self.max_sessions;
            return Err(RpcError::new(ErrorCode::Conflict, format!("server already has its maximum of {m} sessions; destroy one before creating another")));
        }
        Ok(())
    }

    /// Before a call creates `adding` windows in a session holding `windows`.
    pub fn check_windows(&self, windows: usize, adding: usize) -> Result<(), RpcError> {
        if adding > 0 && Self::over(self.max_windows, windows + adding) {
            let m = self.max_windows;
            return Err(RpcError::new(
                ErrorCode::Conflict,
                format!("limit reached: the session already has its maximum of {m} windows; close one before opening another"),
            ));
        }
        Ok(())
    }

    /// Before a call places `adding` blocks in `window`, which holds `panes`.
    pub fn check_panes(&self, window: &WindowId, panes: usize, adding: usize) -> Result<(), RpcError> {
        let after = panes + adding;
        if adding > 0 && Self::over(self.max_panes, after) {
            let m = self.max_panes;
            return Err(RpcError::new(
                ErrorCode::Conflict,
                format!("limit reached: window {window} would have {after} panes, more than its maximum of {m}; close a pane or use another window"),
            ));
        }
        Ok(())
    }

    /// Before a call creates `adding` blocks on a daemon holding `blocks`.
    pub fn check_blocks(&self, blocks: usize, adding: usize) -> Result<(), RpcError> {
        if adding > 0 && Self::over(self.max_blocks, blocks + adding) {
            let m = self.max_blocks;
            return Err(RpcError::new(
                ErrorCode::Conflict,
                format!("limit reached: the server already has its maximum of {m} blocks; close one before creating another"),
            ));
        }
        Ok(())
    }
}

/// WebSocket close codes the control protocol uses.
pub mod close_code {
    /// `event backlog exceeded`, `hello` timeout, or no common API revision.
    pub const POLICY: u16 = 1008;
    /// `keepalive timeout`.
    pub const GOING_AWAY: u16 = 1001;
}

// ---------------------------------------------------------------------------
// Errors
// ---------------------------------------------------------------------------

/// Error codes (rex-cli-study/03 section 2.1), plus Kore's `unauthorized`
/// and `host_unreachable`. Unknown codes read as `internal`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    BadRequest,
    NotSupported,
    RevisionTooLow,
    Unauthorized,
    Refused,
    NotFound,
    MethodNotFound,
    SessionNotFound,
    Conflict,
    ClientUnavailable,
    TooLarge,
    HostUnreachable,
    Timeout,
    #[serde(other)]
    Internal,
}

impl ErrorCode {
    pub const ALL: [ErrorCode; 14] = [
        ErrorCode::BadRequest,
        ErrorCode::NotSupported,
        ErrorCode::RevisionTooLow,
        ErrorCode::Unauthorized,
        ErrorCode::Refused,
        ErrorCode::NotFound,
        ErrorCode::MethodNotFound,
        ErrorCode::SessionNotFound,
        ErrorCode::Conflict,
        ErrorCode::ClientUnavailable,
        ErrorCode::TooLarge,
        ErrorCode::HostUnreachable,
        ErrorCode::Timeout,
        ErrorCode::Internal,
    ];

    /// HTTP status, as on Rex's error objects and Kore's REST responses.
    pub fn http_status(self) -> u16 {
        match self {
            ErrorCode::BadRequest | ErrorCode::NotSupported | ErrorCode::RevisionTooLow => 400,
            ErrorCode::Unauthorized => 401,
            ErrorCode::Refused => 403,
            ErrorCode::NotFound | ErrorCode::MethodNotFound | ErrorCode::SessionNotFound => 404,
            ErrorCode::Conflict | ErrorCode::ClientUnavailable => 409,
            ErrorCode::TooLarge => 413,
            ErrorCode::Internal => 500,
            ErrorCode::HostUnreachable => 502,
            ErrorCode::Timeout => 504,
        }
    }

    /// The `kore` CLI exit code for this error when a server returns it on
    /// an open connection, at Rex 1.0.1's measured levels (rex-probe). Only
    /// `method_not_found` exits 3 (`api call does.not.exist`); every other
    /// code a server returns in-band exits 1, `bad_request`, `conflict`,
    /// `timeout`, an in-band 403, and a `not_found` or `session_not_found`
    /// that a method returns included. A target that doesn't resolve is not
    /// an error code: `target.resolve` reports it as a result status, which
    /// exits 3 ([`CliFailure::Target`]). Kore's `unauthorized` and
    /// `host_unreachable` exit 4, as a connection that can't be used does.
    /// Commands that aren't `api call` use [`CliFailure::exit_code`], which
    /// also knows `block call`'s difference.
    pub fn cli_exit_code(self) -> i32 {
        match self {
            ErrorCode::MethodNotFound => cli_exit::TARGET,
            ErrorCode::Unauthorized | ErrorCode::HostUnreachable => cli_exit::UNREACHABLE,
            ErrorCode::BadRequest
            | ErrorCode::NotSupported
            | ErrorCode::RevisionTooLow
            | ErrorCode::Refused
            | ErrorCode::NotFound
            | ErrorCode::SessionNotFound
            | ErrorCode::Conflict
            | ErrorCode::ClientUnavailable
            | ErrorCode::TooLarge
            | ErrorCode::Timeout
            | ErrorCode::Internal => cli_exit::ERROR,
        }
    }
}

/// The CLI's exit levels, Rex 1.0.1's (rex-probe batches 1 and 2).
pub mod cli_exit {
    /// Success.
    pub const OK: i32 = 0;
    /// Everything not below: a server error on an open connection, a
    /// local failure, `wait --for` expiry.
    pub const ERROR: i32 = 1;
    /// The CLI rejected its own command line, flags or argument values,
    /// before sending anything.
    pub const USAGE: i32 = 2;
    /// A target that resolves to nothing or to several things, no app
    /// client for `open`, and `api call` of an unknown method.
    pub const TARGET: i32 = 3;
    /// The CLI can't reach or keep the server.
    pub const UNREACHABLE: i32 = 4;
    /// `kore events` stopped by an interrupt.
    pub const INTERRUPTED: i32 = 130;
}

/// The command that met a server error, where that changes the exit
/// ([`CliFailure::Server`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CliCommand {
    /// `kore api call` and every command that isn't listed below.
    Api,
    /// `kore block call METHOD`. Rex checks `METHOD` against the block's
    /// `api.methods` (from `session.describe_block`) before calling and
    /// exits 1 with `block <short-id> has no method "<m>"; methods: ...`
    /// (rex-probe `block_call_unknown_method`); a `method_not_found` the
    /// server still returns, because the methods changed in between,
    /// exits 1 the same way.
    BlockCall,
}

/// How the CLI connects or why it couldn't, for [`CliFailure::Connect`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConnectFailure {
    /// Nothing listens at the address and autostart is off, or the
    /// connection is refused or reset.
    NoServer,
    /// The global `--timeout` expired while connecting (Rex:
    /// `connecting to Rex server <addr> timed out after 1s; increase
    /// --timeout`). A CLI transport condition, not a server error code.
    Deadline,
    /// The server answered the `/ws` upgrade, or a REST call's auth check,
    /// with this HTTP status instead of accepting. 401 and 403 exit 4
    /// whatever the body says, coded (`unauthenticated`,
    /// `permission_denied`, `forbidden`) or not (measured); Kore exits 4
    /// for every other status here too.
    HttpStatus(u16),
    /// The connection closed before `welcome` (no common API revision, a
    /// bad `instance_id`, the 5-second hello deadline).
    ClosedBeforeWelcome,
}

/// One way a `kore` command can fail, and its exit code. The class, not
/// the error code alone, decides: Rex exits 4 for a 403 that refuses the
/// connection and 1 for a 403 on one request of an open connection, and 3
/// for `api call` of an unknown method but 1 for `block call` of one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CliFailure {
    /// The CLI rejected its own command line: an unknown flag or
    /// shorthand, a bad argument value (`split --ratio 0`, a 129-character
    /// label, an unknown key, invalid JSON for `block call`,
    /// `window move --index 0`, `cp` of a directory without `-r`), or a
    /// target with a control character ([`check_cli_target`]).
    Usage,
    /// `target.resolve` returned `not_found` or `ambiguous` for an
    /// argument, including `open`'s empty client query with no app
    /// connected (`client target default not found: no app client is
    /// connected`). Kore's `open` resolves its client this way, never
    /// through `client_unavailable`.
    Target,
    /// The CLI couldn't open a usable connection.
    Connect(ConnectFailure),
    /// The connection was lost after it opened, as when the server goes
    /// away while `events` streams (Rex: `server went away`), or a request
    /// got no answer before its deadline.
    ConnectionLost,
    /// The server answered a request with an error on an open connection.
    Server { code: ErrorCode, command: CliCommand },
    /// A failure on the CLI's side that isn't about the command line: a
    /// missing local `cp` source, `wait --for` expiry, an unknown host
    /// label for `hosts edit` or `hosts remove`, an unimplemented command.
    Local,
    /// `kore events` stopped by an interrupt.
    Interrupted,
}

impl CliFailure {
    pub fn exit_code(self) -> i32 {
        match self {
            CliFailure::Usage => cli_exit::USAGE,
            CliFailure::Target => cli_exit::TARGET,
            // Measured for 401 and 403 whatever the body; Kore choice for
            // every other status that refuses the connection, which leaves
            // the CLI without a usable server just the same.
            CliFailure::Connect(_) | CliFailure::ConnectionLost => cli_exit::UNREACHABLE,
            CliFailure::Server { code: ErrorCode::MethodNotFound, command: CliCommand::BlockCall } => cli_exit::ERROR,
            CliFailure::Server { code, .. } => code.cli_exit_code(),
            CliFailure::Local => cli_exit::ERROR,
            CliFailure::Interrupted => cli_exit::INTERRUPTED,
        }
    }
}

/// The CLI's own check of a target argument before any request, as Rex
/// does: a control character fails with Rex's message,
/// `target "bad\nquery" contains a control character`, and exit 2
/// ([`CliFailure::Usage`]). The server would answer `bad_request`, which
/// exits 1; the CLI never sends it.
pub fn check_cli_target(query: &str) -> Result<(), String> {
    if !query.chars().any(char::is_control) {
        return Ok(());
    }
    let mut quoted = String::from("\"");
    for c in query.chars() {
        match c {
            '\n' => quoted.push_str("\\n"),
            '\t' => quoted.push_str("\\t"),
            '\r' => quoted.push_str("\\r"),
            '"' => quoted.push_str("\\\""),
            '\\' => quoted.push_str("\\\\"),
            c if (c as u32) < 0x80 && c.is_control() => quoted.push_str(&format!("\\x{:02x}", c as u32)),
            c if c.is_control() => quoted.push_str(&format!("\\u{:04x}", c as u32)),
            c => quoted.push(c),
        }
    }
    quoted.push('"');
    Err(format!("target {quoted} contains a control character"))
}

/// The exit level for a REST error body with no readable error code, such
/// as a proxy's page or a v2.0 string error. 401 and 403 are refusals by
/// an auth layer (4); 404 and 410 name nothing (3); 408 and the gateway
/// statuses are transport failures (4); any other answer is a server
/// error (1). Only the CLI's own command-line errors exit 2.
pub fn cli_exit_code_for_status(status: u16) -> i32 {
    match status {
        401 | 403 | 408 | 502 | 503 | 504 => cli_exit::UNREACHABLE,
        404 | 410 => cli_exit::TARGET,
        _ => cli_exit::ERROR,
    }
}

/// Classifies a failed REST call (`POST /api/v2/call/<method>`). A REST
/// call has no separate connect phase, so its auth check plays that part:
/// a 401 exits 4 whatever the body says, and so does a 403 unless its code
/// is `refused`, the only code Kore's method layer answers with 403 (an
/// in-band refusal, exit 1). Other statuses: the body's code decides, and
/// the status is used only when the body has no code. An unknown code is
/// `internal` (1).
pub fn cli_exit_code_for_rest(status: u16, body: &[u8]) -> i32 {
    let code = serde_json::from_slice::<Value>(body)
        .ok()
        .and_then(|v| v.get("error")?.get("code")?.as_str().map(str::to_owned));
    let parsed = code.as_deref().map(|c| serde_json::from_value::<ErrorCode>(Value::String(c.to_owned())).unwrap_or(ErrorCode::Internal));
    match (status, code.as_deref(), parsed) {
        (401, _, _) => CliFailure::Connect(ConnectFailure::HttpStatus(401)).exit_code(),
        (403, Some("refused"), _) => ErrorCode::Refused.cli_exit_code(),
        (403, _, _) => CliFailure::Connect(ConnectFailure::HttpStatus(403)).exit_code(),
        (_, _, Some(c)) => c.cli_exit_code(),
        (_, _, None) => cli_exit_code_for_status(status),
    }
}

/// Validate an explicit target argument that must be non-empty, non-whitespace,
/// and free of ASCII/Unicode control characters (Universal Invariant I1).
pub fn check_explicit_cli_target(query: &str) -> Result<(), String> {
    if query.trim().is_empty() {
        return Err("target cannot be empty".to_string());
    }
    check_cli_target(query)
}

/// Structured 2FA confirmation challenge returned by the daemon when a
/// high-blast-radius destructive action (`session.destroy` on `default` or
/// multi-block sessions, `session.close_window` with multiple blocks/agents,
/// `block.close` on a running Agent pane) requires explicit confirmation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConfirmationChallenge {
    /// Single-use short-lived token to pass back via `X-Kore-Confirm: <token>`.
    pub token: String,
    /// Action name (e.g. `session.destroy`, `session.close_window`, `block.close`).
    pub action: String,
    /// Target entity ID (`session:...`, `window:...`, `block:...`).
    pub target_id: String,
    /// Human-readable label of the target.
    pub target_label: String,
    /// Number of live blocks affected.
    pub block_count: usize,
    /// Active AI agent providers/processes currently running in affected blocks.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub active_agents: Vec<String>,
    /// Affected block labels/IDs (capped for display).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub affected_blocks: Vec<String>,
    /// Human-readable impact summary.
    pub summary: String,
    /// Seconds until `token` expires.
    pub expires_in_secs: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Error)]
#[error("{code:?}: {message}")]
pub struct RpcError {
    pub code: ErrorCode,
    pub message: String,
    pub status: u16,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confirmation: Option<ConfirmationChallenge>,
}

impl RpcError {
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            status: code.http_status(),
            confirmation: None,
        }
    }

    pub fn confirmation_required(
        message: impl Into<String>,
        challenge: ConfirmationChallenge,
    ) -> Self {
        Self {
            code: ErrorCode::Refused,
            message: message.into(),
            status: ErrorCode::Refused.http_status(),
            confirmation: Some(challenge),
        }
    }
}

// ---------------------------------------------------------------------------
// Method registry
// ---------------------------------------------------------------------------

/// What attachment a method needs on the calling connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Attach {
    /// None.
    None,
    /// Attached to `session_id` by `session.attach`, `session.bootstrap`, or
    /// `session.attach_all`; otherwise `conflict`.
    Any,
    /// Joined `session_id` with `session.attach` or `session.bootstrap`
    /// (`data.connect`: `conflict`; `own_block`, `disown_block`: `bad_request`).
    Joined,
    /// As [`Attach::Any`], but only when the request has a `session_id`:
    /// `focus_history.reverse` ("The client must be attached to it").
    /// Rex names no code; Kore uses `conflict`, as for [`Attach::Any`].
    IfGiven,
}

/// Which principals may call a method. A caller the level doesn't allow
/// fails with `refused` (403), as Rex fails a non-local
/// `server.config_reload` "with status 403".
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Access {
    /// Kore: every principal [`Access::Any`] allows, plus share links. For
    /// a share principal the call is limited to the shared session and
    /// block: any other `session_id` or `block_id` is `refused`, session
    /// lists name only the shared session, `session.bootstrap` refuses
    /// `event_scope: all` ([`BootstrapRequest::check_share`]), and its data
    /// streams are read-only ([`DataAccess`]).
    Share,
    /// Every authenticated client principal: the local socket, bearer
    /// tokens, and CLIs relayed from a remote block. Not share links, and
    /// not peer daemons, which use the peer link's own calls.
    Any,
    /// Kore: [`Access::Any`] plus peer daemons (`node`), for the read-only
    /// server calls a peer may make about the daemon it links to.
    Federated,
    /// Kore: the local Unix socket or a bearer-token principal; never a
    /// share link or a peer daemon.
    Owner,
    /// Rex `Local: true`: only over the local Unix socket.
    Local,
}

/// How the server authenticated the caller of a method, for [`Access::allows`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CallerKind {
    /// The local Unix socket (principal kind `peer`).
    LocalSocket,
    /// A bearer token over TCP (`token`).
    Token,
    /// A paired client bearer token (`kore_c_*`, scoped device token).
    /// Allowed standard session/terminal operations (`Access::Any`), but NOT
    /// owner-only administrative mutations (`Access::Owner`, e.g. `server.stop`,
    /// `hosts.put`, `server.pairing.*`, UDS/non-loopback tunnels).
    PairedClient,
    /// A federated peer daemon (`node`).
    Node,
    /// Kore: a `kore` CLI in a block running on another node, which that
    /// node's daemon relays to the session's home over the peer link
    /// (open question 15). The principal is the uid the node read with
    /// `SO_PEERCRED`, attested by the node.
    Relayed,
    /// A share link (`share`).
    Share,
    /// Not identified (`anonymous`): Kore lets it call nothing.
    Anonymous,
}

impl Access {
    pub fn allows(self, caller: CallerKind) -> bool {
        use CallerKind::*;
        match self {
            Access::Share => matches!(caller, LocalSocket | Token | PairedClient | Relayed | Share),
            Access::Any => matches!(caller, LocalSocket | Token | PairedClient | Relayed),
            Access::Federated => matches!(caller, LocalSocket | Token | PairedClient | Relayed | Node),
            Access::Owner => matches!(caller, LocalSocket | Token),
            Access::Local => caller == LocalSocket,
        }
    }
}

/// The `kore.terminal` block methods a share principal may call, on the
/// shared block only (directly or through `block.method`).
pub const SHARE_TERMINAL_METHODS: &[&str] = &["format"];

/// Where a method can be called.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Surface {
    /// `/ws` request frame and `POST /api/v2/call/<method>`.
    Both,
    /// `/ws` only: the method needs a connection's identity or event stream.
    WsOnly,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MethodSpec {
    pub name: &'static str,
    /// Runs in arrival order with the other ordered methods on one connection.
    pub ordered: bool,
    pub attach: Attach,
    pub surface: Surface,
    /// Same name and contract as the Rex method.
    pub rex: bool,
    pub access: Access,
}

const fn m(name: &'static str, ordered: bool, attach: Attach, surface: Surface, rex: bool) -> MethodSpec {
    MethodSpec { name, ordered, attach, surface, rex, access: Access::Any }
}

const fn restricted(spec: MethodSpec, access: Access) -> MethodSpec {
    MethodSpec { access, ..spec }
}

use Attach::{Any as A, Joined as J, None as N};
use Surface::{Both as B, WsOnly as W};

/// Every control method Kore v2.1 defines. Block methods of the
/// `kore.terminal` creator are listed separately in [`TERMINAL_METHODS`].
pub const METHODS: &[MethodSpec] = &[
    // session lifecycle
    m("session.create", false, N, B, true),
    m("session.destroy", false, A, B, true),
    m("session.list", false, N, B, true),
    m("session.move", false, A, B, true),
    m("session.set_label", false, A, B, true),
    restricted(m("session.view", false, A, B, true), Access::Share),
    restricted(m("session.list_blocks", false, A, B, true), Access::Share),
    m("session.list_clients", false, A, B, true),
    m("session.help", false, A, B, true),
    // attachment
    restricted(m("session.attach", false, N, W, true), Access::Share),
    m("session.attach_all", false, N, W, true),
    restricted(m("session.bootstrap", false, N, W, true), Access::Share),
    restricted(m("session.detach", false, N, W, true), Access::Share),
    // windows
    m("session.new_window", true, A, B, true),
    m("session.close_window", true, A, B, true),
    m("session.focus_window", true, A, B, true),
    m("session.focus_next_window", true, A, B, true),
    m("session.focus_previous_window", true, A, B, true),
    m("session.move_window", true, A, B, true),
    m("session.set_window_label", false, A, B, true),
    m("session.transfer_window", true, A, B, true),
    // splits, blocks, panes
    m("session.new_split", true, A, B, true),
    m("session.new_block", false, A, B, true),
    m("session.describe_block", false, A, B, true),
    m("session.detach_block", true, A, B, true),
    m("session.move_block", true, A, B, true),
    m("session.swap_blocks", true, A, B, true),
    m("session.resize_pane", true, A, B, true),
    m("session.zoom_block", true, A, B, true),
    m("session.set_block_label", false, A, B, true),
    m("session.set_block_config", true, A, B, false),
    m("session.own_block", true, J, W, true),
    m("session.disown_block", true, J, W, true),
    // focus
    m("session.focus_block", true, A, B, true),
    m("session.focus_direction", true, A, B, true),
    m("session.focus_next_pane", true, A, B, true),
    m("session.focus_previous_pane", true, A, B, true),
    m("focus_history.reverse", true, Attach::IfGiven, W, true),
    // floating layers
    m("session.new_layer", true, A, B, true),
    m("session.float_block", true, A, B, true),
    m("session.close_layer", true, A, B, true),
    m("session.raise_layer", true, A, B, true),
    m("session.lower_layer", true, A, B, true),
    m("session.resize_layer", true, A, B, true),
    m("session.set_layer_state", true, A, B, true),
    // blocks
    m("block.close", true, A, B, true),
    m("block.event", true, A, B, true),
    restricted(m("block.method", false, A, B, true), Access::Share),
    // Kore-only: await semantic terminal transitions (prompt ready, command
    // started/finished, block exited) without polling. Read-only observation.
    m("block.wait", false, A, B, false),
    m("block_creator.list", false, N, B, true),
    restricted(m("data.connect", false, J, W, true), Access::Share),
    // clients
    m("client.list", false, N, B, true),
    m("client.inspect", false, N, B, true),
    m("client.set_label", false, N, W, true),
    m("client.undo_close", true, N, W, true),
    m("client.perform", false, N, B, true),
    m("client.reply", false, N, W, true),
    m("client.keymap", false, N, W, true),
    m("client.action", true, N, W, true),
    m("client.key", true, A, W, true),
    m("client.set_script", false, N, W, true),
    // targets
    m("target.resolve", false, N, B, true),
    m("target.complete", false, N, B, true),
    // server and hosts
    restricted(m("server.status", false, N, B, true), Access::Federated),
    restricted(m("server.version", false, N, B, true), Access::Federated),
    restricted(m("server.whoami", false, N, B, true), Access::Federated),
    restricted(m("server.config_reload", false, N, B, true), Access::Local),
    restricted(m("server.stop", false, N, B, true), Access::Owner),
    restricted(m("server.pairing.open", false, N, B, true), Access::Owner),
    restricted(m("server.pairing.confirm", false, N, B, true), Access::Owner),
    restricted(m("server.pairing.reject", false, N, B, true), Access::Owner),
    restricted(m("server.pairing.close", false, N, B, true), Access::Owner),
    restricted(m("server.pairing.remove", false, N, B, true), Access::Owner),
    m("hosts.list", false, N, B, true),
    restricted(m("hosts.put", false, N, B, true), Access::Owner),
    restricted(m("hosts.remove", false, N, B, true), Access::Owner),
    // batch
    m("batch.apply", false, N, B, false),
    // discovery
    m("help.all", false, N, B, true),
];

/// Block methods of `kore.terminal` (Rex: `com.superlogical.terminal.*`).
/// Called as `kore.terminal.<name>` or through `block.method`.
pub const TERMINAL_METHODS: &[&str] = &[
    "blob_read",
    "clear",
    "clipboard_read",
    "command_history",
    "download_begin",
    "format",
    "input_mode",
    "list_dir",
    "modes",
    "ports",
    "process",
    "program_resume_records",
    "program_status",
    "pwd",
    "reset",
    "resize",
    "set_theme",
    "size",
    "title",
    "upload_begin",
    "write",
    // Kore-only
    "wake",
    "set_ephemeral",
    "capture",
    "send_key",
    "rename",
];

/// A `block_event` name of the `kore.terminal` creator.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TerminalEventSpec {
    pub name: &'static str,
    /// Kore v2.1 sends it. When false the event is never sent; follow the
    /// matching method by polling, if there is one.
    pub supported: bool,
    /// Rex sends an event with this name (rex-cli-study/03 section 3.2).
    pub rex: bool,
}

const fn te(name: &'static str, supported: bool, rex: bool) -> TerminalEventSpec {
    TerminalEventSpec { name, supported, rex }
}

/// Every `block_event` name of `kore.terminal`, sorted. The payloads are
/// in PROTOCOL_V2.md "Terminal block events".
pub const TERMINAL_EVENTS: &[TerminalEventSpec] = &[
    te("bell", true, true),
    te("child_exited", true, true),
    te("clipboard_written", true, true),
    te("desktop_notification", true, true),
    te("ports_changed", true, true),
    te("process_changed", true, true),
    te("program_resume_changed", true, true),
    te("program_status_changed", true, true),
    te("program_status_removed", true, true),
    te("progress_report", true, true),
    te("pwd_changed", true, true),
    te("selection_copied", false, true),
    te("semantic_prompt", true, false),
    te("size_changed", true, true),
    te("title_changed", true, true),
    te("url_clicked", false, true),
];

/// Looks up a control method. Full block-method names (`kore.terminal.write`)
/// are not in this table; see [`TERMINAL_METHODS`].
pub fn method(name: &str) -> Option<&'static MethodSpec> {
    METHODS.iter().find(|m| m.name == name)
}

/// The REST path for a method callable over HTTP.
pub fn rest_path(name: &str) -> Option<String> {
    method(name).filter(|m| m.surface == Surface::Both).map(|m| format!("/api/v2/call/{}", m.name))
}

// ---------------------------------------------------------------------------
// Migration from the v2.0 single global layout tree
// ---------------------------------------------------------------------------

/// A block the v2.0 daemon knows about, as the migration needs it: every
/// local block, and the remote blocks reachable peers reported.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LegacyBlock {
    pub block_id: BlockId,
    pub label: String,
    pub host_id: HostId,
    pub node_id: NodeId,
    pub created_at_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum MigrationError {
    #[error("layout_tree.json: {0}")]
    Malformed(String),
}

/// What [`migrate_layout_tree`] needs besides the old tree.
#[derive(Debug, Clone, Copy)]
pub struct MigrationInput<'a> {
    pub host_id: &'a HostId,
    pub node_id: &'a NodeId,
    /// Every local block, and the remote blocks reachable peers reported.
    pub blocks: &'a [LegacyBlock],
    /// v2.0 `node_ip` (as the peer table and `remote_blocks` write it) to
    /// `node_id`, for every peer whose `node_id` is known.
    pub peer_nodes: &'a BTreeMap<String, NodeId>,
    /// Some peer in the host list hasn't answered yet.
    pub peers_pending: bool,
    pub session_label: &'a str,
}

/// The result of [`migrate_layout_tree`].
#[derive(Debug, Clone, PartialEq)]
pub struct Migration {
    pub store: ObjectModelStore,
    /// Placed blocks whose node hasn't answered: kept, unreachable, until a
    /// peer claims them. A leaf `remote_blocks` names is bound to its peer
    /// (`node_id`, or [`BlockEntity::legacy_node_ip`] while that is unknown).
    pub unresolved: Vec<BlockId>,
    /// IDs two nodes both use (8-hex IDs were minted per node). The block
    /// the tree places keeps the ID in this store: the remote one when
    /// `remote_blocks` names the leaf, else the local one. A remote block
    /// that loses stays in its own node's store.
    pub collisions: Vec<BlockId>,
    /// Local blocks that lost a collision to a remote leaf, with the fresh
    /// ID each now has in this store, as a detached block. Before boot
    /// reconciliation the daemon re-keys their shims and checkpoints to the
    /// new ID, so they are never reaped. Their shells keep the old
    /// `KORE_BLOCK`, which now names the remote block; the daemon logs it.
    pub renamed: Vec<(BlockId, BlockId)>,
}

/// Converts v2.0 `layout_tree.json` (`{revision, root, focused_block,
/// zoomed_block, remote_blocks?}`, nodes `{"type":"leaf",block_id}` and
/// `{"type":"split",id,dir:"row"|"col",ratio,a,b}`) into a store with one
/// session holding one window. Local blocks the tree doesn't place become
/// detached; remote blocks join only if the tree places them.
///
/// `remote_blocks` (`block_id -> node_ip`, main's `LayoutTree`) marks a
/// leaf as remote, so it is never taken for a local block: it gets the
/// block of the peer at that `node_ip`, wins a collision over a local
/// block with the same ID, and is kept bound to that peer while the peer
/// is down, even with no other peer pending. Any other leaf naming no
/// known block is kept unresolved while `peers_pending`, and dropped
/// otherwise. `mint` returns fresh UUIDs.
pub fn migrate_layout_tree(
    old: Option<&Value>,
    input: MigrationInput<'_>,
    mint: &mut dyn FnMut() -> u128,
) -> Result<Migration, MigrationError> {
    let MigrationInput { host_id, node_id, blocks, peer_nodes, peers_pending, session_label } = input;
    let mut store = ObjectModelStore::new(host_id.clone(), node_id.clone());
    let session_id = SessionId::from_uuid(mint());

    // remote_blocks: which leaves are remote, and on which peer.
    let remote_ip: BTreeMap<BlockId, String> = old
        .and_then(|v| v.get("remote_blocks"))
        .and_then(Value::as_object)
        .map(|m| m.iter().filter_map(|(k, v)| Some((BlockId::new(k), v.as_str()?.to_string()))).collect())
        .unwrap_or_default();
    let remote_node = |id: &BlockId| remote_ip.get(id).and_then(|ip| peer_nodes.get(ip));

    fn convert(
        v: &Value,
        keep: &dyn Fn(&BlockId) -> bool,
        mint: &mut dyn FnMut() -> u128,
    ) -> Result<Option<TreeNode>, MigrationError> {
        match v.get("type").and_then(Value::as_str) {
            Some("leaf") => {
                let id = v.get("block_id").and_then(Value::as_str).ok_or_else(|| MigrationError::Malformed("leaf without block_id".into()))?;
                let id = BlockId::new(id);
                Ok(keep(&id).then_some(TreeNode::Block { block_id: id }))
            }
            Some("split") => {
                let dir = match v.get("dir").and_then(Value::as_str) {
                    Some("col") => SplitDirection::Vertical,
                    _ => SplitDirection::Horizontal,
                };
                let ratio = v.get("ratio").and_then(Value::as_f64).filter(|r| ratio_is_valid(*r)).unwrap_or(0.5);
                let a = convert(v.get("a").ok_or_else(|| MigrationError::Malformed("split without a".into()))?, keep, mint)?;
                let b = convert(v.get("b").ok_or_else(|| MigrationError::Malformed("split without b".into()))?, keep, mint)?;
                Ok(match (a, b) {
                    (Some(a), Some(b)) => Some(TreeNode::Split {
                        split_id: SplitId::from_uuid(mint()),
                        direction: dir,
                        ratio,
                        before: Box::new(a),
                        after: Box::new(b),
                    }),
                    (one, other) => one.or(other),
                })
            }
            other => Err(MigrationError::Malformed(format!("unknown node type {other:?}"))),
        }
    }

    let all_ids: BTreeSet<&BlockId> = blocks.iter().map(|b| &b.block_id).collect();
    let keep = |id: &BlockId| peers_pending || all_ids.contains(id) || remote_ip.contains_key(id);
    let (root, old_revision, focused, zoomed) = match old {
        None | Some(Value::Null) => (None, 0, None, None),
        Some(v) => {
            let root = match v.get("root") {
                None | Some(Value::Null) => None,
                Some(r) => convert(r, &keep, mint)?,
            };
            let id_field = |k: &str| v.get(k).and_then(Value::as_str).map(BlockId::new);
            (root, v.get("revision").and_then(Value::as_u64).unwrap_or(0), id_field("focused_block"), id_field("zoomed_block"))
        }
    };
    let placed: Vec<BlockId> = root.as_ref().map(|r| r.block_ids().into_iter().cloned().collect()).unwrap_or_default();

    // Which block each ID names in this store. A placed leaf that
    // remote_blocks marks remote takes the block of that peer (or none yet,
    // if the peer is down); everything else prefers the local block.
    let mut by_id: BTreeMap<&BlockId, Vec<&LegacyBlock>> = BTreeMap::new();
    for b in blocks {
        by_id.entry(&b.block_id).or_default().push(b);
    }
    let mut collisions = BTreeSet::new();
    let mut chosen: BTreeMap<BlockId, Option<&LegacyBlock>> = BTreeMap::new();
    let mut losers: Vec<&LegacyBlock> = Vec::new();
    for (id, list) in &by_id {
        let nodes: BTreeSet<&NodeId> = list.iter().map(|b| &b.node_id).collect();
        if nodes.len() > 1 {
            collisions.insert((*id).clone());
        }
        let local = list.iter().copied().find(|b| &b.node_id == node_id);
        let is_placed = placed.contains(id);
        if is_placed && remote_ip.contains_key(*id) {
            let remote = remote_node(id).and_then(|n| list.iter().copied().find(|b| &b.node_id == n));
            chosen.insert((*id).clone(), remote);
            losers.extend(local);
        } else if let Some(l) = local {
            chosen.insert((*id).clone(), Some(l));
        } else if is_placed {
            chosen.insert((*id).clone(), list.first().copied());
        }
    }

    let mut windows = Vec::new();
    let mut active_window_id = None;
    if let Some(root) = root {
        let window_id = WindowId::from_uuid(mint());
        // v2.0 lets focus and zoom differ: `focus()` doesn't clear the zoom,
        // `zoom(Some(id))` doesn't move focus, and a focused leaf that goes
        // away falls back to the first leaf. Its Web UI shows the zoomed
        // block full-screen wherever focus is. In Rex, focus on a different
        // tiled block ends the tiled zoom (rex-api/session.zoom_block.txt).
        // So a zoom on a placed block wins: focus moves to it, and it is
        // both tiled_zoomed_block_id and zoomed_block_id, "the focused
        // block, if it is zoomed", which keeps what the user saw. A zoom on
        // a block the tree no longer places is dropped.
        let tiled_zoomed_block_id = zoomed.filter(|z| placed.contains(z));
        let focused_block_id = tiled_zoomed_block_id
            .clone()
            .or_else(|| focused.filter(|f| placed.contains(f)))
            .unwrap_or_else(|| placed[0].clone());
        let zoomed_block_id = tiled_zoomed_block_id.clone();
        windows.push(WindowEntity {
            label: default_label("Window", window_id.as_str()),
            window_id: window_id.clone(),
            layers: vec![LayerEntity {
                layer_id: LayerId::from_uuid(mint()),
                kind: LayerKind::Tiled,
                bounds: FULL_RECT,
                state: None,
                root: Some(root),
                last_focused_block_id: Some(focused_block_id.clone()),
            }],
            tiled_zoomed_block_id,
            zoomed_block_id,
            focused_block_id: Some(focused_block_id),
            layer_focus_order: Vec::new(),
        });
        active_window_id = Some(window_id);
    }
    let entity = |id: &BlockId, b: Option<&LegacyBlock>| BlockEntity {
        block_id: id.clone(),
        session_id: session_id.clone(),
        label: b.map_or_else(|| default_label("Block", id.as_str()), |b| b.label.clone()),
        creator_name: TERMINAL_CREATOR.into(),
        flavor: TERMINAL_SHELL_FLAVOR.into(),
        host_id: b.map(|b| b.host_id.clone()).unwrap_or_default(),
        node_id: b.map(|b| b.node_id.clone()).or_else(|| remote_node(id).cloned()),
        legacy_node_ip: if b.is_none() && remote_node(id).is_none() { remote_ip.get(id).cloned() } else { None },
        options: None,
        panel_config: None,
        created_at_ms: b.map_or(0, |b| b.created_at_ms),
        last_exit: None,
    };
    let mut entities: BTreeMap<BlockId, BlockEntity> = BTreeMap::new();
    for (id, b) in &chosen {
        entities.insert(id.clone(), entity(id, *b));
    }
    let mut unresolved = Vec::new();
    for id in &placed {
        let resolved = entities.get(id).is_some_and(|e| chosen.get(id).is_some_and(Option::is_some) && e.node_id.is_some());
        if !resolved {
            unresolved.push(id.clone());
            entities.entry(id.clone()).or_insert_with(|| entity(id, None));
        }
    }
    let mut renamed = Vec::new();
    for l in losers {
        let new_id = BlockId::from_uuid(mint());
        entities.insert(new_id.clone(), entity(&new_id, Some(l)));
        renamed.push((l.block_id.clone(), new_id));
    }
    let detached_block_ids = entities.keys().filter(|id| !placed.contains(id)).cloned().collect();

    store.sessions.push(SessionEntity {
        session_id,
        label: session_label.to_string(),
        auto_label: session_label.to_string(),
        revision: old_revision.saturating_add(REVISION_RESTORE_JUMP),
        active_window_id,
        windows,
        detached_block_ids,
    });
    store.blocks = entities.into_values().collect();
    Ok(Migration { store, unresolved, collisions: collisions.into_iter().collect(), renamed })
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use serde::de::DeserializeOwned;
    use serde_json::json;

    /// Numbers compare as f64 so `0` and `0.0` match.
    fn norm(v: Value) -> Value {
        match v {
            Value::Number(n) => json!(n.as_f64().unwrap()),
            Value::Array(a) => Value::Array(a.into_iter().map(norm).collect()),
            Value::Object(o) => Value::Object(o.into_iter().map(|(k, v)| (k, norm(v))).collect()),
            other => other,
        }
    }

    /// Serialize, parse back, and require equality.
    fn roundtrip<T: Serialize + DeserializeOwned + PartialEq + fmt::Debug>(v: &T) -> Value {
        let s = serde_json::to_string(v).unwrap();
        let back: T = serde_json::from_str(&s).unwrap_or_else(|e| panic!("reparse {s}: {e}"));
        assert_eq!(&back, v, "roundtrip changed the value: {s}");
        serde_json::from_str(&s).unwrap()
    }

    /// Parse a Rex example, require it to serialize back to the same JSON, and round-trip it.
    fn golden<T: Serialize + DeserializeOwned + PartialEq + fmt::Debug>(src: &str) -> T {
        let original: Value = serde_json::from_str(src).unwrap();
        let parsed: T = serde_json::from_value(original.clone()).unwrap_or_else(|e| panic!("parse {src}: {e}"));
        let again = roundtrip(&parsed);
        assert_eq!(norm(again), norm(original), "re-serialized JSON differs from the Rex example");
        parsed
    }

    fn b(n: u128) -> BlockId {
        BlockId::from_uuid(n)
    }

    // --- golden: Rex describe examples (rex-api/*.txt) ---------------------

    const VIEW_EXAMPLE: &str = r#"{
      "revision": 7,
      "session_id": "session:<uuid>",
      "label": "work",
      "active_window_id": "window:<uuid>",
      "windows": [{
        "window_id": "window:<uuid>",
        "label": "editor",
        "focused_block_id": "block:01234567-89ab-cdef-0123-456789abcde1",
        "layers": [{
          "layer_id": "layer:<uuid>",
          "kind": "tiled",
          "bounds": [0, 0, 1, 1],
          "layout": {
            "rect": [0, 0, 1, 1],
            "split": {
              "split_id": "split:<uuid>",
              "direction": "horizontal",
              "ratio": 0.5,
              "before": {"rect": [0, 0, 0.5, 1], "block_id": "block:01234567-89ab-cdef-0123-456789abcde1"},
              "after": {"rect": [0.5, 0, 0.5, 1], "block_id": "block:01234567-89ab-cdef-0123-456789abcde2"}
            }
          },
          "blocks": [
            {"block_id": "block:01234567-89ab-cdef-0123-456789abcde1", "label": "shell",
             "creator_name": "com.superlogical.terminal", "flavor": "com.superlogical.terminal.shell",
             "host_id": "0e9d6c1f-4a3b-4a52-9c85-2f6d3f6f2f10", "owner": "client:<uuid>"},
            {"block_id": "block:01234567-89ab-cdef-0123-456789abcde2", "label": "logs",
             "creator_name": "com.superlogical.terminal", "flavor": "com.superlogical.terminal.shell",
             "host_id": "0e9d6c1f-4a3b-4a52-9c85-2f6d3f6f2f10", "owner": "client:<uuid>"}
          ]
        }]
      }]
    }"#;

    #[test]
    fn golden_session_view() {
        let v: SessionView = golden(VIEW_EXAMPLE);
        assert_eq!(v.revision, 7);
        let layer = &v.windows[0].layers[0];
        assert_eq!(layer.kind, LayerKind::Tiled);
        let split = layer.layout.as_ref().unwrap().split.as_ref().unwrap();
        assert_eq!(split.direction, SplitDirection::Horizontal);
        assert_eq!(layer.blocks.len(), 2);
        assert_eq!(layer.blocks[1].label, "logs");
        golden::<SessionRequest>(r#"{"session_id": "session:<uuid>"}"#);
    }

    #[test]
    fn golden_session_attach() {
        let r: SessionAttachResponse = golden(
            r#"{"client_id": "client:<uuid>", "view": {"revision": 3, "session_id": "session:<uuid>", "label": "work",
              "active_window_id": "window:<uuid>", "windows": [{"window_id": "window:<uuid>", "label": "editor",
              "focused_block_id": "block:<uuid>", "layers": [{"layer_id": "layer:<uuid>", "kind": "tiled",
              "bounds": [0, 0, 1, 1], "layout": {"rect": [0, 0, 1, 1], "block_id": "block:<uuid>"},
              "blocks": [{"block_id": "block:<uuid>", "label": "shell", "creator_name": "com.superlogical.terminal",
              "flavor": "com.superlogical.terminal.shell", "host_id": "0e9d6c1f-4a3b-4a52-9c85-2f6d3f6f2f10"}]}]}]}}"#,
        );
        assert_eq!(r.view.windows[0].layers[0].blocks[0].owner, None);
    }

    #[test]
    fn golden_attach_all_and_list() {
        golden::<AttachAllRequest>(r#"{"event_scope": "session"}"#);
        let l: SessionListResponse = golden(r#"{"sessions": [{"session_id": "session:<uuid>", "label": "work"}]}"#);
        assert_eq!(l.sessions[0].label, "work");
        assert!(serde_json::from_str::<AttachAllRequest>(r#"{"event_scope": "blocks"}"#).is_err());
        let null_list: SessionListResponse = serde_json::from_str(r#"{"sessions": null}"#).unwrap();
        assert!(null_list.sessions.is_empty());
    }

    #[test]
    fn golden_session_bootstrap() {
        golden::<BootstrapRequest>(r#"{"event_scope": "session", "preferred_session_id": "session:<uuid>"}"#);
        let r: BootstrapResponse = golden(
            r#"{"client_id": "client:<uuid>",
              "server_status": {"pid": 4242, "instance_id": "7d7e9aca-9a92-41b1-b849-418e76d8f84b",
                "host_id": "0e9d6c1f-4a3b-4a52-9c85-2f6d3f6f2f10", "started_at": "2026-10-17T09:00:00Z",
                "exit_empty": false, "session_count": 1,
                "config": {"generation": 1, "hash": "a3f1c0de5b7e2a94c6d8f0e1b2a3c4d5e6f708192a3b4c5d6e7f8091a2b3c4d5"}},
              "attach_all": {"sessions": [{"session_id": "session:<uuid>", "label": "work"}]},
              "selected_session": {"session": {"session_id": "session:<uuid>", "label": "work"},
                "view": {"revision": 3, "session_id": "session:<uuid>", "label": "work", "active_window_id": "window:<uuid>",
                  "windows": [{"window_id": "window:<uuid>", "label": "editor", "focused_block_id": "block:<uuid>",
                    "layers": [{"layer_id": "layer:<uuid>", "kind": "tiled", "bounds": [0, 0, 1, 1],
                      "layout": {"rect": [0, 0, 1, 1], "block_id": "block:<uuid>"},
                      "blocks": [{"block_id": "block:<uuid>", "label": "shell", "creator_name": "com.superlogical.terminal",
                        "flavor": "com.superlogical.terminal.shell", "host_id": "0e9d6c1f-4a3b-4a52-9c85-2f6d3f6f2f10"}]}]}]}}}"#,
        );
        assert!(r.selected_session.is_some());
        assert!(r.attached_sessions.is_none());
        // An explicit empty list attaches none, which differs from leaving it out.
        let none: BootstrapRequest = serde_json::from_str(r#"{"event_scope": "all", "attach_session_ids": []}"#).unwrap();
        assert_eq!(none.attach_session_ids, Some(vec![]));
        roundtrip(&none);
        roundtrip(&BootstrapRequest {
            event_scope: EventScope::All,
            attach_session_ids: None,
            data_tickets: vec![DataTicketRequest {
                creator_name: TERMINAL_CREATOR.into(),
                data_ref_id: DATA_REF_TERMINAL.into(),
                subprotocol: Some(SUBPROTOCOL_TERMINAL_WS.into()),
            }],
            preferred_session_id: None,
        });
        roundtrip(&DataTicket {
            session_id: "session:<uuid>".into(),
            block_id: "block:<uuid>".into(),
            data_ref_id: "terminal".into(),
            ticket: "AAECAwQFBgcICQoLDA0ODw".into(),
            expires_in_ms: DATA_TICKET_TTL_MS,
            subprotocol: None,
        });
    }

    #[test]
    fn golden_session_create() {
        let req: SessionCreateRequest = golden(
            r#"{"label": "work", "initial_windows": [{"window_label": "editor",
              "layout": {"block": {"flavor": "com.superlogical.terminal.shell"}}}]}"#,
        );
        assert_eq!(req.initial_windows[0].layout.blocks()[0].flavor, "com.superlogical.terminal.shell");
        golden::<SessionCreateResponse>(
            r#"{"session_id": "session:<uuid>", "initial_windows": [{"window_id": "window:<uuid>", "block_ids": ["block:<uuid>"], "revision": 1}]}"#,
        );
        let empty: SessionCreateRequest = golden("{}");
        assert_eq!(empty, SessionCreateRequest::default());
        assert!(serde_json::from_str::<SessionCreateRequest>(r#"{"labels": "x"}"#).is_err());
    }

    #[test]
    fn golden_destroy_detach_move_label() {
        golden::<SessionDestroyRequest>(r#"{"session_id": "session:<uuid>"}"#);
        golden::<Empty>("{}");
        golden::<SessionMoveRequest>(
            r#"{"session_id": "session:01234567-89ab-cdef-0123-456789abcde1", "before_session_id": "session:01234567-89ab-cdef-0123-456789abcde2"}"#,
        );
        golden::<SessionSetLabelRequest>(r#"{"session_id": "session:<uuid>", "label": "work"}"#);
        golden::<RevisionResponse>(r#"{"revision": 42}"#);
    }

    #[test]
    fn golden_new_window() {
        let req: NewWindowRequest = golden(
            r#"{"session_id": "session:<uuid>", "window_label": "server", "layout": {"split": {"direction": "horizontal",
              "before": {"block": {"flavor": "com.superlogical.terminal.shell", "label": "shell"}},
              "after": {"block": {"flavor": "com.superlogical.terminal.shell", "label": "logs"}}}}}"#,
        );
        let layout = req.layout.unwrap();
        layout.validate().unwrap();
        let labels: Vec<_> = layout.blocks().iter().map(|b| b.label.clone().unwrap()).collect();
        assert_eq!(labels, ["shell", "logs"]);
        golden::<NewWindowResponse>(
            r#"{"window_id": "window:<uuid>", "block_ids": ["block:01234567-89ab-cdef-0123-456789abcde1", "block:01234567-89ab-cdef-0123-456789abcde2"], "revision": 42}"#,
        );
    }

    #[test]
    fn golden_window_methods() {
        golden::<CloseWindowRequest>(r#"{"session_id": "session:<uuid>", "window_id": "window:<uuid>"}"#);
        golden::<FocusWindowRequest>(r#"{"session_id": "session:<uuid>", "window_id": "window:<uuid>"}"#);
        golden::<WrapRequest>(r#"{"session_id": "session:<uuid>", "wrap": true}"#);
        golden::<MoveWindowRequest>(
            r#"{"session_id": "session:<uuid>", "window_id": "window:01234567-89ab-cdef-0123-456789abcde1", "before_window_id": "window:01234567-89ab-cdef-0123-456789abcde2"}"#,
        );
        golden::<SetWindowLabelRequest>(r#"{"session_id": "session:<uuid>", "window_id": "window:<uuid>", "label": "editor"}"#);
        golden::<TransferWindowRequest>(
            r#"{"session_id": "session:01234567-89ab-cdef-0123-456789abcde1", "window_id": "window:01234567-89ab-cdef-0123-456789abcde3", "to_session_id": "session:01234567-89ab-cdef-0123-456789abcde2"}"#,
        );
        golden::<TransferWindowResponse>(r#"{"revision": 42, "to_revision": 7}"#);
    }

    #[test]
    fn golden_new_split() {
        let req: NewSplitRequest = golden(
            r#"{"session_id": "session:<uuid>", "anchor_id": "block:01234567-89ab-cdef-0123-456789abcde1",
              "direction": "horizontal", "side": "after",
              "layout": {"block": {"flavor": "com.superlogical.terminal.shell", "label": "logs"}}, "focus": true}"#,
        );
        assert_eq!(req.anchor_id.unwrap().kind(), Some(IdKind::Block));
        assert_eq!(req.side, Side::After);
        golden::<NewSplitResponse>(
            r#"{"anchor_id": "block:01234567-89ab-cdef-0123-456789abcde1", "block_ids": ["block:01234567-89ab-cdef-0123-456789abcde2"], "split_ids": ["split:<uuid>"], "revision": 42}"#,
        );
    }

    #[test]
    fn golden_blocks() {
        golden::<NewBlockRequest>(r#"{"session_id": "session:<uuid>", "flavor": "com.superlogical.terminal.shell", "label": "logs"}"#);
        golden::<NewBlockResponse>(r#"{"block_id": "block:<uuid>", "revision": 7}"#);
        golden::<BlockRequest>(r#"{"session_id": "session:<uuid>", "block_id": "block:<uuid>"}"#);
        let list: ListBlocksResponse = golden(
            r#"{"blocks": [
              {"block_id": "block:01234567-89ab-cdef-0123-456789abcde1", "label": "shell", "creator_name": "com.superlogical.terminal",
               "flavor": "com.superlogical.terminal.shell", "host_id": "0e9d6c1f-4a3b-4a52-9c85-2f6d3f6f2f10",
               "placement": "placed", "window_id": "window:<uuid>", "owner": "client:<uuid>"},
              {"block_id": "block:01234567-89ab-cdef-0123-456789abcde2", "label": "logs", "creator_name": "com.superlogical.terminal",
               "flavor": "com.superlogical.terminal.shell", "host_id": "0e9d6c1f-4a3b-4a52-9c85-2f6d3f6f2f10", "placement": "detached"}]}"#,
        );
        assert_eq!(list.blocks[1].placement, Placement::Detached);
        let odd: BlockListing = serde_json::from_str(r#"{"block_id": "block:x", "label": "", "placement": "parked"}"#).unwrap();
        assert_eq!(odd.placement, Placement::Detached);
        let d: DescribeBlockResponse = golden(
            r#"{"block": {"block_id": "block:<uuid>", "label": "shell", "creator_name": "com.superlogical.terminal",
              "flavor": "com.superlogical.terminal.shell", "host_id": "0e9d6c1f-4a3b-4a52-9c85-2f6d3f6f2f10",
              "placement": "placed", "window_id": "window:<uuid>", "owner": "client:<uuid>"},
              "api": {"methods": {"title": {"description": "Get the terminal's title and the process that set it.",
                "input_schema": {"type": "object"}, "output_schema": {"type": "object", "properties": {"title": {"type": "string"}}}}},
                "events": {"bell": {"type": "object"}}}}"#,
        );
        assert!(d.api.unwrap().methods.contains_key("title"));
        golden::<MoveBlockRequest>(
            r#"{"session_id": "session:<uuid>", "block_id": "block:01234567-89ab-cdef-0123-456789abcde1", "anchor_block_id": "block:01234567-89ab-cdef-0123-456789abcde2", "direction": "vertical"}"#,
        );
        golden::<MoveBlockResponse>(
            r#"{"created_split_id": "split:01234567-89ab-cdef-0123-456789abcde1", "removed_split_id": "split:01234567-89ab-cdef-0123-456789abcde2", "revision": 42}"#,
        );
        golden::<SwapBlocksRequest>(
            r#"{"session_id": "session:<uuid>", "block_id": "block:01234567-89ab-cdef-0123-456789abcde1", "other_block_id": "block:01234567-89ab-cdef-0123-456789abcde2"}"#,
        );
        golden::<ResizePaneRequest>(
            r#"{"session_id": "session:<uuid>", "direction": "horizontal", "before_block_id": "block:01234567-89ab-cdef-0123-456789abcde1", "after_block_id": "block:01234567-89ab-cdef-0123-456789abcde2", "ratio": 0.65}"#,
        );
        golden::<ZoomBlockRequest>(r#"{"session_id": "session:<uuid>", "block_id": "block:<uuid>", "zoom": true}"#);
        golden::<ZoomBlockResponse>(r#"{"block_id": "block:<uuid>", "zoomed": true, "revision": 42}"#);
        golden::<SetBlockLabelRequest>(r#"{"session_id": "session:<uuid>", "block_id": "block:<uuid>", "label": "shell"}"#);
    }

    #[test]
    fn golden_ownership() {
        let r: OwnBlockRequest = golden(r#"{"session_id": "session:<uuid>", "block_ids": ["block:<uuid>"], "mode": "request"}"#);
        assert_eq!(r.mode, Some(OwnMode::Request));
        golden::<DisownBlockRequest>(r#"{"session_id": "session:<uuid>", "block_ids": ["block:<uuid>"]}"#);
        golden::<BlockOwnersResponse>(r#"{"blocks": [{"block_id": "block:<uuid>", "owner": "client:<uuid>"}]}"#);
        assert!(serde_json::from_str::<OwnBlockRequest>(r#"{"session_id": "s", "mode": "steal"}"#).is_err());
    }

    #[test]
    fn golden_layers() {
        let r: NewLayerRequest = golden(
            r#"{"session_id": "session:<uuid>", "bounds": [0.1, 0.1, 0.8, 0.6],
              "layout": {"block": {"flavor": "com.superlogical.terminal.shell", "label": "shell"}}, "focus": true}"#,
        );
        assert_eq!(r.bounds.validate().unwrap(), [0.1, 0.1, 0.8, 0.6]);
        golden::<NewLayerResponse>(r#"{"layer_id": "layer:<uuid>", "block_ids": ["block:<uuid>"], "revision": 42}"#);
        golden::<FloatBlockRequest>(r#"{"session_id": "session:<uuid>", "block_id": "block:<uuid>", "bounds": [0.1, 0.1, 0.6, 0.5]}"#);
        golden::<LayerResponse>(r#"{"layer_id": "layer:<uuid>", "revision": 42}"#);
        golden::<LayerRequest>(r#"{"session_id": "session:<uuid>", "layer_id": "layer:<uuid>"}"#);
        golden::<RestackLayerRequest>(r#"{"session_id": "session:<uuid>", "layer_id": "layer:<uuid>"}"#);
        golden::<ResizeLayerRequest>(r#"{"session_id": "session:<uuid>", "layer_id": "layer:<uuid>", "bounds": [0.2, 0.15, 0.5, 0.6]}"#);
        golden::<SetLayerStateRequest>(r#"{"session_id": "session:<uuid>", "layer_id": "layer:<uuid>", "state": "minimized"}"#);
        // The object form that earlier clients send.
        let obj: ResizeLayerRequest =
            serde_json::from_str(r#"{"session_id": "s", "layer_id": "l", "bounds": {"x": 0.2, "y": 0.1, "w": 0.5, "h": 0.5}}"#).unwrap();
        assert_eq!(obj.bounds.rect(), [0.2, 0.1, 0.5, 0.5]);
        roundtrip(&obj);
        assert!(BoundsInput::Array([0.6, 0.0, 0.5, 0.5]).validate().is_err());
        assert!(BoundsInput::Array([0.0, 0.0, 0.0, 0.5]).validate().is_err());
        assert!(serde_json::from_str::<SetLayerStateRequest>(r#"{"session_id": "s", "layer_id": "l", "state": "hidden"}"#).is_err());
    }

    #[test]
    fn golden_focus() {
        golden::<FocusDirectionRequest>(r#"{"session_id": "session:<uuid>", "direction": "right", "wrap": true}"#);
        golden::<BlockRequest>(r#"{"session_id": "session:<uuid>", "block_id": "block:<uuid>"}"#);
        roundtrip(&FocusHistoryReverseRequest { cursor: Some(3), not_window_id: Some("window:<uuid>".into()), ..Default::default() });
        roundtrip(&FocusHistoryReverseResponse {
            reversed: true,
            block_id: Some("block:<uuid>".into()),
            cursor: Some(2),
            session_id: Some("session:<uuid>".into()),
            window_id: Some("window:<uuid>".into()),
        });
        let none: FocusHistoryReverseResponse = golden(r#"{"reversed": false}"#);
        assert!(!none.reversed);
    }

    #[test]
    fn golden_block_close_event_method() {
        golden::<BlockCloseRequest>(r#"{"session_id": "session:<uuid>", "block_id": "block:<uuid>"}"#);
        golden::<BlockCloseResponse>(r#"{"block_id": "block:<uuid>", "revision": 42}"#);
        let ev: BlockEventRequest = golden(
            r#"{"session_id": "session:<uuid>", "block_id": "block:<uuid>", "event": {"type": "paste", "payload": {"text": "echo hello\n"}}}"#,
        );
        assert_eq!(ev.event, InputEvent::paste("echo hello\n"));
        roundtrip(&InputEvent::focus(false));
        golden::<BlockMethodRequest>(
            r#"{"session_id": "session:<uuid>", "block_id": "block:<uuid>", "method": "write", "args": {"data": "echo hello\n"}}"#,
        );
        roundtrip(&NamedBlockMethodRequest {
            session_id: "s".into(),
            block_id: "b".into(),
            args: Some(json!({"data": "ls\n"})),
            client_seq: None,
        });
        // Kore's write dedup: client_seq beside args, so args stays Rex's {data}.
        let w: NamedBlockMethodRequest = golden(
            r#"{"session_id": "session:<uuid>", "block_id": "block:<uuid>", "args": {"data": "ls\n"}, "client_seq": 7}"#,
        );
        assert_eq!(w.client_seq, Some(7));
        let args: TerminalWriteArgs = serde_json::from_value(w.args.unwrap()).unwrap();
        assert_eq!(args.data, "ls\n");
        assert!(serde_json::from_value::<TerminalWriteArgs>(json!({"data": "x", "client_seq": 7})).is_err(), "not inside args");
        let m: BlockMethodRequest = golden(
            r#"{"session_id": "session:<uuid>", "block_id": "block:<uuid>", "method": "write", "args": {"data": "x"}, "client_seq": 8}"#,
        );
        assert_eq!((m.method.as_str(), m.client_seq), (DEDUP_BLOCK_METHOD, Some(8)));
        golden::<TerminalWriteResult>(r#"{"bytes_written": 3}"#);
        golden::<DataConnectRequest>(
            r#"{"session_id": "session:<uuid>", "block_id": "block:<uuid>", "data_ref_id": "terminal", "subprotocol": "rex.data.terminal.v1"}"#,
        );
        golden::<DataConnectResponse>(r#"{"ticket": "AAECAwQFBgcICQoLDA0ODw", "expires_in_ms": 60000}"#);
    }

    #[test]
    fn terminal_results_and_their_events_share_one_shape() {
        let size: TerminalSizeResult = golden(
            r#"{"columns": 120, "rows": 40, "cell_width_px": 9, "cell_height_px": 18, "owner": null,
              "desired": [{"client_id": "client:<uuid>", "columns": 100, "rows": 30, "updated_at": "2026-10-03T12:00:00Z"},
                          {"client_id": null, "columns": 80, "rows": 24, "updated_at": "2026-10-03T12:00:01Z"}]}"#,
        );
        assert_eq!(size.owner, None);
        let json = serde_json::to_value(&size).unwrap();
        assert!(json["owner"].is_null() && json.get("owner").is_some(), "owner is required, null when unowned");
        assert!(serde_json::from_value::<TerminalSizeResult>(json!({"columns": 1, "rows": 1, "cell_width_px": 1, "cell_height_px": 1, "owner": null})).is_err(), "desired is required");
        let p: TerminalProcessResult = golden(
            r#"{"foreground": {"pid": 4242, "user_id": 501, "name": "vim", "cwd": "/tmp"}, "home": "/Users/a", "last_exit": null}"#,
        );
        assert_eq!(p.foreground.unwrap().user_id, 501);
        assert!(serde_json::from_value::<ProcessInfo>(json!({"pid": 1, "name": "sh"})).is_err(), "user_id is required");
        let exited: TerminalProcessResult = golden(r#"{"last_exit": {"exit_code": 1, "error": "exec failed"}}"#);
        assert_eq!(exited.last_exit.unwrap().exit_code, 1);
        golden::<ProcessChangedPayload>(r#"{"generation": 3, "foreground": {"pid": 7, "user_id": 0, "name": "top"}}"#);
        let ports: TerminalPortsResult = golden(
            r#"{"status": "ok", "ports": [{"port": 8080, "address": "127.0.0.1", "protocol": "tcp", "first_seen_at": "2026-10-03T12:00:00Z", "pid": 7}],
              "processes": [{"pid": 7, "user_id": 501, "name": "node"}]}"#,
        );
        assert_eq!(ports.ports[0].port, 8080);
        assert!(serde_json::from_value::<TerminalPortsResult>(json!({"status": "ok", "ports": []})).is_err(), "processes is required");
        golden::<TerminalPwdResult>(r#"{"pwd": "/tmp", "owner": {"pid": 7, "name": "zsh"}}"#);
        golden::<TerminalTitleResult>(r#"{"title": "vim"}"#);
        golden::<TerminalWakeResult>(r#"{"woken": true}"#);
        golden::<TerminalSetEphemeralArgs>(r#"{"ephemeral": false}"#);
        let v: ServerVersion = golden(
            r#"{"rex_version": "1.2.0-snapshot.214", "platform": "darwin_arm64", "commit": "9a754d1234567890",
              "built_at": "2026-06-06T13:00:25Z", "dirty": false}"#,
        );
        assert_eq!(v.api_revision, None, "a missing api_revision means 0");
        let who: ServerWhoami = golden(
            r#"{"principal": {"kind": "peer", "transport": "unix", "display": "uid 501", "uid": 501, "gid": 20, "pid": 4242}, "account": "alice"}"#,
        );
        assert_eq!(who.principal.uid, Some(501));
        golden::<ServerStopRequest>(r#"{"if_idle": true}"#);
    }

    #[test]
    fn golden_block_creator_list() {
        let r: BlockCreatorListResponse = golden(
            r#"{"creators": [{"name": "com.superlogical.terminal", "title": "Terminal",
              "description": "A terminal that runs a shell or any other command-line program.",
              "flavors": [{"name": "shell", "flavor": "com.superlogical.terminal.shell", "title": "Shell",
                "description": "A terminal that runs the user's shell, or a command you choose.",
                "options_schema": {"type": "object", "properties": {"cwd": {"type": "string"}}}}],
              "api": {"methods": {
                "reset": {"description": "Reset the terminal.", "input_schema": {"type": "object"}, "output_schema": {"type": "object"},
                  "actions": [{"name": "reset", "title": "Reset Terminal", "category": "Pane"}]},
                "title": {"description": "Get the terminal's title.", "input_schema": {"type": "object"},
                  "output_schema": {"type": "object", "properties": {"title": {"type": "string"}}}}},
                "events": {"bell": {"type": "object"}}}}]}"#,
        );
        assert_eq!(r.creators[0].api.methods["reset"].actions[0].title, "Reset Terminal");
    }

    const PRINCIPAL: &str = r#"{"kind": "peer", "transport": "unix", "display": "uid 501", "uid": 501, "gid": 20}"#;
    const INFO: &str = r#"{"kind": "app", "platform": "macos", "name": "Rex.app", "version": "1.6.0", "label": "studio"}"#;

    #[test]
    fn golden_clients() {
        let lc: ListClientsResponse = golden(&format!(
            r#"{{"clients": [{{"client_id": "client:<uuid>", "principal": {PRINCIPAL}, "info": {INFO},
              "connected_at": "2026-09-27T09:30:00Z", "connection_state": "connected"}}]}}"#
        ));
        assert_eq!(lc.clients[0].info.as_ref().unwrap().kind, Some(ClientKind::App));
        golden::<ClientListRequest>(r#"{"kinds": ["app"]}"#);
        golden::<ListClientsResponse>(&format!(
            r#"{{"clients": [{{"client_id": "client:<uuid>", "info": {INFO}, "principal": {PRINCIPAL},
              "connected_at": "2026-09-27T09:30:00Z", "connection_state": "connected", "session_ids": ["session:<uuid>"]}}]}}"#
        ));
        golden::<ClientInspectRequest>(r#"{"client_id": "client:<uuid>"}"#);
        let ins: ClientInspectResponse = golden(&format!(
            r#"{{"client": {{"client_id": "client:<uuid>", "info": {INFO}, "principal": {PRINCIPAL},
              "connected_at": "2026-09-27T09:30:00Z", "connection_state": "connected", "session_ids": ["session:<uuid>"]}},
              "actions": [{{"name": "pane.split", "kind": "client", "title": "Split Pane"}}]}}"#
        ));
        assert_eq!(ins.actions[0].name, "pane.split");
        golden::<ClientSetLabelRequest>(r#"{"label": "studio"}"#);
        golden::<UndoCloseResponse>("{}");
        golden::<ClientPerformRequest>(
            r#"{"client_id": "client:<uuid>", "action": "pane.split", "args": {"direction": "right"}, "origin": "cli"}"#,
        );
        golden::<ClientPerformResponse>(r#"{"performed_by": "client:<uuid>"}"#);
        let reply: ClientReplyRequest = golden(r#"{"call_id": "1", "result": {"revision": 7}}"#);
        assert!(reply.error.is_none());
        let null_reply: ClientReplyRequest = serde_json::from_str(r#"{"call_id": "2", "result": null}"#).unwrap();
        assert_eq!(null_reply.result, Some(Value::Null));
        roundtrip(&ClientReplyRequest {
            call_id: "3".into(),
            result: None,
            error: Some(ReplyError { code: "refused".into(), message: "no".into() }),
        });
        let unknown: ClientInfo = serde_json::from_str(
            r#"{"client_id": "c", "principal": {"kind": "x", "transport": "y", "display": "z"}, "connected_at": "t",
               "connection_state": "reconnecting", "info": {"kind": "robot", "platform": "plan9"}}"#,
        )
        .unwrap();
        assert_eq!(unknown.connection_state, Some(ConnectionState::Connected));
        assert_eq!(unknown.info.unwrap().platform, Some(Platform::Other));
    }

    #[test]
    fn golden_targets() {
        let req: TargetResolveRequest = golden(r#"{"kinds": ["block"], "queries": ["shell", "build"], "scope": {"session": "work"}}"#);
        assert_eq!(req.kinds, [TargetKind::Block]);
        let r: TargetResolveResponse = golden(
            r#"{"results": [
              {"query": "shell", "status": "resolved", "target": {"kind": "block", "session_id": "session:<uuid>",
                "window_id": "window:<uuid>", "block_id": "block:<uuid>", "label": "shell", "where": "window 1"}},
              {"query": "build", "status": "not_found"}]}"#,
        );
        assert_eq!(r.results[0].target.as_ref().unwrap().location.as_deref(), Some("window 1"));
        assert_eq!(r.results[1].status, ResolveStatus::NotFound);
        golden::<TargetCompleteRequest>(r#"{"kinds": ["block", "window"], "prefix": "s", "context": {"block_id": "block:<uuid>"}}"#);
        let c: TargetCompleteResponse = golden(
            r#"{"completions": [
              {"value": "shell", "form": "label", "target": {"kind": "block", "session_id": "session:<uuid>",
                "window_id": "window:01234567-89ab-cdef-0123-456789abcde1", "block_id": "block:<uuid>", "label": "shell", "where": "window 1"}},
              {"value": "server", "form": "label", "target": {"kind": "window", "session_id": "session:<uuid>",
                "window_id": "window:01234567-89ab-cdef-0123-456789abcde2", "label": "server", "ordinal": 2}}]}"#,
        );
        assert_eq!(c.completions[1].target.ordinal, Some(2));
        let amb: ResolveResult = serde_json::from_str(r#"{"query": "x", "status": "fuzzy", "candidates": null}"#).unwrap();
        assert_eq!(amb.status, ResolveStatus::NotFound);
        roundtrip(&ResolveResult {
            query: "2".into(),
            status: ResolveStatus::Ambiguous,
            target: None,
            candidates: vec![TargetRef {
                kind: TargetKind::Window,
                label: "2".into(),
                session_id: Some("session:a".into()),
                window_id: Some("window:a".into()),
                block_id: None,
                client_id: None,
                ordinal: Some(1),
                location: Some("in work".into()),
            }],
            reason: Some("several windows match".into()),
        });
    }

    #[test]
    fn golden_server_and_hosts() {
        let s: ServerStatus = golden(
            r#"{"pid": 1234, "instance_id": "7d7e9aca-9a92-41b1-b849-418e76d8f84b", "host_id": "0e9d6c1f-4a3b-4a52-9c85-2f6d3f6f2f10",
              "started_at": "2026-08-13T12:00:00Z", "exit_empty": false, "session_count": 2,
              "tailscale": {"state": "running", "dns_name": "rex.tail1234.ts.net", "allow_tailnet_members": false},
              "config": {"generation": 1, "hash": ""},
              "listeners": [{"endpoint": "unix:///run/rex.sock", "transport": "unix", "primary": true, "admission": "peer_credentials"}]}"#,
        );
        assert_eq!(s.listeners[0].primary, Some(true));
        let h: HostsListResponse = golden(
            r#"{"hosts": [
              {"id": "host:0199abcd-1234-7abc-8def-0123456789ab", "label": "studio", "endpoints": ["studio.tail1234.ts.net", "studio.lan:7297"],
               "host_id": "0e9d6c1f-4a3b-4a52-9c85-2f6d3f6f2f10", "added_from": "laptop", "updated_at": "2026-10-03T12:00:00Z"},
              {"id": "host:6f1c1d4e-2b7a-5c39-8e0f-3a9b7c5d1e2f", "label": "attic", "endpoints": ["attic.example-tailnet.ts.net"], "source": "init.lua:4"}],
              "hash": "9f2c4e1a0b3d5f7e9a1c3e5f7b9d1f3a5c7e9b1d3f5a7c9e1b3d5f7a9c1e3f5b",
              "diagnostics": [{"severity": "warning", "source": "init.lua:9", "message": "label already used"}]}"#,
        );
        assert!(h.hosts[0].id.as_ref().unwrap().is_well_formed());

        let put: HostsPutRequest = golden(
            r#"{"host": {"id": "host:0199abcd-1234-7abc-8def-0123456789ab", "label": "studio",
              "endpoints": ["studio.tail1234.ts.net"], "added_from": "laptop"}}"#,
        );
        let _: HostsPutResponse = golden(
            r#"{"host": {"id": "host:0199abcd-1234-7abc-8def-0123456789ab", "label": "studio",
              "endpoints": ["studio.tail1234.ts.net"], "added_from": "laptop", "updated_at": "2026-10-03T12:00:00Z"},
              "hash": "9f2c4e1a0b3d5f7e9a1c3e5f7b9d1f3a5c7e9b1d3f5a7c9e1b3d5f7a9c1e3f5b"}"#,
        );
        let _: HostsRemoveRequest = golden(r#"{"id": "host:0199abcd-1234-7abc-8def-0123456789ab"}"#);
        let _: HostsRemoveResponse =
            golden(r#"{"removed": true, "hash": "4b8d0f2a6c8e0a2c4e6a8c0e2a4c6e8a0c2e4a6c8e0a2c4e6a8c0e2a4c6e8a0c"}"#);
        assert_eq!(serde_json::from_str::<HostsRemoveRequest>("{}").unwrap().id, None, "no id removes nothing");

        // A field another device added survives a list -> edit -> put round trip.
        let mut listed: HostEntry = golden(
            r#"{"id": "host:0199abcd-1234-7abc-8def-0123456789ab", "label": "studio", "endpoints": ["studio.lan:7297"],
              "color": "teal", "pinned": {"order": 3}, "updated_at": "2026-10-03T12:00:00Z"}"#,
        );
        assert_eq!(listed.extra["color"], "teal");
        listed.label = "studio-2".into();
        let sent = serde_json::to_value(HostsPutRequest { host: listed }).unwrap();
        assert_eq!(sent["host"]["pinned"]["order"], 3);
        // The server strips what it owns; reachability never enters the stored host.
        let mut claimed = put.host.clone();
        (claimed.online, claimed.node_id, claimed.source) = (Some(true), Some("n-x".into()), Some("init.lua:1".into()));
        assert_eq!(claimed.as_stored(), put.host.as_stored());
        assert_eq!(put.host.as_stored().added_from.as_deref(), Some("laptop"));
    }

    // --- golden: live event frame (rex-cli-study/03 section 4.3) ------------

    #[test]
    fn golden_live_block_event_frame() {
        let ev: Event = golden(
            r#"{"type":"session_event","payload":{"session_id":"session:01a282c8-f4f2-7da5-ba72-7d05a87efdc9",
              "event":{"type":"block_event","payload":{"block_id":"block:01a282c8-f4f3-71a5-97c8-95bb9ec0ad03",
              "creator_name":"com.superlogical.terminal","name":"process_changed",
              "payload":{"generation":1,"foreground":{"pid":3729125,"name":"bash","cwd":"/tmp/sandbox"}}}}}}"#,
        );
        let Event::SessionEvent(env) = &ev else { panic!("not a session event") };
        let SessionEvent::BlockEvent(be) = &env.event else { panic!("not a block event") };
        assert_eq!(be.name, "process_changed");
        assert!(SessionId::parse(env.session_id.as_str()).is_ok());
        assert!(BlockId::parse(be.block_id.as_str()).is_ok());
        let me = ClientId::from_uuid(1);
        let rx = |scope, joined| Receiver { client_id: &me, kind: Some(ClientKind::App), scope, joined, share: None };
        let none = BTreeSet::new();
        assert!(!ev.delivered_to(None, &rx(Some(EventScope::Session), &none)));
        assert!(ev.delivered_to(None, &rx(Some(EventScope::All), &none)));
        let joined: BTreeSet<SessionId> = [env.session_id.clone()].into();
        assert!(ev.delivered_to(None, &rx(None, &joined)));
    }

    // --- golden: measured Rex 1.0.1 frames ----------------------------------
    //
    // `rex events --json` lines from an isolated Rex 1.0.1 (API revision 31)
    // instance, one per event type the probe saw, with IDs, pids, and paths
    // redacted. Each line is the `payload` of a Kore `{"t":"event"}` frame:
    // `{type, payload}`, session events wrapped in `session_event`, and no
    // `seq` (the CLI prints the event, not the stream message carrying it).

    const MEASURED_SID: &str = "session:01a20000-0000-7000-8000-000000000001";
    const MEASURED_BID: &str = "block:01a20000-0000-7000-8000-000000000002";
    const MEASURED_WID: &str = "window:01a20000-0000-7000-8000-000000000003";
    const MEASURED_CID: &str = "client:01a20000-0000-7000-8000-000000000004";
    const MEASURED_PRINCIPAL: &str =
        r#"{"kind":"peer","transport":"unix","display":"uid 0","remote_addr":"@","uid":0,"gid":0,"pid":100}"#;

    fn measured_session_event(ty: &str, payload: &str) -> String {
        format!(r#"{{"type":"session_event","payload":{{"session_id":"{MEASURED_SID}","event":{{"type":"{ty}","payload":{payload}}}}}}}"#)
    }

    fn measured_block_event(name: &str, payload: &str) -> String {
        measured_session_event(
            "block_event",
            &format!(r#"{{"block_id":"{MEASURED_BID}","creator_name":"com.superlogical.terminal","name":"{name}","payload":{payload}}}"#),
        )
    }

    /// Parses a measured line and checks that Kore writes it back exactly.
    fn measured(line: &str) -> Event {
        let ev: Event = serde_json::from_str(line).unwrap_or_else(|e| panic!("{e}: {line}"));
        assert_ne!(ev, Event::Unknown, "{line}");
        let want: Value = serde_json::from_str(line).unwrap();
        assert_eq!(serde_json::to_value(&ev).unwrap(), want, "Kore writes the frame Rex sends");
        ev
    }

    fn measured_inner(line: &str) -> SessionEvent {
        let Event::SessionEvent(env) = measured(line) else { panic!("not a session event: {line}") };
        assert_eq!(env.session_id.as_str(), MEASURED_SID);
        assert_ne!(env.event, SessionEvent::Unknown, "{line}");
        env.event
    }

    #[test]
    fn measured_rex_event_frames_parse_and_write_back_exactly() {
        let (sid, bid, wid, cid, pr) = (MEASURED_SID, MEASURED_BID, MEASURED_WID, MEASURED_CID, MEASURED_PRINCIPAL);
        let top = [
            format!(r#"{{"type":"client_joined","payload":{{"client":{{"client_id":"{cid}","principal":{pr},"connected_at":"2026-12-19T00:00:01.000000001Z","connection_state":"connected"}}}}}}"#),
            format!(r#"{{"type":"client_left","payload":{{"client_id":"{cid}"}}}}"#),
            format!(r#"{{"type":"session_created","payload":{{"session":{{"session_id":"{sid}","label":"alpha"}}}}}}"#),
            format!(r#"{{"type":"session_destroyed","payload":{{"session_id":"{sid}"}}}}"#),
        ];
        for line in &top {
            measured(line);
        }
        let Event::SessionCreated(c) = measured(&top[2]) else { panic!() };
        assert_eq!(c.session.label, "alpha", "session_created nests the session");

        let session = [
            ("session_view_changed", r#"{"revision":2}"#.to_string()),
            ("session_label_changed", r#"{"label":"alpha-renamed"}"#.to_string()),
            ("window_created", format!(r#"{{"window_id":"{wid}","label":"win-two"}}"#)),
            ("window_label_changed", format!(r#"{{"window_id":"{wid}","label":"win-two-renamed"}}"#)),
            ("window_closed", format!(r#"{{"window_id":"{wid}"}}"#)),
            ("active_window_changed", format!(r#"{{"window_id":"{wid}"}}"#)),
            ("block_created", format!(r#"{{"block_id":"{bid}"}}"#)),
            ("block_closed", format!(r#"{{"block_id":"{bid}"}}"#)),
            ("block_owner_changed", format!(r#"{{"block_id":"{bid}","owner":"{cid}","reason":"create"}}"#)),
            ("block_owner_changed", format!(r#"{{"block_id":"{bid}","previous":"{cid}","reason":"disconnect"}}"#)),
            ("client_connected", format!(r#"{{"client_id":"{cid}","principal":{pr},"connected_at":"2026-12-19T00:00:02.000000002Z"}}"#)),
            ("client_disconnected", format!(r#"{{"client_id":"{cid}","principal":{pr}}}"#)),
        ];
        for (ty, payload) in &session {
            measured_inner(&measured_session_event(ty, payload));
        }
        let SessionEvent::BlockOwnerChanged(o) = measured_inner(&measured_session_event(session[9].0, &session[9].1)) else { panic!() };
        assert_eq!((o.owner, o.previous.as_ref().map(ClientId::as_str), o.reason.as_str()), (None, Some(cid), "disconnect"));

        let block = [
            ("bell", "{}".to_string()),
            ("child_exited", r#"{"exit_code":0}"#.to_string()),
            (
                "process_changed",
                r#"{"generation":2,"foreground":{"pid":100,"user_id":0,"user":"root","name":"bash","path":"/usr/bin/bash","invoked_path":"/bin/bash","argv0":"-bash","cwd":"/home/u"}}"#.to_string(),
            ),
            ("title_changed", r#"{"title":"ProbeTitle","owner":{"pid":100,"name":"bash"}}"#.to_string()),
            ("pwd_changed", r#"{"pwd":"file://host/tmp","owner":{"pid":100,"name":"bash"}}"#.to_string()),
            ("progress_report", r#"{"state":"set","progress":55}"#.to_string()),
            (
                "program_status_changed",
                r#"{"id":"p1","record":{"id":"p1","state":"working","progress":55,"app":"probe","effective_app":"probe","title":"Probe","updated_at":"2026-12-19T00:00:03.000000003Z","owner":{"pid":100,"name":"bash"}},"reason":"report"}"#.to_string(),
            ),
            ("program_status_removed", r#"{"ids":["p1"],"reason":"prompt"}"#.to_string()),
        ];
        for (name, payload) in &block {
            let SessionEvent::BlockEvent(be) = measured_inner(&measured_block_event(name, payload)) else { panic!() };
            assert_eq!(be.name, *name, "a block event's name is `name`, not `type`");
            let typed = be.terminal().unwrap_or_else(|| panic!("{name} is a supported terminal event")).unwrap();
            let want: Value = serde_json::from_str(payload).unwrap();
            assert_eq!(serde_json::to_value(&typed).unwrap()["payload"], want, "{name}: the typed payload writes back exactly");
        }
    }

    #[test]
    fn terminal_event_payloads_follow_rex_api_events() {
        // Rex 1.0.1's `block inspect --json` lists the terminal creator's
        // `api.events` schemas; these follow them where no frame was captured.
        let parse = |name: &str, payload: Value| {
            BlockEventPayload { block_id: b(1), creator_name: TERMINAL_CREATOR.into(), name: name.into(), payload }.terminal().unwrap()
        };
        let Ok(TerminalEvent::ProcessChanged(p)) = parse("process_changed", json!({"generation": 9, "foreground": null})) else { panic!() };
        assert_eq!((p.foreground, p.ancestors.len()), (None, 0), "foreground is null after the program exits");
        assert!(parse("process_changed", json!({"generation": 9})).is_err(), "foreground is required, even when null");
        let Ok(TerminalEvent::SizeChanged(s)) = parse(
            "size_changed",
            json!({"columns": 80, "rows": 24, "cell_width_px": 9, "cell_height_px": 18, "owner": null}),
        ) else {
            panic!()
        };
        assert_eq!(s.owner, None);
        assert!(parse("size_changed", json!({"columns": 80, "rows": 24, "cell_width_px": 9, "cell_height_px": 18})).is_err(), "owner is required");
        let v = serde_json::to_value(&s).unwrap();
        assert!(v.get("desired").is_none() && v["owner"].is_null(), "not the size method's result; owner is required");
        let Ok(TerminalEvent::ClipboardWritten(c)) = parse("clipboard_written", json!({"id": 3, "bytes": 2_000_000})) else { panic!() };
        assert_eq!((c.text, c.id, c.bytes), (None, Some(3), Some(2_000_000)), "`bytes`, not `total`; text left out when large");
        assert!(matches!(parse("desktop_notification", json!({"title": "", "body": "done"})), Ok(TerminalEvent::DesktopNotification(_))));
        assert!(parse("pwd_changed", json!({})).is_err(), "pwd_changed always carries pwd");
        // v2.0's TERM_EVENT program_status record has `message` and `seq`;
        // Rex's has `msg` and no `seq`, and Kore writes Rex's.
        let Ok(TerminalEvent::ProgramStatusChanged(ps)) = parse(
            "program_status_changed",
            json!({"id": "", "record": {"state": "blocked", "kind": "permission", "msg": "approve?", "updated_at": "t"}, "reason": "report"}),
        ) else {
            panic!()
        };
        let rec = serde_json::to_value(&ps.record).unwrap();
        assert_eq!(rec, json!({"state": "blocked", "kind": "permission", "msg": "approve?", "updated_at": "t"}));
        let rex_record_fields = ["id", "state", "kind", "progress", "app", "effective_app", "title", "msg", "updated_at", "owner"];
        let full = ProgramStatusRecord {
            id: Some("a/b".into()),
            state: "working".into(),
            kind: Some("question".into()),
            progress: Some(40),
            app: Some("cargo".into()),
            effective_app: Some("cargo".into()),
            title: Some("t".into()),
            msg: Some("m".into()),
            updated_at: "t".into(),
            owner: Some(ProgramOwner { pid: 1, name: "sh".into() }),
        };
        let keys: Vec<String> = serde_json::to_value(&full).unwrap().as_object().unwrap().keys().cloned().collect();
        assert!(keys.iter().all(|k| rex_record_fields.contains(&k.as_str())), "{keys:?}");
        let Ok(TerminalEvent::ProgramResumeChanged(pr)) = parse(
            "program_resume_changed",
            json!({"records": [{"id": "r1", "app": "claude", "trusted": true}], "reason": "report"}),
        ) else {
            panic!()
        };
        assert_eq!(pr.reason, "report");
        assert_eq!(pr.records.len(), 1);
        // Other creators, and names Kore doesn't send, aren't typed.
        let other = BlockEventPayload { block_id: b(1), creator_name: "x.y".into(), name: "bell".into(), payload: json!({}) };
        assert!(other.terminal().is_none());
        let unsent = BlockEventPayload { block_id: b(1), creator_name: TERMINAL_CREATOR.into(), name: "url_clicked".into(), payload: json!({}) };
        assert!(unsent.terminal().is_none());
        // Rex's terminal names are aliases of Kore's (open question 11).
        assert!(is_terminal_creator(REX_TERMINAL_CREATOR) && is_terminal_creator(TERMINAL_CREATOR));
        assert_eq!(canonical_terminal_name("com.superlogical.terminal.write"), "kore.terminal.write");
        assert_eq!(canonical_terminal_name("com.superlogical.terminal.shell"), TERMINAL_SHELL_FLAVOR);
        assert_eq!(canonical_terminal_name("com.superlogical.terminal"), TERMINAL_CREATOR);
        assert_eq!(canonical_terminal_name("com.superlogical.terminals"), "com.superlogical.terminals");
        assert_eq!(canonical_terminal_name("com.superlogical.fs.upload_begin"), "com.superlogical.fs.upload_begin");
    }

    #[test]
    fn share_links_get_read_only_streams_and_only_their_session() {
        // Round 3 finding 1: data.connect stays on the allowlist, but the
        // stream it opens for a share link is read-only.
        assert!(method("data.connect").unwrap().access.allows(CallerKind::Share));
        assert_eq!(DataAccess::for_caller(CallerKind::Share), DataAccess::ReadOnly);
        assert!(!DataAccess::for_caller(CallerKind::Share).allows_input());
        for c in [CallerKind::LocalSocket, CallerKind::Token, CallerKind::Relayed] {
            assert!(DataAccess::for_caller(c).allows_input(), "{c:?}");
        }
        assert!(!SHARE_TERMINAL_METHODS.contains(&"write") && !method("block.event").unwrap().access.allows(CallerKind::Share));

        // Finding 6: bootstrap with scope all is refused for a share link,
        // and so is any session but the shared one.
        let shared = SessionId::from_uuid(1);
        let req = |scope, ids: Option<Vec<SessionId>>, pref| BootstrapRequest {
            event_scope: scope,
            attach_session_ids: ids,
            data_tickets: vec![],
            preferred_session_id: pref,
        };
        assert_eq!(req(EventScope::All, None, None).check_share(&shared).unwrap_err().code, ErrorCode::Refused);
        assert!(req(EventScope::Session, Some(vec![shared.clone()]), None).check_share(&shared).is_ok());
        assert!(req(EventScope::Session, None, Some(shared.clone())).check_share(&shared).is_ok());
        assert!(req(EventScope::Session, Some(vec![SessionId::from_uuid(2)]), None).check_share(&shared).is_err());
        assert!(req(EventScope::Session, None, Some(SessionId::from_uuid(2))).check_share(&shared).is_err());

        // Even with a scope, a share connection gets only its session's
        // events, and nothing server-wide (agy's condition).
        let me = ClientId::from_uuid(7);
        let block = b(1);
        let joined: BTreeSet<SessionId> = [shared.clone()].into();
        let rx = |scope| Receiver {
            client_id: &me,
            kind: Some(ClientKind::App),
            scope,
            joined: &joined,
            share: Some(ShareScope { session_id: &shared, block_id: &block }),
        };
        let in_session = |sid: &SessionId, event| Event::SessionEvent(SessionEventEnvelope { session_id: sid.clone(), event });
        let block_event = |id: BlockId| {
            SessionEvent::BlockEvent(BlockEventPayload { block_id: id, creator_name: TERMINAL_CREATOR.into(), name: "title_changed".into(), payload: json!({"title": "x"}) })
        };
        for scope in [None, Some(EventScope::Session), Some(EventScope::All)] {
            let rx = rx(scope);
            let other = SessionId::from_uuid(2);
            assert!(!Event::SessionCreated(SessionCreatedPayload { session: SessionSummary { session_id: other.clone(), label: "private".into() } }).delivered_to(None, &rx));
            assert!(!in_session(&other, SessionEvent::SessionViewChanged(RevisionPayload { revision: 1 })).delivered_to(None, &rx));
            assert!(!Event::SessionDestroyed(SessionRef { session_id: other.clone() }).delivered_to(None, &rx));
            assert!(Event::SessionDestroyed(SessionRef { session_id: shared.clone() }).delivered_to(None, &rx));
            assert!(in_session(&shared, SessionEvent::SessionViewChanged(RevisionPayload { revision: 1 })).delivered_to(None, &rx));
            assert!(in_session(&shared, block_event(block.clone())).delivered_to(None, &rx));
            assert!(!in_session(&shared, block_event(b(2))).delivered_to(None, &rx), "another block's titles stay private");
            let connected = ClientConnectedPayload { client_id: ClientId::from_uuid(3), principal: client_info().principal, connected_at: "t".into() };
            assert!(!in_session(&shared, SessionEvent::ClientConnected(connected)).delivered_to(None, &rx), "no principals");
            assert!(!Event::ClientJoined(ClientPayload { client: client_info() }).delivered_to(None, &rx));
            assert!(!Event::HostsChanged(HostsChangedPayload { hash: "h".into() }).delivered_to(None, &rx));
            assert!(!Event::KeymapChanged(KeymapChangedPayload { generation: 1, hash: "h".into() }).delivered_to(None, &rx));
            let reach = HostReachabilityPayload { node_id: "n".into(), host_id: None, online: true, label: None };
            assert!(!Event::HostReachabilityChanged(reach).delivered_to(None, &rx));
            let prompt = Event::ClientPromptRequested(ClientPromptRequestedPayload { call_id: "1".into(), prompt: json!({}) });
            assert!(!prompt.delivered_to(Some(&me), &rx), "a share link answers no prompt");
        }
        // Not attached yet: nothing, even of the shared session.
        let none = BTreeSet::new();
        let unattached = Receiver { client_id: &me, kind: None, scope: None, joined: &none, share: Some(ShareScope { session_id: &shared, block_id: &block }) };
        assert!(!in_session(&shared, SessionEvent::SessionViewChanged(RevisionPayload { revision: 1 })).delivered_to(None, &unattached));
        // prompt_recipients skips share clients.
        let mut web = client_info();
        web.client_id = me.clone();
        web.connection_state = Some(ConnectionState::Connected);
        web.info.as_mut().unwrap().kind = Some(ClientKind::App);
        let mut share_tab = web.clone();
        share_tab.client_id = ClientId::from_uuid(8);
        share_tab.principal.kind = PRINCIPAL_KIND_SHARE.into();
        assert_eq!(prompt_recipients([&web, &share_tab]), [&me]);
        // Relayed CLIs have their own dedup and focus identity.
        let relayed = PrincipalIdentity::Relayed { node_id: "n-gpu".into(), uid: 501 };
        let c = ClientId::from_uuid(1);
        assert_ne!(input_dedup_key(&relayed, Some("t"), &c), input_dedup_key(&PrincipalIdentity::Peer { uid: 501 }, Some("t"), &c));
    }

    #[test]
    fn delivery_follows_scope_attachment_and_addressee() {
        let (me, other) = (ClientId::from_uuid(1), ClientId::from_uuid(2));
        let s = SessionId::from_uuid(10);
        let none = BTreeSet::new();
        let joined: BTreeSet<SessionId> = [s.clone()].into();
        let rx = |kind, scope, joined| Receiver { client_id: &me, kind, scope, joined, share: None };
        let app = Some(ClientKind::App);

        // session_destroyed reaches a connection joined only with session.attach.
        let destroyed = Event::SessionDestroyed(SessionRef { session_id: s.clone() });
        assert!(destroyed.delivered_to(None, &rx(app, None, &joined)));
        assert!(destroyed.delivered_to(None, &rx(app, Some(EventScope::Session), &none)));
        assert!(!destroyed.delivered_to(None, &rx(app, None, &none)));
        let other_destroyed = Event::SessionDestroyed(SessionRef { session_id: SessionId::from_uuid(11) });
        assert!(!other_destroyed.delivered_to(None, &rx(app, None, &joined)));
        // session_created (also after an undo) needs attach_all.
        let created = Event::SessionCreated(SessionCreatedPayload { session: SessionSummary { session_id: s.clone(), label: "w".into() } });
        assert!(!created.delivered_to(None, &rx(app, None, &joined)));
        assert!(created.delivered_to(None, &rx(app, Some(EventScope::Session), &none)));

        // Requests carry a call_id of one client: only the addressee gets them.
        let perform = Event::ClientPerformRequested(ClientPerformRequestedPayload {
            call_id: "9".into(),
            action: "client.url.open".into(),
            args: None,
            origin: None,
            session_id: None,
            block_id: None,
            requested_by: other.clone(),
            timeout_ms: 1000,
        });
        let call = Event::ClientCallRequested(ClientCallRequestedPayload {
            call_id: "10".into(),
            server: "studio".into(),
            method: "session.list".into(),
            payload: None,
        });
        let ended = Event::ClientPromptEnded(ClientPromptEndedPayload { call_id: "11".into(), reason: "answered".into() });
        for ev in [&perform, &call, &ended] {
            let all = rx(Some(ClientKind::Cli), Some(EventScope::All), &joined);
            assert!(ev.delivered_to(Some(&me), &all));
            assert!(!ev.delivered_to(Some(&other), &all), "never another client's call_id");
            assert!(!ev.delivered_to(None, &all), "never broadcast");
        }
        // Prompts go to apps.
        let prompt = Event::ClientPromptRequested(ClientPromptRequestedPayload { call_id: "12".into(), prompt: json!({}) });
        assert!(prompt.delivered_to(Some(&me), &rx(app, None, &none)));
        assert!(!prompt.delivered_to(Some(&me), &rx(Some(ClientKind::Cli), None, &none)));
        // A scoped event built for someone else isn't delivered.
        assert!(!created.delivered_to(Some(&other), &rx(app, Some(EventScope::All), &none)));
        // Everyone hears hosts_changed.
        assert!(Event::HostsChanged(HostsChangedPayload { hash: "h".into() }).delivered_to(None, &rx(None, None, &none)));

        // event_dropped goes where the original would have gone: delivery
        // is decided on the original, then the replacement is substituted.
        let big = Event::SessionEvent(SessionEventEnvelope {
            session_id: s.clone(),
            event: SessionEvent::BlockEvent(BlockEventPayload {
                block_id: b(1),
                creator_name: TERMINAL_CREATOR.into(),
                name: "title_changed".into(),
                payload: json!({}),
            }),
        });
        let share_on_t = rx(app, None, &none);
        assert!(!big.delivered_to(None, &share_on_t), "a connection not on S never gets S's event");
        assert!(big.delivered_to(None, &rx(app, None, &joined)));
        let replacement = big.dropped(2_000_000);
        assert!(!replacement.delivered_to(None, &share_on_t), "the replacement never widens delivery");
        let Event::EventDropped(d) = &replacement else { panic!() };
        assert_eq!(
            (d.event_type.as_str(), d.session_id.as_ref(), d.block_id.as_ref(), d.size_bytes),
            ("block_event", Some(&s), Some(&b(1)), 2_000_000)
        );
        let Event::EventDropped(d) = created.dropped(5) else { panic!() };
        assert_eq!((d.event_type.as_str(), d.session_id.as_ref(), d.block_id), ("session_created", Some(&s), None));

        // host_reachability_changed reaches any attached connection.
        let reach = Event::HostReachabilityChanged(HostReachabilityPayload {
            node_id: "n-gpu".into(),
            host_id: None,
            online: false,
            label: None,
        });
        assert!(reach.delivered_to(None, &rx(app, None, &joined)), "joined only: its list_blocks may show the node");
        assert!(reach.delivered_to(None, &rx(app, Some(EventScope::Session), &none)));
        assert!(!reach.delivered_to(None, &rx(app, None, &none)));

        // A lost client's replayed call becomes a tombstone it must not act on.
        let Some(Event::EventDropped(t)) = perform.call_ended() else { panic!() };
        assert_eq!((t.event_type.as_str(), t.reason.as_deref()), ("client_perform_requested", Some(DROP_REASON_CALL_ENDED)));
        assert!(ended.call_ended().is_none());

        let mut cli = client_info();
        cli.client_id = other.clone();
        let mut web = client_info();
        web.client_id = me.clone();
        web.connection_state = Some(ConnectionState::Connected);
        web.info.as_mut().unwrap().kind = Some(ClientKind::App);
        let mut lost_app = web.clone();
        lost_app.client_id = ClientId::from_uuid(3);
        lost_app.connection_state = Some(ConnectionState::Lost);
        assert_eq!(prompt_recipients([&cli, &web, &lost_app]), [&me]);
    }

    // --- round trips of Kore-defined types ----------------------------------

    fn sample_view() -> SessionView {
        serde_json::from_str(VIEW_EXAMPLE).unwrap()
    }

    fn client_info() -> ClientInfo {
        ClientInfo {
            client_id: "client:<uuid>".into(),
            principal: Principal { kind: "token".into(), transport: "tcp".into(), display: "token".into(), ..Default::default() },
            info: Some(ClientSelfInfo {
                kind: Some(ClientKind::Cli),
                platform: Some(Platform::Linux),
                name: Some("kore".into()),
                version: Some("2.1.0".into()),
                label: None,
                instance_id: None,
            }),
            connected_at: "2026-12-19T00:00:00Z".into(),
            connection_state: Some(ConnectionState::Lost),
            connection_lost_at: Some("2026-12-19T00:01:00Z".into()),
            session_ids: vec![],
        }
    }

    #[test]
    fn every_event_variant_roundtrips() {
        let s = SessionId::from_uuid(1);
        let session_events = vec![
            SessionEvent::SessionViewChanged(RevisionPayload { revision: 8 }),
            SessionEvent::SessionLabelChanged(LabelPayload { label: "work".into() }),
            SessionEvent::WindowCreated(WindowLabelPayload { window_id: WindowId::from_uuid(2), label: "w".into() }),
            SessionEvent::WindowClosed(WindowRef { window_id: WindowId::from_uuid(2) }),
            SessionEvent::WindowLabelChanged(WindowLabelPayload { window_id: WindowId::from_uuid(2), label: "x".into() }),
            SessionEvent::ActiveWindowChanged(ActiveWindowPayload { window_id: None }),
            SessionEvent::BlockCreated(BlockRef { block_id: b(1) }),
            SessionEvent::BlockClosed(BlockRef { block_id: b(1) }),
            SessionEvent::BlockOwnerChanged(BlockOwnerChangedPayload { block_id: b(1), owner: Some(ClientId::from_uuid(3)), previous: None, reason: "create".into() }),
            SessionEvent::BlockEvent(BlockEventPayload {
                block_id: b(1),
                creator_name: TERMINAL_CREATOR.into(),
                name: "title_changed".into(),
                payload: json!({"title": "vim"}),
            }),
            SessionEvent::ClientConnected(ClientConnectedPayload { client_id: ClientId::from_uuid(3), principal: client_info().principal, connected_at: "t".into() }),
            SessionEvent::ClientDisconnected(ClientDisconnectedPayload { client_id: ClientId::from_uuid(3), principal: client_info().principal }),
            SessionEvent::ClientConnectionChanged(ClientConnectionPayload {
                client_id: ClientId::from_uuid(3),
                connection_state: ConnectionState::Lost,
                connection_lost_at: Some("t".into()),
            }),
            SessionEvent::CreatorChanged(CreatorChangedPayload { creator_name: TERMINAL_CREATOR.into() }),
            SessionEvent::Unknown,
        ];
        let mut events: Vec<Event> = session_events
            .into_iter()
            .map(|event| Event::SessionEvent(SessionEventEnvelope { session_id: s.clone(), event }))
            .collect();
        events.extend([
            Event::SessionCreated(SessionCreatedPayload { session: SessionSummary { session_id: s.clone(), label: "work".into() } }),
            Event::SessionDestroyed(SessionRef { session_id: s.clone() }),
            Event::SessionMoved(SessionMovedPayload { session_id: s.clone(), before_session_id: None }),
            Event::HostsChanged(HostsChangedPayload { hash: "ab".into() }),
            Event::KeymapChanged(KeymapChangedPayload { generation: 2, hash: "cd".into() }),
            Event::EventDropped(EventDroppedPayload {
                event_type: "block_event".into(),
                session_id: Some(s.clone()),
                block_id: Some(b(1)),
                size_bytes: 2_000_000,
                reason: None,
            }),
            Event::ClientJoined(ClientPayload { client: client_info() }),
            Event::ClientLeft(ClientRef { client_id: ClientId::from_uuid(3) }),
            Event::ClientChanged(ClientPayload { client: client_info() }),
            Event::ClientPerformed(ClientPerformedPayload {
                client_id: ClientId::from_uuid(3),
                requested_by: ClientId::from_uuid(4),
                action: "pane.split".into(),
                error: Some(ErrorCode::Timeout),
            }),
            Event::ClientScriptEventsDropped(ClientScriptEventsDroppedPayload { session_id: None, count: 3 }),
            Event::ClientPerformRequested(ClientPerformRequestedPayload {
                call_id: "9".into(),
                action: "client.url.open".into(),
                args: Some(json!({"url": "https://example.com"})),
                origin: Some("cli".into()),
                session_id: None,
                block_id: None,
                requested_by: ClientId::from_uuid(4),
                timeout_ms: 10_000,
            }),
            Event::ClientCallRequested(ClientCallRequestedPayload {
                call_id: "10".into(),
                server: "studio".into(),
                method: "session.list".into(),
                payload: None,
            }),
            Event::ClientPromptRequested(ClientPromptRequestedPayload {
                call_id: "11".into(),
                prompt: json!({"title": "Confirm", "message": "Close?", "kind": "confirm"}),
            }),
            Event::ClientPromptEnded(ClientPromptEndedPayload { call_id: "11".into(), reason: "answered".into() }),
            Event::HostReachabilityChanged(HostReachabilityPayload {
                node_id: "n-gpu".into(),
                host_id: Some("h-2".into()),
                online: false,
                label: Some("gpu".into()),
            }),
            Event::Unknown,
        ]);
        for (i, payload) in events.into_iter().enumerate() {
            let frame = ServerFrame::Event(EventFrame { seq: i as u64 + 1, payload });
            let v = roundtrip(&frame);
            assert_eq!(v["t"], "event");
        }
    }

    #[test]
    fn unknown_event_types_are_skipped_not_rejected() {
        let ev: Event = serde_json::from_str(r#"{"type":"tailscale_status_changed","payload":{"state":"running"}}"#).unwrap();
        assert_eq!(ev, Event::Unknown);
        let se: SessionEvent = serde_json::from_str(r#"{"type":"layer_shuffled","payload":{"x":1}}"#).unwrap();
        assert_eq!(se, SessionEvent::Unknown);
        let f: ServerFrame = serde_json::from_str(r#"{"t":"event","seq":5,"payload":{"type":"future_thing"}}"#).unwrap();
        assert_eq!(f, ServerFrame::Event(EventFrame { seq: 5, payload: Event::Unknown }));
    }

    #[test]
    fn control_frames_roundtrip() {
        roundtrip(&ClientFrame::Hello(ControlHello {
            api_revision: Some(1),
            api_min_revision: Some(1),
            reconnect_token: Some("tok".into()),
            last_seq: Some(41),
            client: Some(ClientSelfInfo { kind: Some(ClientKind::App), platform: Some(Platform::Web), ..Default::default() }),
            features: vec![FEATURE_SNAPSHOT_GHOSTTY_V1.into()],
            vt_abi: Some("libghostty-vt-1.1".into()),
        }));
        roundtrip(&ClientFrame::Request(RequestFrame {
            id: "7".into(),
            method: "session.view".into(),
            payload: Some(json!({"session_id": "session:<uuid>"})),
        }));
        let welcome = ServerFrame::Welcome(ControlWelcome {
            protocol: CONTROL_PROTOCOL.into(),
            api_revision: 1,
            api_server_revision: Some(KORE_API_REVISION),
            api_min_revision: 1,
            limits: Limits::default(),
            client: WelcomeClient {
                id: ClientId::from_uuid(5),
                reconnect_token: "new".into(),
                resumed: true,
                replayed: Some(true),
                next_seq: Some(42),
            },
            host_id: "h-1".into(),
            node_id: Some("n-1".into()),
            boot_id: "boot_0123456789ab".into(),
            carriers: vec![Carrier { carrier: "mosh-udp".into(), port: Some(60001), subprotocols: vec![SUBPROTOCOL_TERMINAL_SSP.into()] }],
            features: vec!["federation".into()],
        });
        assert_eq!(roundtrip(&welcome)["t"], "welcome");
        let ok = ServerFrame::Response(ResponseFrame {
            id: "7".into(),
            seq: 40,
            payload: Some(serde_json::to_value(sample_view()).unwrap()),
            error: None,
        });
        roundtrip(&ok);
        let err = ServerFrame::Response(ResponseFrame {
            id: "8".into(),
            seq: 40,
            payload: None,
            error: Some(RpcError::new(ErrorCode::SessionNotFound, "no session")),
        });
        let v = roundtrip(&err);
        assert_eq!(v["error"]["status"], 404);
        assert_eq!(v["error"]["code"], "session_not_found");
    }

    fn view_changed(session: &SessionId, revision: u64) -> Event {
        Event::SessionEvent(SessionEventEnvelope {
            session_id: session.clone(),
            event: SessionEvent::SessionViewChanged(RevisionPayload { revision }),
        })
    }

    #[test]
    fn seq_tracker_filters_stale_events_per_snapshot() {
        let (a, b) = (SessionId::from_uuid(1), SessionId::from_uuid(2));
        let (sa, sb) = (SnapshotScope::Session(a.clone()), SnapshotScope::Session(b.clone()));
        let mut t = SeqTracker::default();
        // Attached to A. A's block_closed is queued at seq 41 (seq 1 here).
        assert_eq!(t.observe(1, view_changed(&a, 9).snapshot_scope().as_ref()), SeqVerdict::Apply);
        // The client sends session.attach(B).
        let req = json!({"session_id": b.as_str()});
        let pending = PendingSnapshot::for_request("session.attach", &req).unwrap();
        assert_eq!(pending, PendingSnapshot::Scope(sb.clone()));
        t.begin_snapshot(&pending);
        // Events of A keep applying while B's snapshot is in flight,
        // including ones at or below the response's seq.
        assert_eq!(t.observe(2, Some(&sa)), SeqVerdict::Apply);
        // B's events before the read, and one after it that overtakes the response.
        assert_eq!(t.observe(3, Some(&sb)), SeqVerdict::Defer);
        assert_eq!(t.observe(4, Some(&sb)), SeqVerdict::Defer);
        assert_eq!(t.observe(5, Some(&sa)), SeqVerdict::Apply);
        // The response read B's view at seq 3.
        let covers = SnapshotScope::covered_by("session.attach", &req, &json!({}));
        assert_eq!(covers, std::slice::from_ref(&sb));
        t.end_snapshot(&pending, 3, &covers);
        assert_eq!(t.settle(3, Some(&sb)), SeqVerdict::Stale, "covered by the view");
        assert_eq!(t.settle(4, Some(&sb)), SeqVerdict::Apply, "newer than the view, even though it came first");
        // The bug the global watermark had: A's state is not covered by B's snapshot.
        assert_eq!(t.covered(&sa), 0);
        assert_eq!(t.observe(6, Some(&sa)), SeqVerdict::Apply);
        assert_eq!(t.observe(7, None), SeqVerdict::Apply, "unscoped events are never suppressed");
        // Attaching A again covers only A.
        let view = PendingSnapshot::Scope(sa.clone());
        t.begin_snapshot(&view);
        assert_eq!(t.observe(8, Some(&sb)), SeqVerdict::Apply);
        assert_eq!(t.end_snapshot(&view, 8, std::slice::from_ref(&sa)), std::slice::from_ref(&sa));
        assert_eq!(t.covered(&sb), 3);
        assert_eq!(t.covered(&sa), 8);
        // A failed snapshot covers nothing; its deferred events then apply.
        t.begin_snapshot(&view);
        assert_eq!(t.observe(9, Some(&sa)), SeqVerdict::Defer);
        t.end_snapshot(&view, 9, &[]);
        assert_eq!(t.settle(9, Some(&sa)), SeqVerdict::Apply);
    }

    #[test]
    fn seq_tracker_bootstrap_defers_everything_until_the_result() {
        let s = SessionId::from_uuid(7);
        let mut t = SeqTracker::default();
        let p = PendingSnapshot::for_request("session.bootstrap", &json!({"event_scope": "session"})).unwrap();
        t.begin_snapshot(&p);
        let created = Event::SessionCreated(SessionCreatedPayload { session: SessionSummary { session_id: s.clone(), label: "work".into() } });
        assert_eq!(t.observe(1, created.snapshot_scope().as_ref()), SeqVerdict::Defer);
        assert_eq!(t.observe(2, view_changed(&s, 1).snapshot_scope().as_ref()), SeqVerdict::Defer);
        assert_eq!(t.observe(3, view_changed(&s, 2).snapshot_scope().as_ref()), SeqVerdict::Defer);
        let result = json!({"selected_session": {"session": {"session_id": s.as_str(), "label": "work"}}});
        let covers = SnapshotScope::covered_by("session.bootstrap", &json!({}), &result);
        assert_eq!(covers, [SnapshotScope::SessionList, SnapshotScope::Session(s.clone())]);
        t.end_snapshot(&p, 2, &covers);
        assert_eq!(t.settle(1, Some(&SnapshotScope::SessionList)), SeqVerdict::Stale);
        assert_eq!(t.settle(2, Some(&SnapshotScope::Session(s.clone()))), SeqVerdict::Stale);
        assert_eq!(t.settle(3, Some(&SnapshotScope::Session(s))), SeqVerdict::Apply);
        assert!(PendingSnapshot::for_request("session.new_window", &json!({})).is_none());
    }

    #[test]
    fn a_session_snapshot_holds_back_every_event_of_the_session() {
        let s = SessionId::from_uuid(7);
        let other = SessionId::from_uuid(8);
        let req = json!({"session_id": s.as_str()});
        // Rex's seq rule is only on attach, attach_all, and bootstrap.
        assert!(PendingSnapshot::for_request("session.view", &req).is_none());
        assert!(PendingSnapshot::for_request("session.list", &json!({})).is_none());
        assert!(SnapshotScope::covered_by("session.view", &req, &json!({})).is_empty());
        assert!(SnapshotScope::covered_by("session.list", &json!({}), &json!({})).is_empty());

        // Round 3: Rex's literal rule. Every event of the session falls
        // under its snapshot, block_event and the client events included.
        let in_session = |event: SessionEvent| Event::SessionEvent(SessionEventEnvelope { session_id: s.clone(), event });
        let child_exited = in_session(SessionEvent::BlockEvent(BlockEventPayload {
            block_id: b(1),
            creator_name: TERMINAL_CREATOR.into(),
            name: "child_exited".into(),
            payload: json!({"exit_code": 0}),
        }));
        let every = [
            child_exited.clone(),
            view_changed(&s, 3),
            in_session(SessionEvent::SessionLabelChanged(LabelPayload { label: "x".into() })),
            in_session(SessionEvent::WindowClosed(WindowRef { window_id: WindowId::from_uuid(1) })),
            in_session(SessionEvent::ActiveWindowChanged(ActiveWindowPayload { window_id: None })),
            in_session(SessionEvent::BlockCreated(BlockRef { block_id: b(1) })),
            in_session(SessionEvent::BlockClosed(BlockRef { block_id: b(1) })),
            in_session(SessionEvent::BlockOwnerChanged(BlockOwnerChangedPayload { block_id: b(1), owner: None, previous: None, reason: "create".into() })),
            in_session(SessionEvent::ClientConnected(ClientConnectedPayload { client_id: ClientId::from_uuid(3), principal: client_info().principal, connected_at: "t".into() })),
            in_session(SessionEvent::ClientDisconnected(ClientDisconnectedPayload { client_id: ClientId::from_uuid(3), principal: client_info().principal })),
            in_session(SessionEvent::CreatorChanged(CreatorChangedPayload { creator_name: TERMINAL_CREATOR.into() })),
            in_session(SessionEvent::Unknown),
        ];
        for e in &every {
            assert_eq!(e.snapshot_scope(), Some(SnapshotScope::Session(s.clone())), "{e:?}");
        }
        assert_eq!(Event::HostsChanged(HostsChangedPayload { hash: "h".into() }).snapshot_scope(), None);

        // While an attach of S is in flight, S's block_event is held back;
        // the one at or below the response's seq is dropped, the one above
        // it is applied after the view, even though it arrived first.
        let mut t = SeqTracker::default();
        let p = PendingSnapshot::for_request("session.attach", &req).unwrap();
        t.begin_snapshot(&p);
        let sc = child_exited.snapshot_scope();
        assert_eq!(t.observe(1, sc.as_ref()), SeqVerdict::Defer);
        assert_eq!(t.observe(2, view_changed(&s, 3).snapshot_scope().as_ref()), SeqVerdict::Defer);
        assert_eq!(t.observe(3, sc.as_ref()), SeqVerdict::Defer);
        let elsewhere = Event::SessionEvent(SessionEventEnvelope { session_id: other.clone(), event: SessionEvent::BlockClosed(BlockRef { block_id: b(2) }) });
        assert_eq!(t.observe(4, elsewhere.snapshot_scope().as_ref()), SeqVerdict::Apply, "another session's events go on");
        let covers = SnapshotScope::covered_by("session.attach", &req, &json!({}));
        t.end_snapshot(&p, 2, &covers);
        assert_eq!(t.settle(1, sc.as_ref()), SeqVerdict::Stale, "a block_event the view already follows is dropped");
        assert_eq!(t.settle(2, sc.as_ref()), SeqVerdict::Stale);
        assert_eq!(t.settle(3, sc.as_ref()), SeqVerdict::Apply, "newer than the view: applied after it");
        // Once the snapshot is in, S's events apply as they arrive.
        assert_eq!(t.observe(5, sc.as_ref()), SeqVerdict::Apply);
    }

    #[test]
    fn a_replacing_result_never_overwrites_a_newer_event() {
        // Round 3 finding 5: session_created at seq 11 arrives before the
        // session.list response read at seq 10. The client applies the
        // event, then the list, then the event again.
        let mut t = SeqTracker::default();
        for s in 1..=10 {
            assert_eq!(t.observe(s, None), SeqVerdict::Apply);
        }
        let created = Event::SessionCreated(SessionCreatedPayload { session: SessionSummary { session_id: SessionId::from_uuid(1), label: "s".into() } });
        let mut read = ReplacingRead::default();
        assert_eq!(t.observe(11, created.snapshot_scope().as_ref()), SeqVerdict::Apply);
        read.note(11);
        assert_eq!(read.clone().finish(10), [11], "the event above the result wins");
        assert!(read.finish(11).is_empty(), "the result already reflects it");
        // A title result read before a title_changed it doesn't reflect.
        let mut title = ReplacingRead::default();
        title.note(4);
        title.note(9);
        assert_eq!(title.finish(6), [9]);
    }

    #[test]
    fn a_resume_keeps_deferred_events_and_reissues_the_snapshot() {
        // Round 3: applied() counts deferred events; the client keeps them,
        // sends applied() as last_seq, and sends the snapshot again.
        let s = SnapshotScope::Session(SessionId::from_uuid(1));
        let p = PendingSnapshot::Scope(s.clone());
        let mut t = SeqTracker::default();
        t.begin_snapshot(&p);
        assert_eq!(t.observe(1, Some(&s)), SeqVerdict::Defer);
        assert_eq!(t.applied(), 1, "held, and counted for last_seq");
        // The connection drops before the response; welcome says replayed.
        assert_eq!(decide_resume(true, Some(t.applied()), Some(EventRing { first_seq: Some(1), next_seq: 3 })), ResumeDecision::Resumed { replayed: true });
        let mut r = t.resumed(std::slice::from_ref(&p));
        assert_eq!(r.settle(1, Some(&s)), SeqVerdict::Defer, "still held for the reissued snapshot");
        assert_eq!(r.observe(2, Some(&s)), SeqVerdict::Defer, "the replayed event is held too");
        assert_eq!(r.observe(1, Some(&s)), SeqVerdict::Stale, "nothing at or below last_seq is replayed twice");
        r.end_snapshot(&p, 1, std::slice::from_ref(&s));
        assert_eq!(r.settle(1, Some(&s)), SeqVerdict::Stale);
        assert_eq!(r.settle(2, Some(&s)), SeqVerdict::Apply);
        // Coverage carries over.
        let mut covered = SeqTracker::default();
        covered.begin_snapshot(&p);
        covered.end_snapshot(&p, 5, std::slice::from_ref(&s));
        assert_eq!(covered.resumed(&[]).covered(&s), 5);
    }

    #[test]
    fn an_older_snapshot_arriving_last_is_discarded() {
        let s = SessionId::from_uuid(7);
        let list = SnapshotScope::SessionList;
        let mut t = SeqTracker::default();
        let p = PendingSnapshot::for_request("session.attach_all", &json!({"event_scope": "session"})).unwrap();
        // Two attach_all calls in flight; B (seq 15) is answered before A (seq 10).
        t.begin_snapshot(&p);
        t.begin_snapshot(&p);
        let created = Event::SessionCreated(SessionCreatedPayload { session: SessionSummary { session_id: s, label: "work".into() } });
        for seq in 1..=15 {
            assert_eq!(t.observe(seq, created.snapshot_scope().as_ref()), SeqVerdict::Defer);
        }
        assert_eq!(t.end_snapshot(&p, 15, std::slice::from_ref(&list)), std::slice::from_ref(&list), "apply B");
        assert!(t.end_snapshot(&p, 10, std::slice::from_ref(&list)).is_empty(), "A is older than B: discard it");
        assert_eq!(t.covered(&list), 15);
        assert_eq!(t.settle(15, Some(&list)), SeqVerdict::Stale);
        // A snapshot at the same seq as the one held is as new: apply it.
        t.begin_snapshot(&p);
        assert_eq!(t.end_snapshot(&p, 15, std::slice::from_ref(&list)), std::slice::from_ref(&list));
        // bootstrap: only its stale part is discarded.
        let sa = SnapshotScope::Session(SessionId::from_uuid(8));
        let mut t = SeqTracker::default();
        let attach = PendingSnapshot::Scope(sa.clone());
        t.begin_snapshot(&attach);
        t.end_snapshot(&attach, 20, std::slice::from_ref(&sa));
        let boot = PendingSnapshot::Everything;
        t.begin_snapshot(&boot);
        assert_eq!(t.end_snapshot(&boot, 12, &[list.clone(), sa]), [list]);
    }

    #[test]
    fn api_revisions_are_kore_numbers() {
        assert_eq!(negotiate_api_revision(Some(1), Some(1)), Some(1));
        assert_eq!(negotiate_api_revision(None, None), Some(KORE_API_REVISION));
        assert_eq!(negotiate_api_revision(Some(31), Some(0)), Some(1), "a newer client speaks Kore's revision 1");
        assert_eq!(negotiate_api_revision(Some(31), Some(5)), None, "no common revision: close with 1008");
        assert_eq!(negotiate_api_revision(Some(0), None), None);
        // A Rex frame uses `type`, not `t`, so it is never read as a Kore hello.
        assert!(serde_json::from_str::<ClientFrame>(r#"{"type":"hello","api_revision":31}"#).is_err());
    }

    #[test]
    fn resume_keeps_identity_even_without_replay() {
        let ring = EventRing { first_seq: Some(30), next_seq: 50 };
        assert_eq!(decide_resume(true, Some(41), Some(ring)), ResumeDecision::Resumed { replayed: true });
        assert_eq!(decide_resume(true, Some(49), Some(ring)), ResumeDecision::Resumed { replayed: true }, "nothing missed");
        // The ring no longer holds last_seq + 1: identity kept, bootstrap needed.
        assert_eq!(decide_resume(true, Some(10), Some(ring)), ResumeDecision::Resumed { replayed: false });
        // Backlog overflow discarded the ring.
        let gone = EventRing { first_seq: None, next_seq: 50 };
        assert_eq!(decide_resume(true, Some(41), Some(gone)), ResumeDecision::Resumed { replayed: false });
        assert_eq!(decide_resume(true, Some(49), Some(gone)), ResumeDecision::Resumed { replayed: true });
        // A client ahead of the server (another boot's seq) gets no replay.
        assert_eq!(decide_resume(true, Some(60), Some(ring)), ResumeDecision::Resumed { replayed: false });
        assert_eq!(decide_resume(true, None, Some(ring)), ResumeDecision::Resumed { replayed: false }, "a Rex client");
        assert_eq!(decide_resume(false, Some(41), Some(ring)), ResumeDecision::NewClient);

        // Events produced while the client was lost are ringed too: the
        // ring that held 30..=45 when the link died now holds 30..=59, and a
        // client that applied up to 41 gets 42..=59, including 42..=45 that
        // were written to the dead socket.
        let grown = EventRing { first_seq: Some(30), next_seq: 60 };
        assert_eq!(decide_resume(true, Some(41), Some(grown)), ResumeDecision::Resumed { replayed: true });
        // The ring overflowed during the gap: it was discarded, but seq kept
        // advancing, so a client that missed anything is told to bootstrap.
        let overflowed = EventRing { first_seq: None, next_seq: 9_000 };
        assert_eq!(decide_resume(true, Some(41), Some(overflowed)), ResumeDecision::Resumed { replayed: false });
    }

    #[test]
    fn a_lost_welcome_keeps_the_presented_token_valid() {
        let mut t = ReconnectTokens::new("t0");
        assert!(t.accepts("t0") && !t.accepts("t1"));
        // Reconnect with t0; the welcome with t1 is lost on a flaky link.
        let _ = t.rotate("t0", "t1");
        assert!(t.accepts("t0"), "the client still holds only t0");
        assert!(t.accepts("t1"));
        // It reconnects with t0 again and this welcome (t2) arrives.
        let b = t.rotate("t0", "t2");
        assert!(!t.accepts("t1"), "t1 was never confirmed and is superseded");
        assert!(t.accepts("t0") && t.accepts("t2"));
        // Its first frame on that connection proves it holds t2.
        assert!(t.confirm(b.connection));
        assert!(!t.accepts("t0"), "an already used token now gets a new client");
        assert_eq!(t.current(), "t2");
        assert!(t.accepts("t2"));
        assert!(!t.accepts("t2x") && !t.accepts(""));
    }

    #[test]
    fn a_resume_takes_the_client_over_from_its_older_connection() {
        // Round 3 finding 9: two hellos with one token (a quick retry, or a
        // half-open old connection). The second takes over; the first is
        // closed, and its frames confirm nothing.
        let mut r = ReconnectTokens::new("t0");
        assert_eq!(r.connection(), 1);
        let a = r.rotate("t0", "t1");
        assert_eq!((a.connection, a.replaces), (2, 1));
        assert!(r.accepts("t0"), "predecessor kept until confirm");
        let b = r.rotate("t0", "t2");
        assert_eq!(b.replaces, a.connection, "the server closes connection A");
        assert!(!r.confirm(a.connection), "a frame on A proves nothing");
        assert!(r.accepts("t0"), "so the predecessor still works");
        assert!(r.confirm(b.connection));
        assert!(!r.accepts("t0") && !r.accepts("t1") && r.accepts("t2"));
    }

    #[test]
    fn input_dedup_reserves_rolls_back_and_never_dedups_in_flight_input() {
        // Round 3 finding 10: main reserves before the write and rolls back
        // on failure. A duplicate that arrives in flight isn't `deduped`.
        let mut w = InputDedupWindow::default();
        assert_eq!(w.reserve(0), InputVerdict::Write, "unsequenced");
        assert_eq!(w.reserve(0), InputVerdict::Write, "and never recorded");
        assert_eq!(w.reserve(7), InputVerdict::Write);
        let dup = w.reserve(7);
        assert_eq!(dup, InputVerdict::InFlight);
        assert_eq!(dup.ack(), Some(InputAck { ok: false, deduped: false, error: Some("in_flight") }), "retryable, never deduped");
        // The original fails: rolled back, the retry writes.
        w.rollback(7);
        assert_eq!(w.reserve(7), InputVerdict::Write);
        w.commit(7);
        assert_eq!(w.reserve(7), InputVerdict::Duplicate);
        assert_eq!(InputVerdict::Duplicate.ack(), Some(InputAck { ok: true, deduped: true, error: None }));
        w.rollback(7);
        assert_eq!(w.reserve(7), InputVerdict::Duplicate, "a written value is never rolled back");
        assert_eq!(InputVerdict::Write.ack(), None);
        // Bounded, oldest written first; an in-flight value is never evicted.
        let mut w = InputDedupWindow::default();
        assert_eq!(w.reserve(1), InputVerdict::Write);
        for seq in 2..=(INPUT_DEDUP_WINDOW as u64 + 1) {
            assert_eq!(w.reserve(seq), InputVerdict::Write);
            w.commit(seq);
        }
        assert_eq!(w.reserve(1), InputVerdict::InFlight, "still in flight");
        assert_eq!(w.reserve(2), InputVerdict::Write, "the oldest written value was evicted");
        // agy round 3, Medium 4: every slot in flight. The window refuses
        // new reservations instead of growing.
        let mut w = InputDedupWindow::default();
        for seq in 1..=INPUT_DEDUP_WINDOW as u64 {
            assert_eq!(w.reserve(seq), InputVerdict::Write);
        }
        for seq in (INPUT_DEDUP_WINDOW as u64 + 1)..(INPUT_DEDUP_WINDOW as u64 + 100) {
            assert_eq!(w.reserve(seq), InputVerdict::InFlight, "full of writes in flight");
        }
        assert_eq!(w.slots.len(), INPUT_DEDUP_WINDOW, "bounded");
        w.commit(1);
        assert_eq!(w.reserve(9_999), InputVerdict::Write, "an ack frees a slot");
        assert_eq!(w.slots.len(), INPUT_DEDUP_WINDOW);
        assert_eq!(w.reserve(1), InputVerdict::InFlight, "full again: the window refuses rather than grows");
        // Over a control method: conflict "in_flight", exit 1.
        let e = InputVerdict::InFlight.rpc_error().unwrap();
        assert_eq!((e.code, e.message.as_str(), e.code.cli_exit_code()), (ErrorCode::Conflict, "in_flight", 1));
        assert!(InputVerdict::Duplicate.rpc_error().is_none() && InputVerdict::Write.rpc_error().is_none());

        // Finding 13: a bad instance_id is refused, not silently replaced.
        assert_eq!(validate_instance_id("bad\u{7}id").unwrap_err().code, ErrorCode::BadRequest);
        assert!(validate_instance_id("").is_err() && validate_instance_id(&"x".repeat(65)).is_err());
        assert!(validate_instance_id("tab-7f3a").is_ok() && validate_instance_id(&"x".repeat(64)).is_ok());
    }

    #[test]
    fn rex_welcome_limits_parse_without_event_backlog_bytes() {
        let l: Limits = serde_json::from_str(r#"{"max_message_bytes":1048576}"#).unwrap();
        assert_eq!(l, Limits::default());
    }

    #[test]
    fn input_dedup_key_survives_a_new_client_id() {
        let p = PrincipalIdentity::Token { token_id: "tok-1".into() };
        let other = PrincipalIdentity::Share { share_id: "tok-1".into() };
        let (c1, c2) = (ClientId::from_uuid(1), ClientId::from_uuid(2));
        let by_client = |c: &ClientId| InputDedupKey::Client(c.clone());
        let k1 = input_dedup_key(&p, Some("tab-7f3a"), &c1);
        assert_eq!(k1, input_dedup_key(&p, Some("tab-7f3a"), &c2), "a failed resume mints a new client_id; the key stays");
        assert_ne!(k1, input_dedup_key(&other, Some("tab-7f3a"), &c1), "keys are per principal kind");
        assert_eq!(input_dedup_key(&p, None, &c1), by_client(&c1));
        assert_eq!(input_dedup_key(&p, Some(""), &c1), by_client(&c1));
        assert_eq!(input_dedup_key(&p, Some(&"x".repeat(65)), &c1), by_client(&c1));
        // Two share links (or two peers) with the same display name are
        // still two principals: the key never uses `display`.
        let (s1, s2) = (PrincipalIdentity::Share { share_id: "s1".into() }, PrincipalIdentity::Share { share_id: "s2".into() });
        assert_ne!(input_dedup_key(&s1, Some("tab-1"), &c1), input_dedup_key(&s2, Some("tab-1"), &c2));
        let (u501, u502) = (PrincipalIdentity::Peer { uid: 501 }, PrincipalIdentity::Peer { uid: 502 });
        assert_ne!(input_dedup_key(&u501, Some("tab-1"), &c1), input_dedup_key(&u502, Some("tab-1"), &c2));
        // Separators in instance_id can't forge another principal's key.
        let a = PrincipalIdentity::Token { token_id: "a#b".into() };
        let a2 = PrincipalIdentity::Token { token_id: "a".into() };
        assert_ne!(input_dedup_key(&a, Some("c"), &c1), input_dedup_key(&a2, Some("b#c"), &c1));
        assert_ne!(
            input_dedup_key(&a, Some("c"), &c1).forwarded_instance_id(),
            input_dedup_key(&a2, Some("b#c"), &c1).forwarded_instance_id()
        );
        // Anonymous principals never share a window.
        let anon = PrincipalIdentity::Anonymous;
        assert_ne!(input_dedup_key(&anon, Some("tab-1"), &c1), input_dedup_key(&anon, Some("tab-1"), &c2));
        // The forwarded instance_id is stable, valid as an instance_id, and per key.
        let fwd = k1.forwarded_instance_id();
        assert_eq!(fwd, input_dedup_key(&p, Some("tab-7f3a"), &c2).forwarded_instance_id());
        assert!(fwd.len() <= INSTANCE_ID_MAX_BYTES && fwd.starts_with("fwd-"));
        assert_ne!(fwd, input_dedup_key(&other, Some("tab-7f3a"), &c1).forwarded_instance_id());
        let hub = PrincipalIdentity::Node { node_id: "n-hub".into() };
        assert!(matches!(input_dedup_key(&hub, Some(&fwd), &c1), InputDedupKey::Instance { .. }));
        let hello: ControlHello =
            serde_json::from_str(r#"{"t":"hello","reconnect_token":"tok","client":{"kind":"app","platform":"web","instance_id":"tab-7f3a"}}"#)
                .map(|f: ClientFrame| match f {
                    ClientFrame::Hello(h) => h,
                    _ => panic!(),
                })
                .unwrap();
        let info = hello.client.unwrap();
        assert_eq!(info.instance_id.as_deref(), Some("tab-7f3a"));
        assert_eq!(info.public().instance_id, None, "never shown to other clients");
    }

    #[test]
    fn focus_history_walks_back_with_a_cursor_and_toggles_without_one() {
        let (s1, s2) = (SessionId::from_uuid(1), SessionId::from_uuid(2));
        let (w1, w3, w9) = (WindowId::from_uuid(1), WindowId::from_uuid(3), WindowId::from_uuid(9));
        let place = |s: &SessionId, w: &WindowId, n| FocusPlace { session_id: s.clone(), window_id: w.clone(), block_id: b(n) };
        let mut h = FocusHistory::default();
        h.push(place(&s1, &w1, 1));
        h.push(place(&s1, &w1, 2));
        h.push(place(&s1, &w1, 2));
        h.push(place(&s2, &w3, 3));
        let mut where_now: BTreeMap<BlockId, FocusPlace> =
            [(b(1), place(&s1, &w1, 1)), (b(2), place(&s1, &w1, 2)), (b(3), place(&s2, &w3, 3))].into();
        let req = FocusHistoryReverseRequest::default();
        let step = |h: &FocusHistory, req: &FocusHistoryReverseRequest, cur: u128, at: &BTreeMap<BlockId, FocusPlace>| {
            h.reverse(req, Some(&b(cur)), |id| at.get(id).cloned()).map(|e| (e.seq, e.place.block_id))
        };
        // Focus is on b3. One step back is b2; the repeat push added nothing.
        assert_eq!(step(&h, &req, 3, &where_now), Some((2, b(2))));
        // Keep stepping with the cursor: reverse pushed nothing, so b1 is next.
        let cont = FocusHistoryReverseRequest { cursor: Some(2), ..Default::default() };
        assert_eq!(step(&h, &cont, 2, &where_now), Some((1, b(1))));
        let past_start = FocusHistoryReverseRequest { cursor: Some(1), ..Default::default() };
        assert_eq!(step(&h, &past_start, 1, &where_now), None, "reversed: false");
        // Without a cursor, from b2 the newest other place is b3: a toggle.
        assert_eq!(step(&h, &req, 2, &where_now), Some((3, b(3))));
        // Filters apply to where the block is now.
        let only_s1 = FocusHistoryReverseRequest { session_id: Some(s1.clone()), ..Default::default() };
        assert_eq!(step(&h, &only_s1, 3, &where_now), Some((2, b(2))));
        let not_s1 = FocusHistoryReverseRequest { not_session_id: Some(s1.clone()), ..Default::default() };
        assert_eq!(step(&h, &not_s1, 3, &where_now), None, "b3 is current, the rest are in s1");
        // A closed or detached block is skipped; a moved one is found where it is.
        where_now.remove(&b(2));
        where_now.insert(b(1), place(&s1, &w9, 1));
        let got = h.reverse(&req, Some(&b(3)), |id| where_now.get(id).cloned()).unwrap();
        assert_eq!((got.seq, got.place.window_id), (1, w9));
        // The history is bounded.
        for n in 0..(FOCUS_HISTORY_MAX as u128 + 10) {
            h.push(place(&s1, &w1, 100 + n));
        }
        assert_eq!(h.entries.len(), FOCUS_HISTORY_MAX);
        assert_eq!(method("focus_history.reverse").unwrap().attach, Attach::IfGiven);
    }

    #[test]
    fn focus_history_alt_tabs_after_a_reverse() {
        // Round 3 finding 14: A, B, reverse (lands on A), then C. The next
        // reverse goes to A, the place before C, not to B.
        let place = |n: u128| FocusPlace { session_id: SessionId::from_uuid(1), window_id: WindowId::from_uuid(2), block_id: b(n) };
        let locate = |id: &BlockId| Some(FocusPlace { session_id: SessionId::from_uuid(1), window_id: WindowId::from_uuid(2), block_id: id.clone() });
        let req = FocusHistoryReverseRequest::default();
        let mut h = FocusHistory::default();
        h.push(place(1));
        h.push(place(2));
        let r = h.reverse(&req, Some(&b(2)), locate).unwrap();
        assert_eq!(r.place.block_id, b(1));
        h.reversed_to(r.place.clone());
        assert_eq!(h.current_place(), Some(&place(1)), "the landed place is current");
        // Two reverses in a row still toggle, since the landing isn't an entry.
        let back = h.reverse(&req, Some(&b(1)), locate).unwrap();
        assert_eq!(back.place.block_id, b(2));
        h.reversed_to(back.place);
        let again = h.reverse(&req, Some(&b(2)), locate).unwrap();
        assert_eq!(again.place.block_id, b(1));
        h.reversed_to(again.place);
        h.push(place(3));
        assert_eq!(h.current_place(), Some(&place(3)));
        assert_eq!(h.reverse(&req, Some(&b(3)), locate).unwrap().place.block_id, b(1), "alt-tab goes back to where the reverse landed");
    }

    #[test]
    fn a_tiled_zoom_ends_when_focus_moves_to_another_tiled_block() {
        // Round 3 finding 15: the invariant now rejects it.
        let mut store = sample_store();
        let w = &mut store.sessions[0].windows[0];
        let tiled = w.layers[0].block_ids().into_iter().cloned().collect::<Vec<_>>();
        assert!(tiled.len() >= 2, "{tiled:?}");
        w.tiled_zoomed_block_id = Some(tiled[1].clone());
        w.focused_block_id = Some(tiled[0].clone());
        w.zoomed_block_id = None;
        let err = store.check_invariants().unwrap_err();
        assert!(err.contains("ends the tiled zoom"), "{err}");
        // Focus on the zoom itself is fine.
        let w = &mut store.sessions[0].windows[0];
        w.focused_block_id = Some(tiled[1].clone());
        w.zoomed_block_id = Some(tiled[1].clone());
        assert_eq!(store.check_invariants(), Ok(()));
    }

    #[test]
    fn a_down_peer_named_by_label_is_unreachable_not_missing() {
        // Round 3 finding 12: every host-list peer is a candidate, with its
        // persisted node_id. A known peer that is down resolves (the
        // caller's reachability check answers host_unreachable); a peer
        // that never connected fails host_unreachable here.
        let home = HostCandidate { node_id: "n-home".into(), label: Some("hub".into()), ..Default::default() };
        let gpu = HostCandidate { node_id: "n-gpu".into(), label: Some("gpu".into()), ..Default::default() };
        let never = HostCandidate { node_id: NodeId::default(), label: Some("new".into()), endpoints: vec!["10.0.0.9:8198".into()], ..Default::default() };
        let nodes = [home, gpu, never];
        assert_eq!(resolve_block_host("GPU", &nodes).unwrap(), NodeId::from("n-gpu"));
        let e = resolve_block_host("new", &nodes).unwrap_err();
        assert_eq!((e.code, e.code.cli_exit_code()), (ErrorCode::HostUnreachable, 4));
        assert_eq!(resolve_block_host("10.0.0.9:8198", &nodes).unwrap_err().code, ErrorCode::HostUnreachable);
        assert_eq!(resolve_block_host("", &nodes).unwrap_err().code, ErrorCode::NotFound, "an empty node_id never matches");
        assert_eq!(resolve_block_host("nowhere", &nodes).unwrap_err().code, ErrorCode::NotFound);
    }

    #[test]
    fn limits_are_rex_measured_defaults_and_fail_with_conflict() {
        // rex-probe: 64 windows, 64 panes, 64 sessions, 1024 blocks; the
        // 65th fails with 409 conflict, and the CLI exits 1.
        let l = ServerLimits::default();
        assert_eq!((l.max_sessions, l.max_windows, l.max_panes, l.max_blocks), (64, 64, 64, 1024));
        assert!(l.check_sessions(63).is_ok());
        let e = l.check_sessions(64).unwrap_err();
        assert_eq!((e.code, e.code.http_status(), e.code.cli_exit_code()), (ErrorCode::Conflict, 409, 1));
        assert_eq!(e.message, "server already has its maximum of 64 sessions; destroy one before creating another");
        assert!(l.check_windows(63, 1).is_ok() && l.check_windows(64, 0).is_ok());
        assert!(l.check_windows(63, 2).unwrap_err().message.contains("maximum of 64 windows"));
        let w = WindowId::new("window:01a20000-0000-7000-8000-000000000003");
        assert!(l.check_panes(&w, 64, 0).is_ok());
        assert_eq!(
            l.check_panes(&w, 64, 1).unwrap_err().message,
            "limit reached: window window:01a20000-0000-7000-8000-000000000003 would have 65 panes, more than its maximum of 64; close a pane or use another window"
        );
        let three = ServerLimits { max_blocks: 3, ..l };
        assert!(three.check_blocks(2, 1).is_ok());
        assert_eq!(
            three.check_blocks(3, 1).unwrap_err().message,
            "limit reached: the server already has its maximum of 3 blocks; close one before creating another"
        );
        let unlimited = ServerLimits { max_sessions: 0, max_windows: 0, max_panes: 0, max_blocks: 0 };
        assert!(unlimited.check_sessions(10_000).is_ok() && unlimited.check_blocks(10_000, 5).is_ok());
        assert!(unlimited.check_panes(&w, 10_000, 1).is_ok() && unlimited.check_windows(10_000, 1).is_ok());
    }

    #[test]
    fn seq_tracker_detects_gaps_and_duplicates() {
        let mut t = SeqTracker::default();
        assert_eq!(t.observe(2, None), SeqVerdict::Gap { expected: 1, got: 2 }, "seq starts at 1");
        assert_eq!(t.observe(1, None), SeqVerdict::Apply);
        assert_eq!(t.observe(1, None), SeqVerdict::Stale);
        assert_eq!(t.observe(3, None), SeqVerdict::Gap { expected: 2, got: 3 });
        assert_eq!(t.applied(), 1, "a gap is not applied");
        let mut resumed = SeqTracker::resume_from(41);
        assert_eq!(resumed.observe(41, None), SeqVerdict::Stale);
        assert_eq!(resumed.observe(42, None), SeqVerdict::Apply);
    }

    #[test]
    fn errors_map_to_status_and_exit_codes() {
        for code in ErrorCode::ALL {
            let e = RpcError::new(code, "m");
            roundtrip(&e);
            assert!((1..=4).contains(&code.cli_exit_code()));
        }
        assert_eq!(ErrorCode::NotFound.cli_exit_code(), 1, "a method's not_found; targets exit 3 through CliFailure::Target");
        assert_eq!(ErrorCode::SessionNotFound.cli_exit_code(), 1);
        assert_eq!(ErrorCode::BadRequest.cli_exit_code(), 1, "rex-probe bad_arg_swap_same");
        assert_eq!(ErrorCode::MethodNotFound.cli_exit_code(), 3, "rex-probe bad_arg_api_bad_method");
        assert_eq!(ErrorCode::Conflict.cli_exit_code(), 1, "rex-probe d_limits");
        assert_eq!(ErrorCode::Timeout.cli_exit_code(), 1);
        // No server error ever exits 2: that level is the CLI's own.
        assert!(ErrorCode::ALL.iter().all(|c| c.cli_exit_code() != cli_exit::USAGE));
        assert_eq!(
            (cli_exit::OK, cli_exit::ERROR, cli_exit::USAGE, cli_exit::TARGET, cli_exit::UNREACHABLE, cli_exit::INTERRUPTED),
            (0, 1, 2, 3, 4, 130)
        );
        assert_eq!(ErrorCode::Conflict.http_status(), 409);
        let unknown: ErrorCode = serde_json::from_str(r#""quota_exceeded""#).unwrap();
        assert_eq!(unknown, ErrorCode::Internal);
    }

    #[test]
    fn cli_failures_exit_as_rex_measured() {
        use CliFailure as F;
        use ConnectFailure as C;
        let api = |code| F::Server { code, command: CliCommand::Api };
        let cases = [
            // e1: the global --timeout expiring while connecting exits 4;
            // wait --for expiry is a local outcome and exits 1.
            (F::Connect(C::Deadline), 4, "global_timeout_1s_ls"),
            (F::Local, 1, "wait_for_300ms_human"),
            (api(ErrorCode::Timeout), 1, "a server-reported timeout"),
            // e2: 401 or 403 refusing the connection exits 4, whatever the
            // body; an in-band 403 follows its code.
            (F::Connect(C::HttpStatus(401)), 4, "http_401_json_ls"),
            (F::Connect(C::HttpStatus(403)), 4, "http_403_api_code_ls"),
            (api(ErrorCode::Internal), 1, "http_anon_config_reload: status=403 code=internal"),
            (api(ErrorCode::Refused), 1, "Kore's in-band 403"),
            (F::Connect(C::NoServer), 4, "unreachable_ls"),
            (F::Connect(C::ClosedBeforeWelcome), 4, "Kore choice"),
            // e2: the server going away while events streams exits 4.
            (F::ConnectionLost, 4, "events_midstream_server_kill"),
            // e8: a control character in a target exits 2, before any request.
            (F::Usage, 2, "ctrl_char_newline_query"),
            // e4, e6: a method's not_found exits 1; target resolution exits 3.
            (api(ErrorCode::NotFound), 1, "cp_missing_remote_src"),
            (api(ErrorCode::SessionNotFound), 1, "a method's session_not_found"),
            (F::Target, 3, "block_close_not_found, ambiguous_kill"),
            // api call of an unknown method exits 3; block call of one exits 1.
            (api(ErrorCode::MethodNotFound), 3, "bad_arg_api_bad_method"),
            (F::Server { code: ErrorCode::MethodNotFound, command: CliCommand::BlockCall }, 1, "block_call_unknown_method"),
            (F::Server { code: ErrorCode::NotFound, command: CliCommand::BlockCall }, 1, "block call on a block that closed"),
            // e5: open with no app client is a client target not found.
            (F::Target, 3, "open_url_no_app_client"),
            (api(ErrorCode::ClientUnavailable), 1, "a named client gone mid-call"),
            (api(ErrorCode::BadRequest), 1, "bad_arg_swap_same"),
            (api(ErrorCode::Conflict), 1, "d_limits"),
            (F::Local, 1, "cp_missing_local_src, do_syntax_error, block_new_terminal"),
            (F::Interrupted, 130, "events_3s_human"),
        ];
        for (f, exit, why) in cases {
            assert_eq!(f.exit_code(), exit, "{f:?}: {why}");
        }
        for status in [404, 408, 410, 500, 502, 503, 504] {
            assert_eq!(F::Connect(C::HttpStatus(status)).exit_code(), 4, "{status}: a refused connection leaves no server");
        }
        // The CLI checks targets itself, with Rex's message.
        assert_eq!(check_cli_target("bad\nquery").unwrap_err(), r#"target "bad\nquery" contains a control character"#);
        assert_eq!(check_cli_target("bad\u{1b}query").unwrap_err(), r#"target "bad\x1bquery" contains a control character"#);
        assert_eq!(check_cli_target("bad\tquery").unwrap_err(), r#"target "bad\tquery" contains a control character"#);
        assert!(check_cli_target("dup-label").is_ok() && check_cli_target("").is_ok() && check_cli_target("café 2").is_ok());
    }

    #[test]
    fn block_host_resolves_in_a_fixed_order() {
        let node = |id: &str, label: &str, ep: &str, host: &str, alias: &str| HostCandidate {
            node_id: id.into(),
            label: Some(label.into()),
            endpoints: vec![ep.into()],
            host_id: Some(host.into()),
            legacy_alias: Some(alias.into()),
        };
        // gpu1 and gpu2 share an NFS home, so one host_id. A label equal to
        // another node's address loses to nothing earlier: label wins.
        let nodes = [
            node("n-1", "gpu1", "10.0.0.1:7297", "h-nfs", "gpu1.old"),
            node("n-2", "gpu2", "10.0.0.2:7297", "h-nfs", "gpu2.old"),
            node("n-3", "10.0.0.1:7297", "10.0.0.3:7297", "h-3", "box3"),
        ];
        let ok = |q: &str| resolve_block_host(q, &nodes).map(|n| n.0);
        assert_eq!(ok("n-2").unwrap(), "n-2", "node_id first");
        assert_eq!(ok("GPU1").unwrap(), "n-1", "label, ignoring case");
        assert_eq!(ok("10.0.0.1:7297").unwrap(), "n-3", "a label beats another node's address");
        assert_eq!(ok("10.0.0.2:7297").unwrap(), "n-2", "endpoint");
        assert_eq!(ok("gpu2.old").unwrap(), "n-2", "v2.0 alias");
        assert_eq!(ok("h-3").unwrap(), "n-3", "a host_id one node has");
        assert_eq!(resolve_block_host("h-nfs", &nodes).unwrap_err().code, ErrorCode::BadRequest, "shared host_id");
        assert_eq!(resolve_block_host("nowhere", &nodes).unwrap_err().code, ErrorCode::NotFound);
    }

    #[test]
    fn payloads_that_dont_parse_are_bad_request() {
        let s = SessionId::from_uuid(1);
        let bad = |r: Result<(), RpcError>| r.unwrap_err().code;
        // Missing required field (rex-api/session.set_block_label.txt).
        assert_eq!(bad(parse_payload::<SetBlockLabelRequest>(Some(&json!({"session_id": s.as_str()}))).map(|_| ())), ErrorCode::BadRequest);
        // Unknown enum values.
        let own = json!({"session_id": s.as_str(), "mode": "steal"});
        assert_eq!(bad(parse_payload::<OwnBlockRequest>(Some(&own)).map(|_| ())), ErrorCode::BadRequest);
        let state = json!({"session_id": s.as_str(), "layer_id": "layer:a", "state": "hidden"});
        assert_eq!(bad(parse_payload::<SetLayerStateRequest>(Some(&state)).map(|_| ())), ErrorCode::BadRequest);
        // Unknown field: client_id on client.set_label and client.undo_close.
        let label = json!({"label": "x", "client_id": "client:a"});
        assert_eq!(bad(parse_payload::<ClientSetLabelRequest>(Some(&label)).map(|_| ())), ErrorCode::BadRequest);
        assert_eq!(bad(parse_payload::<Empty>(Some(&json!({"client_id": "client:a"}))).map(|_| ())), ErrorCode::BadRequest);
        // Wrong type, and a negative timeout.
        let perform = |t: Value| json!({"client_id": "client:a", "action": "client.url.open", "timeout_ms": t});
        assert_eq!(bad(parse_payload::<ClientPerformRequest>(Some(&perform(json!(-1)))).map(|_| ())), ErrorCode::BadRequest);
        assert_eq!(bad(parse_payload::<ClientPerformRequest>(Some(&perform(json!("5")))).map(|_| ())), ErrorCode::BadRequest);
        let e = parse_payload::<ClientPerformRequest>(Some(&perform(json!(-1)))).unwrap_err();
        assert_eq!(e.status, 400);
        // A huge timeout parses and is clamped, as Rex does.
        let huge: ClientPerformRequest = parse_payload(Some(&perform(json!(10_000_000_000u64)))).unwrap();
        assert_eq!(huge.effective_timeout_ms(), PERFORM_TIMEOUT_MAX_MS);
        let default: ClientPerformRequest = parse_payload(Some(&json!({"client_id": "client:a", "action": "x"}))).unwrap();
        assert_eq!(default.effective_timeout_ms(), PERFORM_TIMEOUT_DEFAULT_MS);
        // No payload reads as {}.
        assert_eq!(parse_payload::<Empty>(None).unwrap(), Empty {});
    }

    #[test]
    fn cli_exit_codes_come_from_the_rest_error_code() {
        // The table in PROTOCOL_V2.md "Errors and CLI exit codes".
        let table = [
            ("bad_request", 400, 1),
            ("not_supported", 400, 1),
            ("revision_too_low", 400, 1),
            ("unauthorized", 401, 4),
            ("refused", 403, 1),
            ("not_found", 404, 1),
            ("method_not_found", 404, 3),
            ("session_not_found", 404, 1),
            ("conflict", 409, 1),
            ("client_unavailable", 409, 1),
            ("too_large", 413, 1),
            ("host_unreachable", 502, 4),
            ("timeout", 504, 1),
            ("internal", 500, 1),
        ];
        assert_eq!(table.len(), ErrorCode::ALL.len());
        for (name, status, exit) in table {
            let code: ErrorCode = serde_json::from_value(json!(name)).unwrap();
            assert_eq!(code.http_status(), status, "{name}");
            assert_eq!(code.cli_exit_code(), exit, "{name}");
            let body = serde_json::to_vec(&json!({"error": RpcError::new(code, "m")})).unwrap();
            assert_eq!(cli_exit_code_for_rest(status, &body), exit, "{name} over REST");
        }
        // Codes whose status alone gives a different level: only the code is right.
        for (name, status) in [("refused", 403), ("timeout", 504), ("not_found", 404)] {
            let body = serde_json::to_vec(&json!({"error": {"code": name, "message": "m", "status": status}})).unwrap();
            assert_ne!(cli_exit_code_for_rest(status, &body), cli_exit_code_for_status(status), "{name}");
        }
        // No code: fall back to the status.
        assert_eq!(cli_exit_code_for_rest(502, b"Bad Gateway"), 4);
        assert_eq!(cli_exit_code_for_rest(400, b"Bad Request"), 1, "a server answered: not a usage error");
        assert_eq!(cli_exit_code_for_rest(404, br#"{"ok":false,"error":"no such block"}"#), 3, "v2.0 string errors");
        // An auth layer's 401 or 403 exits 4 whatever code it carries
        // (rex-probe http_401_json_ls, http_403_json_ls, http_403_api_code_ls).
        for body in [
            &br#"{"error":{"code":"unauthenticated","message":"invalid token"}}"#[..],
            br#"{"error":{"code":"permission_denied","message":"access denied"}}"#,
            br#"{"error":{"code":"forbidden","message":"forbidden"}}"#,
            br#"{"error":{"code":"unauthorized","message":"m"}}"#,
            b"forbidden",
        ] {
            assert_eq!(cli_exit_code_for_rest(401, body), 4);
            assert_eq!(cli_exit_code_for_rest(403, body), 4);
        }
        assert_eq!(cli_exit_code_for_rest(500, br#"{"error":{"code":"quota_exceeded"}}"#), 1, "unknown code");
    }

    #[test]
    fn method_registry_matches_rex_ordering_rules() {
        let mut names = BTreeSet::new();
        for spec in METHODS {
            assert!(names.insert(spec.name), "duplicate method {}", spec.name);
        }
        // The 28 methods Rex runs in arrival order per connection (rex-cli-study/03 section 2.1).
        let rex_ordered: BTreeSet<&str> = [
            "block.close", "block.event", "client.action", "client.key", "client.undo_close", "focus_history.reverse",
            "session.close_layer", "session.close_window", "session.detach_block", "session.disown_block",
            "session.float_block", "session.focus_block", "session.focus_direction", "session.focus_next_pane",
            "session.focus_next_window", "session.focus_previous_pane", "session.focus_previous_window",
            "session.focus_window", "session.move_block", "session.move_window", "session.new_layer",
            "session.new_split", "session.new_window", "session.own_block", "session.set_layer_state",
            "session.swap_blocks", "session.transfer_window", "session.zoom_block",
        ]
        .into_iter()
        .collect();
        // Ground truth orders every method that changes the layout
        // (rex-api/client.key.txt), which adds these four.
        let layout_changes = [
            "session.resize_pane",
            "session.raise_layer",
            "session.lower_layer",
            "session.resize_layer",
            "session.set_block_config",
        ];
        let ordered: BTreeSet<&str> = METHODS.iter().filter(|m| m.ordered).map(|m| m.name).collect();
        let expected: BTreeSet<&str> = rex_ordered.iter().copied().chain(layout_changes).collect();
        assert_eq!(ordered, expected);
        assert_eq!(rest_path("session.view").as_deref(), Some("/api/v2/call/session.view"));
        assert_eq!(rest_path("data.connect"), None);
        assert_eq!(method("session.own_block").unwrap().attach, Attach::Joined);
        assert_eq!(method("server.config_reload").unwrap().access, Access::Local, "Rex: Local: true");
        let by = |a: Access| -> Vec<&str> { METHODS.iter().filter(|m| m.access == a).map(|m| m.name).collect() };
        assert_eq!(by(Access::Local), ["server.config_reload"]);
        assert_eq!(
            by(Access::Owner),
            [
                "server.stop",
                "server.pairing.open",
                "server.pairing.confirm",
                "server.pairing.reject",
                "server.pairing.close",
                "server.pairing.remove",
                "hosts.put",
                "hosts.remove",
            ]
        );
        // The share allowlist: join the shared session, read its view and
        // blocks, and stream and read the shared block.
        assert_eq!(
            by(Access::Share),
            ["session.view", "session.list_blocks", "session.attach", "session.bootstrap", "session.detach", "block.method", "data.connect"]
        );
        assert_eq!(SHARE_TERMINAL_METHODS, ["format"]);
        assert!(SHARE_TERMINAL_METHODS.iter().all(|m| TERMINAL_METHODS.contains(m)));
        let share = CallerKind::Share;
        for name in ["session.destroy", "session.new_window", "hosts.list", "block.close", "client.perform", "session.list"] {
            assert!(!method(name).unwrap().access.allows(share), "{name} is outside the share allowlist");
        }
        assert!(method("session.view").unwrap().access.allows(share));
        // Round 3: peer daemons get only the read-only server calls; their
        // block traffic uses the peer link's own calls.
        assert_eq!(by(Access::Federated), ["server.status", "server.version", "server.whoami"]);
        let node = CallerKind::Node;
        for spec in METHODS {
            assert_eq!(spec.access.allows(node), spec.access == Access::Federated, "{} for a peer daemon", spec.name);
        }
        // A CLI relayed from a remote block acts as a client, not an owner.
        let relayed = CallerKind::Relayed;
        assert!(method("session.destroy").unwrap().access.allows(relayed));
        assert!(method("session.view").unwrap().access.allows(relayed));
        assert!(!method("hosts.put").unwrap().access.allows(relayed) && !method("server.config_reload").unwrap().access.allows(relayed));
        assert!(!Access::Owner.allows(CallerKind::Node) && Access::Owner.allows(CallerKind::Token));
        assert!(!Access::Local.allows(CallerKind::Token) && Access::Local.allows(CallerKind::LocalSocket));
        assert!(!Access::Share.allows(CallerKind::Anonymous));
        assert!(method("session.nope").is_none());
        assert!(TERMINAL_METHODS.contains(&"format"));
    }

    #[test]
    fn golden_terminal_format_and_config_reload() {
        let all: TerminalFormatArgs = golden(
            r#"{"format": "vt", "trim": true, "unwrap": false, "max_bytes": 65536, "extra_charsets": true, "extra_cursor": true,
              "extra_hyperlink": true, "extra_keyboard": true, "extra_kitty_keyboard": true, "extra_modes": true,
              "extra_palette": true, "extra_protection": true, "extra_pwd": true, "extra_scrolling_region": true,
              "extra_style": true, "extra_tabstops": true}"#,
        );
        assert_eq!(all.max_bytes, Some(65536));
        let none: TerminalFormatArgs = golden("{}");
        assert_eq!(none.format, None, "format is optional and defaults to text");
        assert!(serde_json::from_str::<TerminalFormatArgs>(r#"{"extra_sixel": true}"#).is_err());
        golden::<TerminalFormatResult>(r#"{"content": "$ ls"}"#);
        let part: TerminalFormatResult = golden(r#"{"content": "abc", "eof": false, "id": 7, "total": 9000}"#);
        assert_eq!(part.id, Some(7));
        golden::<ConfigReloadResponse>(r#"{"generation": 2, "diagnostics": []}"#);
        assert!(serde_json::from_str::<ConfigReloadResponse>(r#"{"generation": 2}"#).is_err(), "diagnostics is required");
    }

    #[test]
    fn retained_v2_0_messages_coexist_with_v2_1_frames() {
        let v21_client = ["hello", "request"];
        let v21_server = ["welcome", "response", "event"];
        for t in RETAINED_V2_0_CLIENT_MESSAGES {
            assert!(!v21_client.contains(t), "{t}");
            assert!(!REMOVED_V2_0_CLIENT_MESSAGES.contains(t), "{t}");
        }
        for t in RETAINED_V2_0_SERVER_MESSAGES {
            assert!(!v21_server.contains(t), "{t}");
            assert!(!REMOVED_V2_0_SERVER_MESSAGES.contains(t), "{t}");
        }
        // Retained server messages still parse with the v2.0 types, and not as v2.1 frames.
        for raw in [
            r#"{"t":"term_input_ack","id":"a","sub_id":1,"client_seq":3,"ok":true,"deduped":true}"#,
            r#"{"t":"pong","ts":5}"#,
            r#"{"t":"geom","id":"a","cols":80,"rows":24}"#,
            r#"{"t":"err","id":"a","error":"missing block name"}"#,
        ] {
            assert!(serde_json::from_str::<crate::wire::ServerControl>(raw).is_ok(), "{raw}");
            assert!(serde_json::from_str::<ServerFrame>(raw).is_err(), "{raw}");
        }
        // The v2.0 unsolicited server hello is not a v2.1 frame.
        assert!(serde_json::from_str::<ServerFrame>(r#"{"t":"hello","proto":2,"client_id":"ws_1"}"#).is_err());
    }

    #[test]
    fn bytes_subprotocol_frames() {
        let ids = [bytes_frame::DATA, bytes_frame::END, bytes_frame::CREDIT];
        for id in ids {
            assert!(crate::wire::FrameType::from_u8(id).is_none(), "0x{id:02x} collides with a v2.0 frame type");
        }
        assert!(bytes_frame::INITIAL_CREDIT >= bytes_frame::MAX_CHUNK as u64);
        golden::<BytesEnd>(r#"{"ok": true}"#);
        let e: BytesEnd = golden(r#"{"ok": false, "error": {"code": "not_found", "message": "ticket expired", "status": 404}}"#);
        assert_eq!(e.error.unwrap().code, ErrorCode::NotFound);
    }

    #[test]
    fn terminal_event_catalog_covers_rex() {
        // The 15 terminal events of rex-cli-study/03 section 3.2.
        let rex = [
            "bell", "child_exited", "clipboard_written", "desktop_notification", "ports_changed", "process_changed",
            "program_resume_changed", "program_status_changed", "program_status_removed", "progress_report",
            "pwd_changed", "selection_copied", "size_changed", "title_changed", "url_clicked",
        ];
        let names: Vec<_> = TERMINAL_EVENTS.iter().map(|e| e.name).collect();
        let mut sorted = names.clone();
        sorted.sort_unstable();
        assert_eq!(names, sorted);
        for r in rex {
            assert!(TERMINAL_EVENTS.iter().any(|e| e.name == r && e.rex), "{r}");
        }
        let kore_only: Vec<_> = TERMINAL_EVENTS.iter().filter(|e| !e.rex).map(|e| e.name).collect();
        assert_eq!(kore_only, ["semantic_prompt"]);
        // The methods the describe files say to follow with an event have it.
        for followed in ["ports_changed", "clipboard_written"] {
            assert!(TERMINAL_EVENTS.iter().any(|e| e.name == followed && e.supported), "{followed}");
        }
    }

    // --- IDs ----------------------------------------------------------------

    #[test]
    fn ids_parse_short_and_suffix() {
        let id = "block:01a282c8-f4f3-71a5-97c8-95bb9ec0ad03";
        assert_eq!(BlockId::parse(id).unwrap().short(), "c0ad03");
        assert!(BlockId::parse("block:abcd1234").is_ok(), "pre-v2.1 IDs stay valid");
        assert!(matches!(BlockId::parse("window:abcd1234"), Err(IdError::WrongKind { .. })));
        assert!(matches!(BlockId::parse("block:<uuid>"), Err(IdError::BadBody(_))));
        assert!(matches!(BlockId::parse("abcd1234"), Err(IdError::NoPrefix(_))));
        assert!(BlockId::parse("block:01A282C8-F4F3-71A5-97C8-95BB9EC0AD03").is_err(), "IDs are lowercase");
        assert!(id_matches_suffix(id, "ad03"));
        assert!(id_matches_suffix(id, "9EC0AD03"));
        assert!(!id_matches_suffix(id, "d03"), "suffix queries need at least 4 digits");
        assert!(!is_id_suffix_query("shell"));
        assert_eq!(IdKind::of("split:x"), Some(IdKind::Split));
        let v7 = uuid_v7(1_797_612_000_000, 0x0123_4567_89ab_cdef_0123_4567_89ab_cdef);
        let minted = SessionId::from_uuid(v7);
        assert!(minted.is_well_formed());
        assert_eq!(&minted.as_str()["session:".len() + 14..][..1], "7", "version nibble");
        assert!(uuid_v7(2, 0) > uuid_v7(1, u128::MAX), "v7 IDs sort by time");
        assert_eq!(default_label("Window", "window:01234567-89ab-cdef-0123-456789abcdef"), "Window 89abcdef");
        assert_eq!(roundtrip(&minted), json!(minted.as_str()));
        roundtrip(&AnyId::from("split:x"));
        roundtrip(&HostEntryId::from_uuid(1));
    }

    #[test]
    fn labels_and_layout_validation() {
        assert_eq!(validate_label("  work ", LABEL_MAX_CHARS).unwrap(), "work");
        assert!(validate_label("a\tb", LABEL_MAX_CHARS).is_err());
        assert!(validate_label(&"x".repeat(129), LABEL_MAX_CHARS).is_err());
        let bad = LayoutSpec::Split(Box::new(SplitSpec {
            direction: SplitDirection::Vertical,
            before: LayoutSpec::block("kore.terminal.shell"),
            after: LayoutSpec::block(""),
            ratio: Some(1.0),
        }));
        assert!(bad.validate().is_err());
        roundtrip(&bad);
        assert!(serde_json::from_str::<LayoutSpec>(r#"{"block": {"flavor": "f"}, "split": null}"#).is_err());
        assert!(serde_json::from_str::<LayoutSpec>(r#"{"pane": {}}"#).is_err());
        let remote: LayoutSpec = serde_json::from_str(r#"{"block": {"flavor": "kore.terminal.shell", "host": "gpu-box"}}"#).unwrap();
        assert_eq!(remote.blocks()[0].host.as_deref(), Some("gpu-box"));
    }

    // --- store, projection, invariants, migration ----------------------------

    fn sample_store() -> ObjectModelStore {
        let s = SessionId::from_uuid(100);
        let w = WindowId::from_uuid(200);
        let tree = TreeNode::Split {
            split_id: SplitId::from_uuid(300),
            direction: SplitDirection::Horizontal,
            ratio: 0.5,
            before: Box::new(TreeNode::Block { block_id: b(1) }),
            after: Box::new(TreeNode::Split {
                split_id: SplitId::from_uuid(301),
                direction: SplitDirection::Vertical,
                ratio: 0.25,
                before: Box::new(TreeNode::Block { block_id: b(2) }),
                after: Box::new(TreeNode::Block { block_id: b(3) }),
            }),
        };
        let block = |n: u128, host: &str| BlockEntity {
            block_id: b(n),
            session_id: s.clone(),
            label: format!("b{n}"),
            creator_name: TERMINAL_CREATOR.into(),
            flavor: TERMINAL_SHELL_FLAVOR.into(),
            host_id: host.into(),
            node_id: Some(if host == "h-local" { "n-local" } else { "n-gpu" }.into()),
            legacy_node_ip: None,
            options: None,
            panel_config: None,
            created_at_ms: n as u64,
            last_exit: None,
        };
        ObjectModelStore {
            schema: STORE_SCHEMA_VERSION,
            host_id: "h-local".into(),
            node_id: "n-local".into(),
            sessions: vec![SessionEntity {
                session_id: s.clone(),
                label: "work".into(),
                auto_label: "quiet-meadow".into(),
                revision: 5,
                active_window_id: Some(w.clone()),
                windows: vec![WindowEntity {
                    window_id: w,
                    label: "editor".into(),
                    layers: vec![
                        LayerEntity {
                            layer_id: LayerId::from_uuid(400),
                            kind: LayerKind::Tiled,
                            bounds: FULL_RECT,
                            state: None,
                            root: Some(tree),
                            last_focused_block_id: Some(b(2)),
                        },
                        LayerEntity {
                            layer_id: LayerId::from_uuid(401),
                            kind: LayerKind::Floating,
                            bounds: [0.1, 0.1, 0.5, 0.5],
                            state: Some(LayerState::Minimized),
                            root: Some(TreeNode::Block { block_id: b(4) }),
                            last_focused_block_id: None,
                        },
                    ],
                    focused_block_id: Some(b(2)),
                    tiled_zoomed_block_id: Some(b(2)),
                    zoomed_block_id: Some(b(2)),
                    layer_focus_order: vec![LayerId::from_uuid(400)],
                }],
                detached_block_ids: vec![b(5)],
            }],
            blocks: vec![block(1, "h-local"), block(2, "h-gpu"), block(3, "h-local"), block(4, "h-local"), block(5, "h-local")],
        }
    }

    #[test]
    fn store_roundtrips_and_holds_invariants() {
        let store = sample_store();
        store.check_invariants().unwrap();
        roundtrip(&store);
        let mut restored = store.clone();
        restored.restore_revisions();
        assert_eq!(restored.sessions[0].revision, 5 + REVISION_RESTORE_JUMP);

        let mut twice = store.clone();
        twice.sessions[0].detached_block_ids.push(b(1));
        assert!(twice.check_invariants().unwrap_err().contains("both placed and detached"));

        let mut orphan = store.clone();
        orphan.sessions[0].detached_block_ids.clear();
        assert!(orphan.check_invariants().unwrap_err().contains("neither placed nor detached"));

        let mut zoom = store.clone();
        zoom.sessions[0].windows[0].zoomed_block_id = Some(b(1));
        assert!(zoom.check_invariants().is_err());

        // A tiled block can be zoomed only as the tiled zoom.
        let mut tiled = store.clone();
        let w = &mut tiled.sessions[0].windows[0];
        (w.focused_block_id, w.zoomed_block_id, w.tiled_zoomed_block_id) = (Some(b(1)), Some(b(1)), None);
        assert!(tiled.check_invariants().unwrap_err().contains("not the tiled zoom"));

        // Focus never rests in a minimized layer.
        let mut minimized = store.clone();
        let w = &mut minimized.sessions[0].windows[0];
        (w.focused_block_id, w.zoomed_block_id) = (Some(b(4)), None);
        assert!(minimized.check_invariants().unwrap_err().contains("minimized layer"));
        // A floating zoom is fine once its layer is normal.
        let w = &mut minimized.sessions[0].windows[0];
        w.layers[1].state = None;
        w.zoomed_block_id = Some(b(4));
        minimized.check_invariants().unwrap();

        let mut hidden = store.clone();
        hidden.sessions[0].windows[0].layers[0].root = None;
        hidden.sessions[0].windows[0].focused_block_id = Some(b(4));
        hidden.sessions[0].windows[0].zoomed_block_id = None;
        hidden.sessions[0].windows[0].tiled_zoomed_block_id = None;
        hidden.sessions[0].detached_block_ids.extend([b(1), b(2), b(3)]);
        hidden.sessions[0].detached_block_ids.sort();
        assert!(hidden.check_invariants().unwrap_err().contains("visible block"));

        let mut ratio = store;
        if let Some(TreeNode::Split { ratio: r, .. }) = &mut ratio.sessions[0].windows[0].layers[0].root {
            *r = 0.0;
        }
        assert!(ratio.check_invariants().unwrap_err().contains("ratio"));
    }

    #[test]
    fn restore_persists_jumped_revisions_before_serving() {
        // Persisted R = 100.
        let mut on_disk = sample_store();
        on_disk.sessions[0].revision = 100;
        let mut writes = Vec::new();
        // Boot 1: the jump is written back before the store is served.
        let restored = on_disk.clone().restore();
        assert_eq!(restored.store().sessions[0].revision, 100 + REVISION_RESTORE_JUMP);
        let mut live = restored
            .persist(|s| {
                writes.push(s.sessions[0].revision);
                Ok::<_, ()>(())
            })
            .unwrap();
        assert_eq!(writes, [1124]);
        on_disk = live.clone();
        // Clients see 1125..=1300: under the background threshold, so no write.
        let mut flush = FlushTracker::default();
        for _ in 0..176 {
            live.sessions[0].revision += 1;
            assert_eq!(flush.record(StoreChange::Revision), FlushAction::None);
        }
        let client_holds = live.sessions[0].revision;
        assert_eq!(client_holds, 1300);
        // Crash, then boot 2 restores from disk (1124), not from 100.
        let live2 = on_disk.restore().persist(|_| Ok::<_, ()>(())).unwrap();
        assert!(live2.sessions[0].revision > client_holds, "a restart never reuses a revision");
        // A failed write-back refuses to serve.
        assert_eq!(sample_store().restore().persist(|_| Err("disk full")).unwrap_err(), "disk full");
    }

    #[test]
    fn remove_block_collapses_layout_and_keeps_invariants() {
        let mut store = sample_store();
        // b(2) is focused and zoomed; removing it collapses split 301.
        let r = store.remove_block(&b(2)).unwrap();
        store.check_invariants().unwrap();
        assert_eq!(r.revision, Some(6));
        assert!(!r.window_closed);
        let w = &store.sessions[0].windows[0];
        assert_eq!(w.tiled_zoomed_block_id, None);
        assert_eq!(w.zoomed_block_id, None);
        assert_eq!(w.focused_block_id, Some(b(1)));
        let TreeNode::Split { after, .. } = w.layers[0].root.as_ref().unwrap() else { panic!() };
        assert_eq!(**after, TreeNode::Block { block_id: b(3) });
        // A detached block leaves without a revision.
        let r = store.remove_block(&b(5)).unwrap();
        assert_eq!((r.window_id, r.revision), (None, None));
        // Removing the last tiled blocks restores the minimized floating layer.
        store.remove_block(&b(1)).unwrap();
        store.remove_block(&b(3)).unwrap();
        store.check_invariants().unwrap();
        let w = &store.sessions[0].windows[0];
        assert_eq!(w.layers[1].state, None);
        assert_eq!(w.focused_block_id, Some(b(4)));
        // The last block closes the window and the session has none active.
        let r = store.remove_block(&b(4)).unwrap();
        assert!(r.window_closed);
        store.check_invariants().unwrap();
        assert!(store.sessions[0].windows.is_empty());
        assert_eq!(store.sessions[0].active_window_id, None);
        assert!(store.remove_block(&b(4)).is_none());
    }

    #[test]
    fn remove_block_returns_focus_to_the_tiled_zoom_and_zooms_it() {
        // Focus is in a normal floating layer while b(2) stays the tiled zoom.
        let mut store = sample_store();
        let w = &mut store.sessions[0].windows[0];
        w.layers[1].state = None;
        w.focused_block_id = Some(b(4));
        w.zoomed_block_id = None;
        w.layer_focus_order = vec![LayerId::from_uuid(400), LayerId::from_uuid(401)];
        store.check_invariants().unwrap();
        // The floating layer's last block exits: focus goes back to b(2).
        store.remove_block(&b(4)).unwrap();
        store.check_invariants().unwrap();
        let w = &store.sessions[0].windows[0];
        assert_eq!(w.focused_block_id, Some(b(2)));
        assert_eq!(w.tiled_zoomed_block_id, Some(b(2)));
        assert_eq!(w.zoomed_block_id, Some(b(2)), "focus on the tiled zoom makes it zoomed_block_id again");
        assert_eq!(w.layers.len(), 1, "the empty floating layer is removed");

        // A floating zoom ends when its block goes and focus lands elsewhere.
        let mut store = sample_store();
        let w = &mut store.sessions[0].windows[0];
        w.layers[1].state = None;
        w.tiled_zoomed_block_id = None;
        (w.focused_block_id, w.zoomed_block_id) = (Some(b(4)), Some(b(4)));
        w.layer_focus_order = vec![LayerId::from_uuid(400), LayerId::from_uuid(401)];
        store.check_invariants().unwrap();
        store.remove_block(&b(4)).unwrap();
        store.check_invariants().unwrap();
        let w = &store.sessions[0].windows[0];
        assert_eq!((w.focused_block_id.clone(), w.zoomed_block_id.clone()), (Some(b(2)), None));
    }

    #[test]
    fn boot_reconciliation_keeps_live_dormant_and_reaps_unknown() {
        let store = sample_store();
        let here = Some(NodeId::from("n-local"));
        let hub = NodeId::from("n-hub");
        // b(2) runs on another node; b(1) is live, b(3) has a checkpoint, b(4)
        // and b(5) are gone, b(9) is a live shim the store doesn't name and
        // b(8) a stray checkpoint, both homed here. b(10) (pre-v2.1, no home)
        // counts as this node's. b(11) and b(12) run here for blocks whose
        // home is another daemon, the hub.
        let local: BTreeMap<BlockId, LocalPty> = [
            (b(1), LocalPty::Live { home: here.clone() }),
            (b(3), LocalPty::Checkpoint { home: here.clone() }),
            (b(9), LocalPty::Live { home: here.clone() }),
            (b(8), LocalPty::Checkpoint { home: here }),
            (b(10), LocalPty::Live { home: None }),
            (b(11), LocalPty::Live { home: Some(hub.clone()) }),
            (b(12), LocalPty::Checkpoint { home: Some(hub.clone()) }),
        ]
        .into();
        let before = store.sessions[0].revision;
        let pending = store.reconcile_boot(&local);
        let (r, store) = (pending.plan(), pending.store());
        store.check_invariants().unwrap();
        assert_eq!(r.dormant(), [b(3)]);
        assert_eq!(r.reap(), [b(9), b(10)], "an unknown live PTY homed here is hung up");
        assert_eq!(r.delete_checkpoints(), [b(8)], "an unknown checkpoint homed here is deleted");
        assert_eq!(r.foreign(), [(b(11), hub.clone()), (b(12), hub)], "PTYs homed elsewhere wait for their home's list");
        let removed: Vec<_> = r.removed().iter().map(|x| x.window_id.is_some()).collect();
        assert_eq!(removed, [true, false], "b(4) was placed, b(5) detached");
        assert!(store.block(&b(2)).is_some(), "remote blocks are left to their node");
        assert_eq!(store.sessions[0].revision, before + 1);
        // Then apply, restore, and write back once.
        let mut local = local;
        let live = pending.applied(&mut local).persist_restored(|_| Ok::<_, ()>(())).unwrap();
        assert_eq!(live.store().sessions[0].revision, before + 1 + REVISION_RESTORE_JUMP);
        assert!(!local.contains_key(&b(9)) && !local.contains_key(&b(8)), "applied reaps leave the PTY map");
    }

    #[test]
    fn a_kept_exited_block_stays_exited_across_a_restart() {
        let mut store = sample_store();
        store.blocks.iter_mut().find(|e| e.block_id == b(1)).unwrap().last_exit = Some(LastExit { exit_code: 2, error: None });
        roundtrip(&store);
        // Its shim's child is dead, so the scan finds only the checkpoint.
        let local: BTreeMap<BlockId, LocalPty> = [
            (b(1), LocalPty::Checkpoint { home: None }),
            (b(3), LocalPty::Live { home: None }),
            (b(4), LocalPty::Live { home: None }),
            (b(5), LocalPty::Live { home: None }),
        ]
        .into();
        let pending = store.reconcile_boot(&local);
        let r = pending.plan();
        assert_eq!(r.exited(), [b(1)]);
        assert!(r.dormant().is_empty(), "never dormant: input to it is still discarded");
        assert!(r.removed().is_empty());
        // Even with the checkpoint gone it stays, exited, in its place.
        let mut store = sample_store();
        store.blocks.iter_mut().find(|e| e.block_id == b(1)).unwrap().last_exit = Some(LastExit { exit_code: 0, error: None });
        let pending = store.reconcile_boot(&BTreeMap::new());
        assert_eq!(pending.plan().exited(), [b(1)]);
        assert!(pending.store().block(&b(1)).is_some());
    }

    #[test]
    fn flush_tracker_counts_revisions_across_sessions() {
        let mut f = FlushTracker::default();
        assert_eq!(f.record(StoreChange::Unrevisioned), FlushAction::Sync, "destroy, new_block, move: write at once");
        // Two sessions take turns; the count is the total.
        for i in 1..REVISION_FLUSH_EVERY {
            assert_eq!(f.record(StoreChange::Revision), FlushAction::None, "revision {i}");
        }
        assert_eq!(f.record(StoreChange::Revision), FlushAction::Background);
        let t = f.begin_write();
        // While the write runs, no second background write is asked for.
        assert_eq!(f.record(StoreChange::Revision), FlushAction::None);
        f.finish_write(t);
        assert_eq!(f.unwritten(), 1, "the revision raised during the write is still unwritten");
        // A write that never finishes: the tracker forces a synchronous write
        // before the unwritten count could reach the restore jump.
        let stuck = f.begin_write();
        f.abandon_write(stuck);
        let mut last = FlushAction::None;
        while f.unwritten() < REVISION_RESTORE_JUMP - 1 {
            last = f.record(StoreChange::Revision);
        }
        assert_eq!(last, FlushAction::Sync);
        assert!(f.unwritten() < REVISION_RESTORE_JUMP);
    }

    #[test]
    fn a_stale_background_write_never_renames_over_a_newer_sync_write() {
        // Round 3 finding 4 and agy's second condition: a background write
        // captured at 512 is still writing when a synchronous write (an
        // undo hold) captures 513 and renames first. One writer lock and
        // the capture generation drop the older rename.
        let mut f = FlushTracker::default();
        let mut disk = StoreFile::default();
        let mut last = FlushAction::None;
        for _ in 0..REVISION_FLUSH_EVERY {
            last = f.record(StoreChange::Revision);
        }
        assert_eq!(last, FlushAction::Background);
        let bg = f.begin_write();
        let mut file_state = 0u64; // the revision count the file holds
        // The sync change, on a copy, as FlushAction::Sync prescribes.
        let mut copy = f;
        assert_eq!(copy.record(StoreChange::SyncRevision), FlushAction::Sync);
        let sync = copy.begin_write();
        assert!(disk.may_rename(&sync));
        disk.renamed(&sync);
        file_state = file_state.max(513);
        copy.finish_write(sync);
        f = copy;
        // The background write reaches the writer lock last: refused.
        assert!(!disk.may_rename(&bg), "an older capture never replaces a newer file");
        f.superseded(bg);
        assert_eq!(file_state, 513);
        assert_eq!(f.unwritten(), 0, "and the tracker agrees with the disk");
        // In the other order both renames happen, oldest first.
        let mut f = FlushTracker::default();
        let mut disk = StoreFile::default();
        let bg = f.begin_write();
        let mut copy = f;
        copy.record(StoreChange::SyncRevision);
        let sync = copy.begin_write();
        assert!(disk.may_rename(&bg));
        disk.renamed(&bg);
        copy.finish_write(bg);
        assert!(disk.may_rename(&sync));
        disk.renamed(&sync);
        copy.finish_write(sync);
        assert_eq!(copy.unwritten(), 0);
        // Two unrevisioned sync writes still get distinct generations.
        let mut f = FlushTracker::default();
        let mut disk = StoreFile::default();
        let a = f.begin_write();
        let b2 = f.begin_write();
        disk.renamed(&b2);
        assert!(!disk.may_rename(&a));
    }

    #[test]
    fn a_sync_change_is_written_only_through_a_ticket() {
        // Round 3: the documented sequence drops the count; without it the
        // change stays unwritten, so every later revision would be Sync.
        let mut f = FlushTracker::default();
        assert_eq!(f.record(StoreChange::SyncRevision), FlushAction::Sync);
        assert_eq!(f.unwritten(), 1, "recorded, not yet written");
        let t = f.begin_write();
        f.finish_write(t);
        assert_eq!(f.unwritten(), 0);
    }

    #[test]
    fn undo_holds_are_written_synchronously_and_a_failed_sync_write_rolls_back() {
        // block.close with undoable on a placed block: the held block leaves
        // the store and the revision rises, and the write is synchronous.
        let mut store = sample_store();
        let mut flush = FlushTracker::default();
        assert_eq!(flush.record(StoreChange::Revision), FlushAction::None);
        let (store_before, flush_before) = (store.clone(), flush);
        let mut next = store.clone();
        let mut next_flush = flush;
        next.remove_block(&b(3)).unwrap();
        assert_eq!(next_flush.record(StoreChange::SyncRevision), FlushAction::Sync);
        assert_eq!(next_flush.unwritten(), 2);
        // The write succeeds: swap both in.
        let t = next_flush.begin_write();
        next_flush.finish_write(t);
        (store, flush) = (next, next_flush);
        assert!(store.block(&b(3)).is_none(), "a crash now can't bring the held block back");
        assert_eq!(flush.unwritten(), 0);
        // A failed sync write: the copy is dropped, the old state stays.
        let mut next = store.clone();
        let mut next_flush = flush;
        next.remove_block(&b(1)).unwrap();
        assert_eq!(next_flush.record(StoreChange::SyncRevision), FlushAction::Sync);
        let t = next_flush.begin_write();
        next_flush.abandon_write(t);
        drop(next);
        assert!(store.block(&b(1)).is_some(), "the change never happened");
        assert_eq!(flush.unwritten(), 0);
        assert_ne!(store, store_before);
        assert_ne!(flush, flush_before);
    }

    #[test]
    fn projection_builds_the_view_rex_describes() {
        let store = sample_store();
        let view = store.sessions[0].view(&|id| {
            let e = store.block(id).unwrap();
            BlockView {
                block_id: id.clone(),
                label: e.label.clone(),
                creator_name: e.creator_name.clone(),
                flavor: e.flavor.clone(),
                host_id: e.host_id.clone(),
                owner: None,
                reachable: None,
                node_id: None,
                panel_config: e.panel_config.clone(),
            }
        });
        roundtrip(&view);
        let w = &view.windows[0];
        let order: Vec<_> = w.layers[0].blocks.iter().map(|b| b.label.as_str()).collect();
        assert_eq!(order, ["b1", "b2", "b3"], "blocks in layout order");
        let root = w.layers[0].layout.as_ref().unwrap();
        let after = &root.split.as_ref().unwrap().after;
        assert_eq!(after.rect, [0.5, 0.0, 0.5, 1.0]);
        let inner = after.split.as_ref().unwrap();
        assert_eq!(inner.before.rect, [0.5, 0.0, 0.5, 0.25]);
        assert_eq!(inner.after.rect, [0.5, 0.25, 0.5, 0.75]);
        assert_eq!(w.layers[1].state, Some(LayerState::Minimized));
        assert_eq!(w.layers[1].layout.as_ref().unwrap().rect, [0.1, 0.1, 0.5, 0.5]);
        assert_eq!(store.sessions[0].window_ordinal(&w.window_id), Some(1));
        assert_eq!(store.sessions[0].window_of(&b(4)).unwrap().window_id, w.window_id);
        assert!(store.sessions[0].window_of(&b(5)).is_none(), "detached blocks are in no window");
        let json = serde_json::to_value(&view).unwrap();
        assert!(json["windows"][0]["layers"][0].get("state").is_none(), "normal state is left out");
    }

    #[test]
    fn view_reading_is_lenient_about_unknown_values() {
        let v: LayerView = serde_json::from_str(
            r#"{"layer_id": "layer:a", "kind": "sidecar", "bounds": [0, 0, 1, 1], "state": "shaded",
               "layout": {"rect": [0, 0, 1, 1], "split": {"split_id": "split:a", "direction": "diagonal", "ratio": 0.5,
                 "before": {"rect": [0, 0, 0.5, 1], "block_id": "block:a"}, "after": {"rect": [0.5, 0, 0.5, 1], "block_id": "block:b"}}},
               "blocks": null}"#,
        )
        .unwrap();
        assert_eq!(v.kind, LayerKind::Floating);
        assert_eq!(v.state, None);
        assert_eq!(v.layout.unwrap().split.unwrap().direction, SplitDirection::Horizontal);
        assert!(v.blocks.is_empty());
    }

    fn migrate(
        old: Option<&Value>,
        blocks: &[LegacyBlock],
        peer_nodes: &BTreeMap<String, NodeId>,
        peers_pending: bool,
        mint: &mut dyn FnMut() -> u128,
    ) -> Result<Migration, MigrationError> {
        let (host_id, node_id) = (HostId::from("h-local"), NodeId::from("n-local"));
        let input = MigrationInput { host_id: &host_id, node_id: &node_id, blocks, peer_nodes, peers_pending, session_label: "default" };
        migrate_layout_tree(old, input, mint)
    }

    #[test]
    fn migrates_v2_0_layout_tree() {
        let old = json!({
            "revision": 17,
            "root": {"type": "split", "id": "sp-3", "dir": "row", "ratio": 0.6,
                "a": {"type": "leaf", "block_id": "block:aaaa0001"},
                "b": {"type": "split", "id": "sp-4", "dir": "col", "ratio": 0.5,
                    "a": {"type": "leaf", "block_id": "block:aaaa0002"},
                    "b": {"type": "leaf", "block_id": "block:gone0000"}}},
            "focused_block": "block:aaaa0002",
            "zoomed_block": "block:aaaa0002"
        });
        let legacy = |id: &str, node: &str| LegacyBlock {
            block_id: BlockId::new(id),
            label: id.trim_start_matches("block:").into(),
            host_id: if node == "n-local" { "h-local" } else { "h-gpu" }.into(),
            node_id: node.into(),
            created_at_ms: 1,
        };
        let blocks = [
            legacy("block:aaaa0002", "n-gpu"),
            legacy("block:aaaa0001", "n-local"),
            legacy("block:aaaa0003", "n-local"),
            // A remote block the tree doesn't place stays with its own node.
            legacy("block:bbbb0001", "n-gpu"),
            // The same 8-hex ID on two nodes.
            legacy("block:cccc0001", "n-gpu"),
            legacy("block:cccc0001", "n-local"),
        ];
        let mut n = 0u128;
        let mut mint = || {
            n += 1;
            uuid_v7(1_797_612_000_000, n)
        };
        let m = migrate(Some(&old), &blocks, &BTreeMap::new(), false, &mut mint).unwrap();
        let store = &m.store;
        store.check_invariants().unwrap();
        roundtrip(store);
        let s = &store.sessions[0];
        assert_eq!(s.revision, 17 + REVISION_RESTORE_JUMP);
        let w = &s.windows[0];
        assert_eq!(s.active_window_id.as_ref(), Some(&w.window_id));
        assert_eq!(w.focused_block_id, Some(BlockId::new("block:aaaa0002")));
        assert_eq!(w.tiled_zoomed_block_id, w.zoomed_block_id, "focus is on the zoomed block");
        // With every peer answered, the unknown leaf is dropped and its split collapses.
        assert!(m.unresolved.is_empty());
        let TreeNode::Split { direction, ratio, before, after, .. } = w.layers[0].root.as_ref().unwrap() else { panic!() };
        assert_eq!((*direction, *ratio), (SplitDirection::Horizontal, 0.6));
        assert_eq!(**before, TreeNode::Block { block_id: BlockId::new("block:aaaa0001") });
        assert_eq!(**after, TreeNode::Block { block_id: BlockId::new("block:aaaa0002") });
        assert_eq!(s.detached_block_ids, [BlockId::new("block:aaaa0003"), BlockId::new("block:cccc0001")]);
        let remote = store.block(&BlockId::new("block:aaaa0002")).unwrap();
        assert_eq!((remote.host_id.0.as_str(), remote.node_id.clone()), ("h-gpu", Some(NodeId::from("n-gpu"))));
        assert!(store.block(&BlockId::new("block:bbbb0001")).is_none());
        assert_eq!(m.collisions, [BlockId::new("block:cccc0001")]);
        assert!(store.is_local(store.block(&BlockId::new("block:cccc0001")).unwrap()), "the local block keeps a colliding ID");

        // A peer that is down: its leaf is kept, unreachable, with no node.
        let m = migrate(Some(&old), &blocks, &BTreeMap::new(), true, &mut mint).unwrap();
        m.store.check_invariants().unwrap();
        assert_eq!(m.unresolved, [BlockId::new("block:gone0000")]);
        let kept = m.store.block(&BlockId::new("block:gone0000")).unwrap();
        assert_eq!(kept.node_id, None);
        assert!(kept.host_id.is_empty());
        assert!(m.store.sessions[0].windows[0].block_ids().contains(&&kept.block_id));

        let empty = migrate(None, &blocks[2..3], &BTreeMap::new(), false, &mut mint).unwrap();
        empty.store.check_invariants().unwrap();
        assert!(empty.store.sessions[0].windows.is_empty());
        assert_eq!(empty.store.sessions[0].revision, REVISION_RESTORE_JUMP);
        assert!(migrate(Some(&json!({"root": {"type": "tab"}})), &[], &BTreeMap::new(), false, &mut mint).is_err());
    }

    #[test]
    fn migration_follows_remote_blocks() {
        // Round 3 finding 8: main's LayoutTree.remote_blocks marks remote
        // leaves. A colliding 8-hex ID goes to the remote block the leaf
        // names; a known-remote leaf whose peer is down stays bound to it.
        let old = json!({
            "revision": 3,
            "root": {"type": "split", "id": "sp-1", "dir": "row", "ratio": 0.5,
                "a": {"type": "leaf", "block_id": "block:abcd1234"},
                "b": {"type": "split", "id": "sp-2", "dir": "col", "ratio": 0.5,
                    "a": {"type": "leaf", "block_id": "block:aaaa0001"},
                    "b": {"type": "leaf", "block_id": "block:dddd0001"}}},
            "focused_block": "block:abcd1234",
            "remote_blocks": {"block:abcd1234": "10.0.0.2", "block:dddd0001": "10.0.0.3"}
        });
        let legacy = |id: &str, label: &str, host: &str, node: &str| LegacyBlock {
            block_id: BlockId::new(id),
            label: label.into(),
            host_id: host.into(),
            node_id: node.into(),
            created_at_ms: 1,
        };
        let blocks = [
            legacy("block:abcd1234", "local", "h-local", "n-local"),
            legacy("block:abcd1234", "remote", "h-peer", "n-peer"),
            legacy("block:aaaa0001", "mine", "h-local", "n-local"),
        ];
        let peers: BTreeMap<String, NodeId> = [("10.0.0.2".to_string(), NodeId::from("n-peer"))].into();
        let mut n = 0u128;
        let mut mint = || {
            n += 1;
            uuid_v7(1_797_612_000_000, n)
        };
        // No peer pending: without remote_blocks the down peer's leaf would be dropped.
        let m = migrate(Some(&old), &blocks, &peers, false, &mut mint).unwrap();
        m.store.check_invariants().unwrap();
        roundtrip(&m.store);
        let id = BlockId::new("block:abcd1234");
        let placed = m.store.block(&id).unwrap();
        assert_eq!((placed.label.as_str(), placed.node_id.as_ref().map(|n| n.0.as_str())), ("remote", Some("n-peer")), "the leaf keeps the remote block");
        assert_eq!(m.collisions, std::slice::from_ref(&id));
        // The local block that lost the ID keeps running under a fresh one, detached.
        let [(old_id, new_id)] = m.renamed.as_slice() else { panic!("{:?}", m.renamed) };
        assert_eq!(old_id, &id);
        let moved = m.store.block(new_id).unwrap();
        assert!(m.store.is_local(moved) && moved.label == "local");
        assert!(m.store.sessions[0].detached_block_ids.contains(new_id));
        // The down peer's leaf is kept, bound to its node_ip until its node_id is learned.
        let down = m.store.block(&BlockId::new("block:dddd0001")).unwrap();
        assert_eq!((down.node_id.as_ref(), down.legacy_node_ip.as_deref()), (None, Some("10.0.0.3")));
        assert!(m.unresolved.contains(&down.block_id));
        assert!(m.store.sessions[0].windows[0].block_ids().contains(&&down.block_id));
        // A known peer that didn't report its leaf: bound by node_id, and
        // boot step 5 closes it if the peer doesn't run it.
        let peers2: BTreeMap<String, NodeId> = [("10.0.0.2".into(), "n-peer".into()), ("10.0.0.3".into(), "n-gpu".into())].into();
        let m = migrate(Some(&old), &blocks, &peers2, false, &mut mint).unwrap();
        let bound = m.store.block(&BlockId::new("block:dddd0001")).unwrap();
        assert_eq!((bound.node_id.as_ref().map(|n| n.0.as_str()), bound.legacy_node_ip.as_ref()), (Some("n-gpu"), None));
        assert!(m.store.home_list_for(&"n-gpu".into(), []).contains(&bound.block_id));
        // Without remote_blocks, the local block keeps a colliding ID, as before.
        let mut plain = old.clone();
        plain.as_object_mut().unwrap().remove("remote_blocks");
        let m = migrate(Some(&plain), &blocks, &peers, false, &mut mint).unwrap();
        assert!(m.store.is_local(m.store.block(&id).unwrap()) && m.renamed.is_empty());
    }

    /// Boot steps 3 and 4, acknowledged: the only way to a [`BootedStore`].
    fn boot(store: ObjectModelStore, local: &mut BTreeMap<BlockId, LocalPty>) -> (BootedStore, BootReconciliation) {
        let pending = store.reconcile_boot(local);
        let plan = pending.plan().clone();
        (pending.applied(local), plan)
    }

    #[test]
    fn give_ups_and_flapping_links_never_reap_a_remote_pty() {
        let hub = NodeId::from("n-hub");
        // Round 3 finding 2: the peer (this store, node n-local) gives up
        // b(5), held detached, whose v2.0 shim has no home. The daemon
        // rewrites the shim's home before writing the store, so the next
        // boot leaves it for the hub instead of reaping it.
        let mut peer = sample_store();
        let g = peer.give_up_block(&b(5), &hub).unwrap();
        assert_eq!(g.rewrite_home, hub);
        assert!(peer.block(&b(5)).is_none());
        let mut rewritten: BTreeMap<BlockId, LocalPty> = [(b(5), LocalPty::Live { home: Some(hub.clone()) })].into();
        let (mut booted, r) = boot(peer.clone(), &mut rewritten);
        assert!(r.reap.is_empty() && r.foreign == [(b(5), hub.clone())], "{r:?}");
        let not_rewritten: BTreeMap<BlockId, LocalPty> = [(b(5), LocalPty::Live { home: None })].into();
        assert_eq!(peer.clone().reconcile_boot(&not_rewritten).plan().reap(), [b(5)], "why the rewrite must come first");
        let h = booted.reconcile_home_list(&hub, &[b(5)].into(), &mut rewritten);
        assert_eq!((h.running.as_slice(), h.reap.len()), (std::slice::from_ref(&b(5)), 0));

        // agy round 3, High 3: a block the peer's own tree places is kept,
        // and the hub drops its leaf (migration step 3).
        let mut peer = sample_store();
        assert_eq!(peer.give_up_block(&b(1), &hub).unwrap_err(), GiveUpRefused::Placed);
        assert!(peer.block(&b(1)).is_some(), "still placed here");
        assert_eq!(peer.give_up_block(&b(2), &hub).unwrap_err(), GiveUpRefused::NotHeld, "b(2) runs on n-gpu");
        assert_eq!(peer.give_up_block(&b(77), &hub).unwrap_err(), GiveUpRefused::NotHeld);

        // A peer that crashed before its give-up: the hub's list finishes it
        // for a detached block, and keeps a placed one here.
        let mut local: BTreeMap<BlockId, LocalPty> =
            [(b(1), LocalPty::Live { home: None }), (b(5), LocalPty::Live { home: None })].into();
        let (mut crashed, _) = boot(sample_store(), &mut local);
        let h = crashed.reconcile_home_list(&hub, &[b(1), b(5)].into(), &mut local);
        assert_eq!(h.give_up.iter().map(|g| &g.block_id).collect::<Vec<_>>(), [&b(5)]);
        assert_eq!(h.running, [b(5)]);
        assert_eq!(h.kept_placed, [b(1)]);
        assert!(h.home_mismatch.is_empty(), "a homeless placed block is ordinary migration");
        assert!(crashed.store().block(&b(1)).is_some() && crashed.store().block(&b(5)).is_none() && h.reap.is_empty());
        assert_eq!(local[&b(5)].home(), Some(&hub), "the give-up rewrote the home in the PTY map");
        assert_eq!(local[&b(1)].home(), None);

        // The crash point after the home rewrite but before the store write:
        // b(5) still detached in the store, the shim homed on the hub.
        let mut homed_on_hub: BTreeMap<BlockId, LocalPty> = [(b(5), LocalPty::Live { home: Some(hub.clone()) })].into();
        let (mut rebooted, plan) = boot(sample_store(), &mut homed_on_hub);
        assert!(plan.reap.is_empty() && rebooted.store().block(&b(5)).is_some(), "the store still names it: {plan:?}");
        let h = rebooted.reconcile_home_list(&hub, &[b(5)].into(), &mut homed_on_hub);
        assert_eq!(h.give_up.iter().map(|g| (&g.block_id, &g.rewrite_home)).collect::<Vec<_>>(), [(&b(5), &hub)]);
        assert_eq!(h.running, [b(5)]);
        assert!(rebooted.store().block(&b(5)).is_none(), "only the hub's store holds it now");
        let h = rebooted.reconcile_home_list(&hub, &[b(5)].into(), &mut homed_on_hub);
        assert!(h.give_up.is_empty() && h.running == [b(5)], "a second list changes nothing more");

        // A homeless PTY the store doesn't name is reaped by boot step 4,
        // which the BootedStore type puts before any home list.
        let mut stray: BTreeMap<BlockId, LocalPty> = [(b(13), LocalPty::Live { home: None })].into();
        let (mut node, plan) = boot(ObjectModelStore::new("h-local".into(), "n-local".into()), &mut stray);
        assert_eq!(plan.reap, [b(13)]);
        assert!(stray.is_empty(), "acknowledged reaps leave the PTY map");
        let h = node.reconcile_home_list(&hub, &[b(13)].into(), &mut stray);
        assert!(h.running.is_empty() && h.reap.is_empty(), "{h:?}");

        // An 8-hex ID on two hubs: a PTY homed on another hub is never
        // claimed as running for this one, and never reaped by it.
        let mut other_hub: BTreeMap<BlockId, LocalPty> = [(b(6), LocalPty::Live { home: Some("n-hub-2".into()) })].into();
        let (mut node, _) = boot(ObjectModelStore::new("h-gpu".into(), "n-gpu".into()), &mut other_hub);
        let h = node.reconcile_home_list(&hub, &[b(6)].into(), &mut other_hub);
        assert!(h.running.is_empty() && h.reap.is_empty() && h.give_up.is_empty() && h.kept_placed.is_empty(), "{h:?}");
        // And a PTY homed on this hub whose ID this node's own tree places:
        // kept here, with a warning that the shim's home is wrong.
        let mut collided: BTreeMap<BlockId, LocalPty> = [(b(1), LocalPty::Live { home: Some(hub.clone()) })].into();
        let (mut node, _) = boot(sample_store(), &mut collided);
        let h = node.reconcile_home_list(&hub, &[b(1)].into(), &mut collided);
        assert_eq!((h.kept_placed.as_slice(), h.home_mismatch.as_slice()), (std::slice::from_ref(&b(1)), std::slice::from_ref(&b(1))));
        assert!(h.running.is_empty() && h.reap.is_empty());

        // Finding 7: the hub holds b(9) for undo on n-gpu, out of its
        // store. Its step 5 list names it, so the node keeps it running.
        let home = sample_store();
        let (held, gpu) = (b(9), NodeId::from("n-gpu"));
        let list = home.home_list_for(&gpu, [(&held, &gpu)]);
        assert!(list.contains(&held) && list.contains(&b(2)), "{list:?}");
        assert!(!home.home_list_for(&gpu, []).contains(&held), "without the holds it would be missing");
        let home_id = home.node_id.clone();
        let mut on_gpu: BTreeMap<BlockId, LocalPty> = [
            (held.clone(), LocalPty::Live { home: Some(home_id.clone()) }),
            (b(2), LocalPty::Live { home: Some(home_id.clone()) }),
            (b(8), LocalPty::Live { home: Some(home_id.clone()) }),
            (b(10), LocalPty::Checkpoint { home: Some(home_id.clone()) }),
            (b(11), LocalPty::Live { home: Some("n-elsewhere".into()) }),
            (b(12), LocalPty::Live { home: None }),
        ]
        .into();
        let (mut node, plan) = boot(ObjectModelStore::new("h-gpu".into(), gpu.clone()), &mut on_gpu);
        assert_eq!(plan.reap, [b(12)], "the homeless stray goes at boot");
        let h = node.reconcile_home_list(&home_id, &list, &mut on_gpu);
        assert_eq!(h.reap, [b(8)], "only the closed block is hung up");
        assert_eq!(h.delete_checkpoints, [b(10)]);
        assert!(h.running.contains(&held) && h.running.contains(&b(2)));
        assert!(!on_gpu.contains_key(&b(8)) && !on_gpu.contains_key(&b(10)), "reaps leave the PTY map");
    }

    #[test]
    fn a_link_flap_after_a_give_up_still_sees_the_block_running() {
        // The fix-first scenario: the peer crashed before the home rewrite.
        // List 1 gives the block up, rewriting its home in the PTY map;
        // the link flaps and list 2 arrives with the same map object.
        let hub = NodeId::from("n-hub");
        let mut local: BTreeMap<BlockId, LocalPty> = [(b(5), LocalPty::Live { home: None })].into();
        let (mut peer, plan) = boot(sample_store(), &mut local);
        assert!(plan.reap.is_empty(), "b(5) is in the peer's store, so boot keeps it");
        let listed: BTreeSet<BlockId> = [b(5)].into();
        let first = peer.reconcile_home_list(&hub, &listed, &mut local);
        assert_eq!((first.running.as_slice(), first.give_up.len()), (std::slice::from_ref(&b(5)), 1));
        // The daemon writes the store here; then the link flaps.
        let second = peer.reconcile_home_list(&hub, &listed, &mut local);
        assert_eq!(second.running, [b(5)], "list 2 sees the rewritten home");
        assert!(second.reap.is_empty() && second.give_up.is_empty() && second.kept_placed.is_empty());
        // A third list that no longer names it (the hub closed it) reaps it.
        let third = peer.reconcile_home_list(&hub, &BTreeSet::new(), &mut local);
        assert_eq!(third.reap, [b(5)]);
        // The booted state survives boot step 6.
        let restored = peer.persist_restored(|s| s.check_invariants()).unwrap();
        assert!(restored.store().block(&b(5)).is_none());
    }

    #[test]
    fn migration_keeps_a_live_zoom_by_moving_focus_to_it() {
        // agy round 3, High 1, and the upgrade decision: v2.0 lets focus and
        // zoom differ, and its Web UI shows the zoomed block wherever focus
        // is. Migration moves focus to a live zoomed block and keeps the
        // zoom, and drops a zoom whose block is gone; the store must boot.
        let leaf = |id: &str| json!({"type": "leaf", "block_id": id});
        let root = json!({"type": "split", "id": "sp-1", "dir": "row", "ratio": 0.5,
            "a": leaf("block:aaaa0001"), "b": leaf("block:aaaa0002")});
        let legacy = |id: &str| LegacyBlock { block_id: BlockId::new(id), label: "b".into(), host_id: "h-local".into(), node_id: "n-local".into(), created_at_ms: 1 };
        let blocks = [legacy("block:aaaa0001"), legacy("block:aaaa0002")];
        let mut n = 0u128;
        let mut mint = || {
            n += 1;
            uuid_v7(1_797_612_000_000, n)
        };
        let shapes = [
            // focus() moved focus without clearing the zoom.
            ("focus moved after zoom", json!({"revision": 4, "root": root, "focused_block": "block:aaaa0001", "zoomed_block": "block:aaaa0002"}), Some("block:aaaa0002"), Some("block:aaaa0002")),
            // zoom(Some(other)) zoomed a block without moving focus.
            ("zoom of another block", json!({"revision": 4, "root": root, "focused_block": "block:aaaa0002", "zoomed_block": "block:aaaa0001"}), Some("block:aaaa0001"), Some("block:aaaa0001")),
            // The focused leaf died; focus fell back, the zoom stayed live.
            ("dead focused leaf", json!({"revision": 4, "root": root, "focused_block": "block:dead0001", "zoomed_block": "block:aaaa0002"}), Some("block:aaaa0002"), Some("block:aaaa0002")),
            // No focus recorded at all.
            ("no focus", json!({"revision": 4, "root": root, "zoomed_block": "block:aaaa0002"}), Some("block:aaaa0002"), Some("block:aaaa0002")),
            // Both focus and zoom name dead leaves.
            ("both dead", json!({"revision": 4, "root": root, "focused_block": "block:dead0001", "zoomed_block": "block:dead0002"}), Some("block:aaaa0001"), None),
            // No zoom.
            ("no zoom", json!({"revision": 4, "root": root, "focused_block": "block:aaaa0002"}), Some("block:aaaa0002"), None),
            // The ordinary shape: zoom on the focused block migrates.
            ("zoom on focus", json!({"revision": 4, "root": root, "focused_block": "block:aaaa0002", "zoomed_block": "block:aaaa0002"}), Some("block:aaaa0002"), Some("block:aaaa0002")),
            // A zoom on a leaf the tree no longer has: dropped, focus kept.
            ("zoom on a dead leaf", json!({"revision": 4, "root": root, "focused_block": "block:aaaa0001", "zoomed_block": "block:dead0002"}), Some("block:aaaa0001"), None),
            // A zoom on a remote leaf whose peer is pending is kept too.
            ("zoom on an unresolved leaf", json!({"revision": 4, "root": {"type": "split", "id": "sp-1", "dir": "row", "ratio": 0.5,
                "a": leaf("block:aaaa0001"), "b": leaf("block:feed0001")}, "focused_block": "block:aaaa0001", "zoomed_block": "block:feed0001"}), Some("block:feed0001"), Some("block:feed0001")),
        ];
        for (what, old, focus, zoom) in shapes {
            let m = migrate(Some(&old), &blocks, &BTreeMap::new(), what == "zoom on an unresolved leaf", &mut mint).unwrap();
            m.store.check_invariants().unwrap_or_else(|e| panic!("{what}: {e}"));
            let w = &m.store.sessions[0].windows[0];
            assert_eq!(w.focused_block_id.as_ref().map(BlockId::as_str), focus, "{what}");
            assert_eq!(w.tiled_zoomed_block_id.as_ref().map(BlockId::as_str), zoom, "{what}");
            assert_eq!(w.zoomed_block_id, w.tiled_zoomed_block_id, "{what}");
            // It boots: restore and write back.
            m.store.restore().persist(|s| s.check_invariants()).unwrap_or_else(|e| panic!("{what}: {e}"));
        }
    }

    #[test]
    fn a_dropped_event_falls_under_its_originals_snapshot() {
        // agy round 3, High 2.
        let s = SessionId::from_uuid(7);
        let in_session = |event| Event::SessionEvent(SessionEventEnvelope { session_id: s.clone(), event });
        let block_event = in_session(SessionEvent::BlockEvent(BlockEventPayload {
            block_id: b(1),
            creator_name: TERMINAL_CREATOR.into(),
            name: "title_changed".into(),
            payload: json!({"title": "x".repeat(10)}),
        }));
        let originals = [
            block_event,
            in_session(SessionEvent::SessionViewChanged(RevisionPayload { revision: 4 })),
            in_session(SessionEvent::BlockCreated(BlockRef { block_id: b(1) })),
            Event::SessionCreated(SessionCreatedPayload { session: SessionSummary { session_id: s.clone(), label: "w".into() } }),
            Event::SessionDestroyed(SessionRef { session_id: s.clone() }),
            Event::SessionMoved(SessionMovedPayload { session_id: s.clone(), before_session_id: None }),
            Event::ClientJoined(ClientPayload { client: client_info() }),
            Event::HostsChanged(HostsChangedPayload { hash: "h".into() }),
        ];
        for e in &originals {
            assert_eq!(e.dropped(2_000_000).snapshot_scope(), e.snapshot_scope(), "{e:?}");
        }
        let perform = Event::ClientPerformRequested(ClientPerformRequestedPayload {
            call_id: "1".into(),
            action: "a".into(),
            args: None,
            origin: None,
            session_id: Some(s.clone()),
            block_id: None,
            requested_by: ClientId::from_uuid(2),
            timeout_ms: 1,
        });
        assert_eq!(perform.call_ended().unwrap().snapshot_scope(), None, "call_ended is never suppressed");
        assert_eq!(perform.dropped(9).snapshot_scope(), None, "a top-level type with a session_id is still unscoped");
        // In a SeqTracker: a dropped block_event of S at or below the attach
        // response's seq is held back and then dropped, as the original would be.
        let mut t = SeqTracker::default();
        let p = PendingSnapshot::Scope(SnapshotScope::Session(s.clone()));
        t.begin_snapshot(&p);
        let dropped = originals[0].dropped(2_000_000);
        assert_eq!(t.observe(1, dropped.snapshot_scope().as_ref()), SeqVerdict::Defer);
        assert_eq!(t.observe(2, dropped.snapshot_scope().as_ref()), SeqVerdict::Defer);
        t.end_snapshot(&p, 1, &[SnapshotScope::Session(s.clone())]);
        assert_eq!(t.settle(1, dropped.snapshot_scope().as_ref()), SeqVerdict::Stale);
        assert_eq!(t.settle(2, dropped.snapshot_scope().as_ref()), SeqVerdict::Apply);
    }

    #[test]
    fn reachability_changes_raise_revisions_of_sessions_showing_the_node() {
        let mut store = sample_store();
        let before = store.sessions[0].revision;
        // b(2) runs on n-gpu and is placed.
        assert_eq!(store.raise_revisions_for_node(&"n-gpu".into()), [(store.sessions[0].session_id.clone(), before + 1)]);
        assert!(store.raise_revisions_for_node(&"n-other".into()).is_empty());
        // A node whose blocks are only detached changes no view.
        store.blocks.iter_mut().find(|e| e.block_id == b(5)).unwrap().node_id = Some("n-tape".into());
        assert!(store.raise_revisions_for_node(&"n-tape".into()).is_empty());
    }
}

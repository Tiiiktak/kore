//! 5-byte opaque tunnel multiplexing header and control payloads shared between
//! `kore-relay` and `kore-daemon`.
//!
//! Layout: `[op: u8][conn_id: u32_be][payload...]`

use bytes::{BufMut, Bytes, BytesMut};
use serde::{Deserialize, Serialize};

pub const OP_CLIENT_OPEN: u8 = 0x01;
pub const OP_CLIENT_CLOSE: u8 = 0x02;
pub const OP_CLIENT_TEXT: u8 = 0x03;
pub const OP_CLIENT_BIN: u8 = 0x04;
pub const OP_DAEMON_TEXT: u8 = 0x13;
pub const OP_DAEMON_BIN: u8 = 0x14;
/// Relay -> Daemon multiplexed HTTP request (`conn_id` = correlation `req_id`).
pub const OP_HTTP_REQ: u8 = 0x20;
/// Daemon -> Relay multiplexed HTTP response (`conn_id` = correlation `req_id`).
pub const OP_HTTP_RESP: u8 = 0x21;

/// Metadata forwarded from `kore-relay` to `kore-daemon` in `OP_CLIENT_OPEN` so
/// the target daemon authenticates each client against its own per-host credentials.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClientOpenMeta {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub authorization: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub query_token: Option<String>,
}

/// Optional close metadata carried in `OP_CLIENT_CLOSE`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClientCloseMeta {
    pub code: u16,
    #[serde(default)]
    pub reason: String,
}

/// Multiplexed HTTP RPC request tunneled over `/ws/host` (`OP_HTTP_REQ`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TunnelHttpRequest {
    pub method: String,
    pub path_and_query: String,
    #[serde(default)]
    pub headers: Vec<(String, String)>,
    #[serde(default)]
    pub body_b64: String,
}

/// Multiplexed HTTP RPC response tunneled over `/ws/host` (`OP_HTTP_RESP`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TunnelHttpResponse {
    pub status: u16,
    #[serde(default)]
    pub headers: Vec<(String, String)>,
    #[serde(default)]
    pub body_b64: String,
}

pub fn encode_tunnel_msg(op: u8, conn_id: u32, payload: &[u8]) -> Bytes {
    let mut buf = BytesMut::with_capacity(5 + payload.len());
    buf.put_u8(op);
    buf.put_u32(conn_id);
    buf.put_slice(payload);
    buf.freeze()
}

pub fn decode_tunnel_msg(raw: &[u8]) -> Option<(u8, u32, &[u8])> {
    if raw.len() < 5 {
        return None;
    }
    let op = raw[0];
    let conn_id = u32::from_be_bytes([raw[1], raw[2], raw[3], raw[4]]);
    Some((op, conn_id, &raw[5..]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tunnel_header_roundtrip() {
        let enc = encode_tunnel_msg(OP_DAEMON_BIN, 42, b"xyz");
        let (op, cid, pl) = decode_tunnel_msg(&enc).unwrap();
        assert_eq!(op, OP_DAEMON_BIN);
        assert_eq!(cid, 42);
        assert_eq!(pl, b"xyz");
    }

    #[test]
    fn tunnel_http_and_open_meta_roundtrip() {
        let meta = ClientOpenMeta {
            authorization: Some("Bearer host-secret".into()),
            query_token: None,
        };
        let enc = encode_tunnel_msg(OP_CLIENT_OPEN, 7, &serde_json::to_vec(&meta).unwrap());
        let (op, cid, pl) = decode_tunnel_msg(&enc).unwrap();
        assert_eq!(op, OP_CLIENT_OPEN);
        assert_eq!(cid, 7);
        let dec: ClientOpenMeta = serde_json::from_slice(pl).unwrap();
        assert_eq!(dec, meta);

        let req = TunnelHttpRequest {
            method: "POST".into(),
            path_and_query: "/api/v2/call/server.version".into(),
            headers: vec![("authorization".into(), "Bearer tok".into())],
            body_b64: "e30=".into(),
        };
        let enc_req = encode_tunnel_msg(OP_HTTP_REQ, 99, &serde_json::to_vec(&req).unwrap());
        let (op2, rid, pl2) = decode_tunnel_msg(&enc_req).unwrap();
        assert_eq!(op2, OP_HTTP_REQ);
        assert_eq!(rid, 99);
        assert_eq!(serde_json::from_slice::<TunnelHttpRequest>(pl2).unwrap(), req);
    }
}

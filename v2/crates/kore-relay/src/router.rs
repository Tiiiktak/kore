//! 5-byte opaque tunnel multiplexing header shared between `kore-relay` and `kore-daemon`.
//!
//! Layout: `[op: u8][conn_id: u32_be][payload...]`

use bytes::{BufMut, Bytes, BytesMut};

pub const OP_CLIENT_OPEN: u8 = 0x01;
pub const OP_CLIENT_CLOSE: u8 = 0x02;
pub const OP_CLIENT_TEXT: u8 = 0x03;
pub const OP_CLIENT_BIN: u8 = 0x04;
pub const OP_DAEMON_TEXT: u8 = 0x13;
pub const OP_DAEMON_BIN: u8 = 0x14;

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
}

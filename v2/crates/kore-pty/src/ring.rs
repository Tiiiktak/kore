//! Bounded monotonic-sequence byte ring buffer for O(1) `since_seq` delta replay.

use bytes::Bytes;

/// Fixed-capacity byte ring indexed by monotonic 64-bit byte sequence numbers.
pub struct ByteRing {
    buf: Vec<u8>,
    cap: usize,
    base_seq: u64,
    head_seq: u64,
}

impl ByteRing {
    pub fn new(cap: usize) -> Self {
        let cap = cap.max(64 * 1024);
        Self {
            buf: vec![0u8; cap],
            cap,
            base_seq: 0,
            head_seq: 0,
        }
    }

    pub fn base_seq(&self) -> u64 {
        self.base_seq
    }

    pub fn head_seq(&self) -> u64 {
        self.head_seq
    }

    /// Append bytes and return the new monotonic `head_seq`.
    pub fn push(&mut self, data: &[u8]) -> u64 {
        if data.is_empty() {
            return self.head_seq;
        }
        let n = data.len();
        if n >= self.cap {
            let tail = &data[n - self.cap..];
            let new_head = self.head_seq + n as u64;
            let new_base = new_head - self.cap as u64;
            let pos = (new_base % self.cap as u64) as usize;
            let first = self.cap - pos;
            self.buf[pos..pos + first].copy_from_slice(&tail[..first]);
            if first < self.cap {
                self.buf[..self.cap - first].copy_from_slice(&tail[first..]);
            }
            self.base_seq = new_base;
            self.head_seq = new_head;
            return self.head_seq;
        }
        let pos = (self.head_seq % self.cap as u64) as usize;
        let first = (self.cap - pos).min(n);
        self.buf[pos..pos + first].copy_from_slice(&data[..first]);
        if n > first {
            self.buf[..n - first].copy_from_slice(&data[first..]);
        }
        self.head_seq += n as u64;
        if self.head_seq - self.base_seq > self.cap as u64 {
            self.base_seq = self.head_seq - self.cap as u64;
        }
        self.head_seq
    }

    /// Return exact delta bytes `(since_seq..head_seq]` if still retained in ring;
    /// returns `None` if `since_seq` was evicted or ahead of `head_seq`.
    pub fn slice_since(&self, since_seq: u64) -> Option<Bytes> {
        if since_seq < self.base_seq || since_seq > self.head_seq {
            return None;
        }
        let rem = (self.head_seq - since_seq) as usize;
        if rem == 0 {
            return Some(Bytes::new());
        }
        let mut out = vec![0u8; rem];
        let pos = (since_seq % self.cap as u64) as usize;
        let first = (self.cap - pos).min(rem);
        out[..first].copy_from_slice(&self.buf[pos..pos + first]);
        if rem > first {
            out[first..].copy_from_slice(&self.buf[..rem - first]);
        }
        Some(Bytes::from(out))
    }

    /// Advance sequence watermark when hydrating from a checkpoint.
    pub fn set_watermark(&mut self, seq: u64) {
        self.base_seq = seq;
        self.head_seq = seq;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ring_wrap_and_delta_slice() {
        let mut r = ByteRing::new(64 * 1024);
        assert_eq!(r.push(b"hello "), 6);
        assert_eq!(r.push(b"world"), 11);
        assert_eq!(r.slice_since(6).unwrap().as_ref(), b"world");
        assert_eq!(r.slice_since(11).unwrap().as_ref(), b"");

        // Overflow ring cleanly
        let big = vec![b'A'; 70_000];
        let head = r.push(&big);
        assert_eq!(head, 70_011);
        assert!(r.slice_since(0).is_none());
        let tail = r.slice_since(head - 100).unwrap();
        assert_eq!(tail.len(), 100);
        assert!(tail.iter().all(|&b| b == b'A'));
    }
}

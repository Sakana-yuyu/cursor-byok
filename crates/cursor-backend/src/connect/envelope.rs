//! Streaming message framing: one flag byte, a big-endian length, the payload.

use std::io::{Read, Write};

use bytes::{Buf, BufMut, Bytes, BytesMut};
use flate2::{Compression, read::GzDecoder, write::GzEncoder};

use super::error::{Code, ConnectError};

pub const COMPRESSED: u8 = 0b01;
pub const END_STREAM: u8 = 0b10;
const HEADER_LEN: usize = 5;

pub fn encode(flags: u8, payload: &[u8]) -> Bytes {
    let mut out = BytesMut::with_capacity(HEADER_LEN + payload.len());
    out.put_u8(flags);
    out.put_u32(u32::try_from(payload.len()).expect("messages are far below 4 GiB"));
    out.put_slice(payload);
    out.freeze()
}

/// Reassembles envelopes from however the bytes were chunked.
#[derive(Debug, Default)]
pub struct Decoder {
    buffer: BytesMut,
}

impl Decoder {
    pub fn push(&mut self, chunk: &[u8]) {
        self.buffer.extend_from_slice(chunk);
    }

    /// Whether a partial envelope is still waiting for bytes.
    pub fn is_mid_message(&self) -> bool {
        !self.buffer.is_empty()
    }

    /// The next complete envelope as `(flags, payload)`. The declared length is
    /// checked against `limit` before anything of that size is buffered.
    pub fn next(&mut self, limit: usize) -> Result<Option<(u8, Bytes)>, ConnectError> {
        if self.buffer.len() < HEADER_LEN {
            return Ok(None);
        }
        let length = u32::from_be_bytes(self.buffer[1..HEADER_LEN].try_into().expect("4 bytes"));
        let length = length as usize;
        if length > limit {
            return Err(too_large(limit));
        }
        if self.buffer.len() < HEADER_LEN + length {
            return Ok(None);
        }
        let flags = self.buffer[0];
        self.buffer.advance(HEADER_LEN);
        Ok(Some((flags, self.buffer.split_to(length).freeze())))
    }
}

pub(super) fn too_large(limit: usize) -> ConnectError {
    ConnectError::new(
        Code::ResourceExhausted,
        format!("message is larger than the {limit} byte limit"),
    )
}

/// Decompresses at most `limit` bytes, so a small payload cannot exhaust memory.
pub fn gunzip(data: &[u8], limit: usize) -> Result<Vec<u8>, ConnectError> {
    let mut out = Vec::new();
    GzDecoder::new(data)
        .take(limit as u64 + 1)
        .read_to_end(&mut out)
        .map_err(|e| ConnectError::new(Code::InvalidArgument, format!("decompress: {e}")))?;
    if out.len() > limit {
        return Err(too_large(limit));
    }
    Ok(out)
}

pub fn gzip(data: &[u8]) -> Vec<u8> {
    let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
    encoder
        .write_all(data)
        .and_then(|()| encoder.finish())
        .expect("writing to a Vec cannot fail")
}

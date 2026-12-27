//! Length-prefixed postcard framing with pre-allocation bounds enforcement.

use std::io::{self, Read, Write};

use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::{FRAME_HEADER_BYTES, WireErrorCode, validate_frame_len};

#[derive(Debug)]
pub enum FrameIoError {
    Wire(WireErrorCode),
    UnexpectedEof,
    Io(io::Error),
}

impl From<WireErrorCode> for FrameIoError {
    fn from(code: WireErrorCode) -> Self {
        Self::Wire(code)
    }
}

impl From<io::Error> for FrameIoError {
    fn from(err: io::Error) -> Self {
        if err.kind() == io::ErrorKind::UnexpectedEof {
            Self::UnexpectedEof
        } else {
            Self::Io(err)
        }
    }
}

/// Serializes `msg` into a length-prefixed frame, enforcing `MAX_FRAME_BODY_BYTES`.
pub fn encode_frame<T: Serialize>(msg: &T) -> Result<Vec<u8>, WireErrorCode> {
    let body = postcard::to_stdvec(msg).map_err(|_| WireErrorCode::InvalidInput)?;
    let len = u32::try_from(body.len()).map_err(|_| WireErrorCode::LimitExceeded)?;
    validate_frame_len(len)?;
    let mut frame = Vec::with_capacity(FRAME_HEADER_BYTES + body.len());
    frame.extend_from_slice(&len.to_le_bytes());
    frame.extend_from_slice(&body);
    Ok(frame)
}

/// Deserializes a single message body, rejecting malformed data and trailing bytes.
pub fn decode_body<T: DeserializeOwned>(body: &[u8]) -> Result<T, WireErrorCode> {
    validate_frame_len(u32::try_from(body.len()).map_err(|_| WireErrorCode::LimitExceeded)?)?;
    let (msg, remainder) =
        postcard::take_from_bytes::<T>(body).map_err(|_| WireErrorCode::InvalidInput)?;
    if !remainder.is_empty() {
        return Err(WireErrorCode::InvalidInput);
    }
    Ok(msg)
}

/// Writes one length-prefixed frame and flushes the stream.
pub fn write_frame<W: Write, T: Serialize>(writer: &mut W, msg: &T) -> Result<(), FrameIoError> {
    let frame = encode_frame(msg)?;
    writer.write_all(&frame)?;
    writer.flush()?;
    Ok(())
}

/// Reads one length-prefixed frame, validating length before allocating the body buffer.
pub fn read_frame<R: Read, T: DeserializeOwned>(reader: &mut R) -> Result<T, FrameIoError> {
    let mut header = [0u8; FRAME_HEADER_BYTES];
    reader.read_exact(&mut header)?;
    let body_len = validate_frame_len(u32::from_le_bytes(header))?;
    let mut body = vec![0u8; body_len];
    reader.read_exact(&mut body)?;
    Ok(decode_body(&body)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{MAX_FRAME_BODY_BYTES, PROTOCOL_VERSION, Request, RequestEnvelope};

    /// Reader that yields at most `max_chunk` bytes per `read()` call (simulates fragmented pipe I/O).
    struct FragmentedReader<'a> {
        data: &'a [u8],
        pos: usize,
        step_pattern: [usize; 4],
        step_idx: usize,
    }

    impl<'a> Read for FragmentedReader<'a> {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            if self.pos >= self.data.len() {
                return Ok(0);
            }
            let cap = self.step_pattern[self.step_idx % self.step_pattern.len()];
            self.step_idx += 1;
            let n = buf.len().min(cap).min(self.data.len() - self.pos);
            buf[..n].copy_from_slice(&self.data[self.pos..self.pos + n]);
            self.pos += n;
            Ok(n)
        }
    }

    #[test]
    fn fragmented_partial_reads_1_to_7_bytes_decode_intact() {
        let env = RequestEnvelope {
            version: PROTOCOL_VERSION,
            connection_nonce: 42,
            request_id: 99,
            request: Request::SearchClips {
                text: "invoice 2026".to_owned(),
                pinned_only: false,
                source_app: Some("Code.exe".to_owned()),
                since_ms: Some(1_700_000_000_000),
                limit: 50,
            },
        };
        let wire = encode_frame(&env).expect("encode");
        let mut reader = FragmentedReader {
            data: &wire,
            pos: 0,
            step_pattern: [1, 3, 2, 7],
            step_idx: 0,
        };
        let decoded: RequestEnvelope = read_frame(&mut reader).expect("fragmented decode");
        assert_eq!(decoded, env);
    }

    #[test]
    fn oversized_and_zero_length_frames_fail_before_allocation() {
        let too_big = ((MAX_FRAME_BODY_BYTES as u32) + 1).to_le_bytes();
        let err = read_frame::<_, RequestEnvelope>(&mut &too_big[..]).unwrap_err();
        assert!(matches!(
            err,
            FrameIoError::Wire(WireErrorCode::LimitExceeded)
        ));

        let max_u32 = u32::MAX.to_le_bytes();
        let err2 = read_frame::<_, RequestEnvelope>(&mut &max_u32[..]).unwrap_err();
        assert!(matches!(
            err2,
            FrameIoError::Wire(WireErrorCode::LimitExceeded)
        ));

        let zero = 0u32.to_le_bytes();
        let err3 = read_frame::<_, RequestEnvelope>(&mut &zero[..]).unwrap_err();
        assert!(matches!(
            err3,
            FrameIoError::Wire(WireErrorCode::InvalidInput)
        ));
    }
}

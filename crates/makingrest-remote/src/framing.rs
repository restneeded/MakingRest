//! Length-prefixed frames: `[u32 BE payload length][u8 protocol version][u8 kind][JSON]`.
//! Maximum frame is 64 MiB; a wrong version or oversized frame is a typed error.

use serde::Serialize;
use serde::de::DeserializeOwned;
use std::fmt;
use std::io::{Read, Write};

/// Frame format version (separate from the application protocol version).
pub const FRAME_VERSION: u8 = 1;
/// Frame kinds.
pub const KIND_HELLO: u8 = 1;
pub const KIND_REQUEST: u8 = 2;
pub const KIND_RESPONSE: u8 = 3;
/// Largest accepted payload.
pub const MAX_FRAME_BYTES: usize = 64 * 1024 * 1024;

#[derive(Debug)]
pub enum FrameError {
    Io(std::io::Error),
    BadVersion(u8),
    TooLarge(usize),
    UnknownKind(u8),
    BadJson(String),
}

impl FrameError {
    pub fn code(&self) -> &'static str {
        match self {
            FrameError::Io(_) => "FrameIo",
            FrameError::BadVersion(_) => "FrameVersionUnsupported",
            FrameError::TooLarge(_) => "FrameTooLarge",
            FrameError::UnknownKind(_) => "FrameKindUnknown",
            FrameError::BadJson(_) => "FrameBadJson",
        }
    }
}

impl fmt::Display for FrameError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            FrameError::Io(e) => write!(f, "frame I/O failed: {e}"),
            FrameError::BadVersion(v) => write!(f, "frame version {v} is unsupported"),
            FrameError::TooLarge(n) => write!(
                f,
                "frame of {n} bytes exceeds the {MAX_FRAME_BYTES}-byte limit"
            ),
            FrameError::UnknownKind(k) => write!(f, "unknown frame kind {k}"),
            FrameError::BadJson(e) => write!(f, "frame JSON is invalid: {e}"),
        }
    }
}

impl std::error::Error for FrameError {}

impl From<std::io::Error> for FrameError {
    fn from(e: std::io::Error) -> Self {
        FrameError::Io(e)
    }
}

pub fn write_frame<W: Write>(
    w: &mut W,
    kind: u8,
    version: u8,
    payload: &[u8],
) -> Result<(), FrameError> {
    if payload.len() > MAX_FRAME_BYTES {
        return Err(FrameError::TooLarge(payload.len()));
    }
    let mut header = [0u8; 6];
    header[0..4].copy_from_slice(&(payload.len() as u32).to_be_bytes());
    header[4] = version;
    header[5] = kind;
    w.write_all(&header)?;
    w.write_all(payload)?;
    w.flush()?;
    Ok(())
}

pub fn write_json<W: Write, T: Serialize>(
    w: &mut W,
    kind: u8,
    value: &T,
) -> Result<(), FrameError> {
    let payload = serde_json::to_vec(value).map_err(|e| FrameError::BadJson(e.to_string()))?;
    write_frame(w, kind, FRAME_VERSION, &payload)
}

/// Reads one frame. The length is checked against `MAX_FRAME_BYTES` before allocating.
pub fn read_frame<R: Read>(r: &mut R) -> Result<(u8, u8, Vec<u8>), FrameError> {
    let mut header = [0u8; 6];
    read_exact(r, &mut header)?;
    let len = u32::from_be_bytes([header[0], header[1], header[2], header[3]]) as usize;
    if len > MAX_FRAME_BYTES {
        return Err(FrameError::TooLarge(len));
    }
    let version = header[4];
    if version != FRAME_VERSION {
        return Err(FrameError::BadVersion(version));
    }
    let kind = header[5];
    if !(KIND_HELLO..=KIND_RESPONSE).contains(&kind) {
        return Err(FrameError::UnknownKind(kind));
    }
    let mut payload = vec![0u8; len];
    read_exact(r, &mut payload)?;
    Ok((kind, version, payload))
}

fn read_exact<R: Read>(r: &mut R, buf: &mut [u8]) -> Result<(), FrameError> {
    let mut filled = 0;
    while filled < buf.len() {
        match r.read(&mut buf[filled..]) {
            Ok(0) => {
                return Err(FrameError::Io(std::io::Error::new(
                    std::io::ErrorKind::UnexpectedEof,
                    "connection closed mid-frame",
                )));
            }
            Ok(n) => filled += n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(FrameError::Io(e)),
        }
    }
    Ok(())
}

/// Reads one frame and parses its JSON, checking the kind matches when required.
pub fn read_json<R: Read, T: DeserializeOwned>(
    r: &mut R,
    expected_kind: Option<u8>,
) -> Result<T, FrameError> {
    let (kind, _version, payload) = read_frame(r)?;
    if let Some(expected) = expected_kind
        && kind != expected
    {
        return Err(FrameError::UnknownKind(kind));
    }
    serde_json::from_slice(&payload).map_err(|e| FrameError::BadJson(e.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_frame_round_trips() {
        let mut buf = Vec::new();
        write_json(&mut buf, KIND_REQUEST, &json!({"id": 7, "op": "ping"})).unwrap();
        assert_eq!(&buf[..4], &(buf.len() as u32 - 6).to_be_bytes());
        assert_eq!(buf[4], FRAME_VERSION);
        assert_eq!(buf[5], KIND_REQUEST);
        let value: serde_json::Value = read_json(&mut buf.as_slice(), Some(KIND_REQUEST)).unwrap();
        assert_eq!(value["op"], "ping");
    }

    #[test]
    fn an_oversized_declared_frame_is_rejected_before_allocating() {
        let mut header = Vec::new();
        header.extend_from_slice(&((MAX_FRAME_BYTES + 1) as u32).to_be_bytes());
        header.push(FRAME_VERSION);
        header.push(KIND_REQUEST);
        let err = read_frame(&mut header.as_slice()).unwrap_err();
        assert!(matches!(err, FrameError::TooLarge(_)));
    }

    #[test]
    fn wrong_version_and_unknown_kind_are_typed() {
        let mut frame = Vec::new();
        write_frame(&mut frame, KIND_REQUEST, 9, b"{}").unwrap();
        assert!(matches!(
            read_frame(&mut frame.as_slice()).unwrap_err(),
            FrameError::BadVersion(9)
        ));
        let mut frame = Vec::new();
        write_frame(&mut frame, 77, FRAME_VERSION, b"{}").unwrap();
        assert!(matches!(
            read_frame(&mut frame.as_slice()).unwrap_err(),
            FrameError::UnknownKind(77)
        ));
    }

    #[test]
    fn truncated_or_bad_json_frames_are_errors_not_panics() {
        let mut buf = Vec::new();
        write_json(&mut buf, KIND_HELLO, &json!({"x": 1})).unwrap();
        let truncated = &buf[..buf.len() - 2];
        assert!(read_frame(&mut truncated.to_vec().as_slice()).is_err());

        let mut bad = Vec::new();
        write_frame(&mut bad, KIND_HELLO, FRAME_VERSION, b"not json").unwrap();
        let err =
            read_json::<_, serde_json::Value>(&mut bad.as_slice(), Some(KIND_HELLO)).unwrap_err();
        assert!(matches!(err, FrameError::BadJson(_)));
    }
}

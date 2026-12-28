//! Framing: a big-endian `u32` length, then that much JSON.

use std::fmt;

use serde::Serialize;
use serde::de::DeserializeOwned;

/// The longest frame's body, in bytes. The host never needs more: it cuts
/// long tool output and sends transcripts in parts.
pub const MAX_FRAME: usize = 4 * 1024 * 1024;

/// The longest frame's body before the other side has proved who it is.
pub const MAX_HANDSHAKE_FRAME: usize = 64 * 1024;

#[derive(Debug)]
pub enum FrameError {
    /// Longer than allowed, in bytes.
    TooLong(usize),
    Json(serde_json::Error),
}

impl fmt::Display for FrameError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            FrameError::TooLong(length) => write!(f, "a message of {length} bytes is too long"),
            FrameError::Json(error) => write!(f, "a message couldn't be read: {error}"),
        }
    }
}

impl std::error::Error for FrameError {}

impl From<serde_json::Error> for FrameError {
    fn from(error: serde_json::Error) -> Self {
        FrameError::Json(error)
    }
}

/// `message` as a whole frame, its length first.
pub fn encode_frame<T: Serialize>(message: &T) -> Result<Vec<u8>, FrameError> {
    let mut frame = vec![0; 4];
    serde_json::to_writer(&mut frame, message)?;
    let length = frame.len() - 4;
    if length > MAX_FRAME {
        return Err(FrameError::TooLong(length));
    }
    frame[..4].copy_from_slice(&(length as u32).to_be_bytes());
    Ok(frame)
}

/// The body length a frame's first four bytes give, if it's at most `limit`.
pub fn frame_length(header: [u8; 4], limit: usize) -> Result<usize, FrameError> {
    let length = u32::from_be_bytes(header) as usize;
    if length > limit {
        return Err(FrameError::TooLong(length));
    }
    Ok(length)
}

/// Reads a frame's body.
pub fn decode_body<T: DeserializeOwned>(body: &[u8]) -> Result<T, FrameError> {
    Ok(serde_json::from_slice(body)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_frame_reads_back() {
        let frame = encode_frame(&vec!["a", "b"]).unwrap();
        let header: [u8; 4] = frame[..4].try_into().unwrap();
        assert_eq!(frame_length(header, MAX_FRAME).unwrap(), frame.len() - 4);
        assert_eq!(decode_body::<Vec<String>>(&frame[4..]).unwrap(), ["a", "b"]);
    }

    #[test]
    fn long_frames_are_refused_both_ways() {
        let long = "x".repeat(MAX_FRAME);
        assert!(matches!(encode_frame(&long), Err(FrameError::TooLong(_))));
        // From the header alone, before anything is read or allocated.
        assert!(matches!(
            frame_length(u32::MAX.to_be_bytes(), MAX_FRAME),
            Err(FrameError::TooLong(_))
        ));
        assert!(frame_length([0, 0, 1, 0], 256).is_ok());
        assert!(frame_length([0, 0, 1, 1], 256).is_err());
    }
}

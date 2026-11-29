//! Framing and encoding for the peer protocol.
//!
//! A control or lane-request frame is `u32 big-endian length || CBOR body`. The length
//! excludes itself and must not exceed [`MAX_CONTROL_FRAME`]. Readers check the length
//! before allocating. Lane *responses* use [`crate::peer::FrameHeader`] instead.
//!
//! Why CBOR (RFC 8949, via `ciborium`): it is self-describing, so new optional fields
//! and unknown fields are handled by serde defaults without a version bump (postcard,
//! the iroh ecosystem's default, cannot add a field without breaking old decoders);
//! it carries byte strings natively (hashes, keys, signatures) where JSON would need
//! base64; and the same serde derives give JSON for the server API.

use serde::{Deserialize, Serialize, de::DeserializeOwned};

use crate::peer::{ControlMessage, LaneRequest};

/// Largest control or lane-request frame body (4 MiB: an offer of 10,000 files with
/// long names fits).
pub const MAX_CONTROL_FRAME: usize = 4 * 1024 * 1024;

/// Encoding failed.
#[derive(Debug, thiserror::Error)]
pub enum EncodeError {
    /// The encoded body exceeds [`MAX_CONTROL_FRAME`].
    #[error("frame of {0} bytes exceeds the limit")]
    TooLarge(usize),
    /// Serialisation failed.
    #[error("cbor encoding failed: {0}")]
    Cbor(String),
}

/// Decoding failed.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum DecodeError {
    /// The declared length exceeds [`MAX_CONTROL_FRAME`].
    #[error("frame of {0} bytes exceeds the limit")]
    TooLarge(usize),
    /// A well-formed message of a type this version does not know. Answer with
    /// `ErrorCode::Unsupported` and carry on.
    #[error("unknown message type {0:?}")]
    UnknownType(String),
    /// Malformed body.
    #[error("malformed message: {0}")]
    Malformed(String),
}

/// Encodes any serde value as CBOR.
pub fn to_cbor<T: Serialize>(value: &T) -> Result<Vec<u8>, EncodeError> {
    let mut out = Vec::new();
    ciborium::into_writer(value, &mut out).map_err(|e| EncodeError::Cbor(e.to_string()))?;
    Ok(out)
}

/// Decodes any serde value from CBOR.
pub fn from_cbor<T: DeserializeOwned>(bytes: &[u8]) -> Result<T, DecodeError> {
    ciborium::from_reader(bytes).map_err(|e| DecodeError::Malformed(e.to_string()))
}

/// Encodes a value as a length-prefixed CBOR frame.
pub fn encode_frame<T: Serialize>(value: &T) -> Result<Vec<u8>, EncodeError> {
    let body = to_cbor(value)?;
    let len = u32::try_from(body.len())
        .ok()
        .filter(|&l| l as usize <= MAX_CONTROL_FRAME)
        .ok_or(EncodeError::TooLarge(body.len()))?;
    let mut out = Vec::with_capacity(4 + body.len());
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(&body);
    Ok(out)
}

/// Validates a frame's length prefix; returns the body length to read next.
pub fn frame_len(prefix: [u8; 4]) -> Result<usize, DecodeError> {
    let len = u32::from_be_bytes(prefix) as usize;
    if len > MAX_CONTROL_FRAME {
        Err(DecodeError::TooLarge(len))
    } else {
        Ok(len)
    }
}

/// Only the tag of an adjacently tagged message; other fields are skipped.
#[derive(Deserialize)]
struct TagOnly {
    #[serde(rename = "type")]
    ty: String,
}

fn decode_tagged<T: DeserializeOwned>(body: &[u8], known: &[&str]) -> Result<T, DecodeError> {
    match from_cbor::<T>(body) {
        Ok(v) => Ok(v),
        Err(err) => match from_cbor::<TagOnly>(body) {
            Ok(tag) if !known.contains(&tag.ty.as_str()) => Err(DecodeError::UnknownType(tag.ty)),
            _ => Err(err),
        },
    }
}

const CONTROL_TYPES: &[&str] = &[
    "hello",
    "offer",
    "accept",
    "defer",
    "decline",
    "resume",
    "resume_ack",
    "progress",
    "delivered",
    "delivered_ack",
    "cancel",
    "cancel_ack",
    "error",
    "album_sync",
    "album_leave",
];

const LANE_TYPES: &[&str] = &["leaves", "manifest"];

/// Decodes a control-stream frame body.
pub fn decode_control(body: &[u8]) -> Result<ControlMessage, DecodeError> {
    decode_tagged(body, CONTROL_TYPES)
}

/// Decodes a lane-request frame body.
pub fn decode_lane_request(body: &[u8]) -> Result<LaneRequest, DecodeError> {
    decode_tagged(body, LANE_TYPES)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ids::TransferId;
    use crate::peer::{Accept, LeafRange, LeafRequest};

    #[test]
    fn frame_prefix_matches_body() {
        let msg = ControlMessage::Accept(Accept {
            transfer_id: TransferId([1; 16]),
        });
        let frame = encode_frame(&msg).expect("encodes");
        let len = frame_len([frame[0], frame[1], frame[2], frame[3]]).expect("within limit");
        assert_eq!(len, frame.len() - 4);
        assert_eq!(decode_control(&frame[4..]), Ok(msg));
    }

    #[test]
    fn oversized_frames_are_rejected_before_reading() {
        let too_big = (MAX_CONTROL_FRAME as u32 + 1).to_be_bytes();
        assert_eq!(
            frame_len(too_big),
            Err(DecodeError::TooLarge(MAX_CONTROL_FRAME + 1))
        );
    }

    #[test]
    fn unknown_message_types_are_reported_as_such() {
        #[derive(Serialize)]
        struct Future {
            #[serde(rename = "type")]
            ty: &'static str,
            body: u32,
        }
        let body = to_cbor(&Future {
            ty: "teleport",
            body: 1,
        })
        .expect("encodes");
        assert_eq!(
            decode_control(&body),
            Err(DecodeError::UnknownType("teleport".into()))
        );
        // A known type with a broken body is malformed, not unknown.
        let body = to_cbor(&Future {
            ty: "accept",
            body: 1,
        })
        .expect("encodes");
        assert!(matches!(
            decode_control(&body),
            Err(DecodeError::Malformed(_))
        ));
    }

    #[test]
    fn added_fields_are_ignored_and_missing_optional_fields_default() {
        // A newer peer adds `priority`; an older peer omits `zstd`.
        #[derive(Serialize)]
        struct NewerLeafRequest {
            transfer_id: TransferId,
            items: Vec<LeafRange>,
            priority: u8,
        }
        #[derive(Serialize)]
        struct Envelope {
            #[serde(rename = "type")]
            ty: &'static str,
            body: NewerLeafRequest,
        }
        let items = vec![LeafRange {
            file_index: 0,
            start: 0,
            end: 4,
        }];
        let body = to_cbor(&Envelope {
            ty: "leaves",
            body: NewerLeafRequest {
                transfer_id: TransferId([2; 16]),
                items: items.clone(),
                priority: 9,
            },
        })
        .expect("encodes");
        assert_eq!(
            decode_lane_request(&body),
            Ok(LaneRequest::Leaves(LeafRequest {
                transfer_id: TransferId([2; 16]),
                items,
                zstd: false,
            }))
        );
    }
}

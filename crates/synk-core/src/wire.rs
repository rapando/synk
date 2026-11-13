//! Frame I/O on network streams (`docs/PROTOCOL.md` §9): length-prefixed CBOR for
//! control messages and lane requests, `FrameHeader` + payload for lane responses.

use serde::Serialize;
use synk_proto::codec::{
    DecodeError, decode_control, decode_lane_request, encode_frame, frame_len,
};
use synk_proto::peer::{ControlMessage, FrameHeader, FrameHeaderError, LaneRequest};

use crate::net::{NetError, RecvHalf, SendHalf};

/// Largest error payload accepted in a lane `Error` frame.
pub(crate) const MAX_ERROR_PAYLOAD: u32 = 4096;

/// Frame I/O failure.
#[derive(Debug, thiserror::Error)]
pub(crate) enum WireError {
    /// Transport failure.
    #[error(transparent)]
    Net(#[from] NetError),
    /// A frame could not be decoded.
    #[error("bad frame: {0}")]
    Decode(#[from] DecodeError),
    /// A lane frame header is invalid.
    #[error("bad frame header: {0}")]
    Header(#[from] FrameHeaderError),
    /// A message could not be encoded (only if it exceeds the frame limit).
    #[error("could not encode a frame: {0}")]
    Encode(String),
}

/// Writes one length-prefixed CBOR frame.
pub(crate) async fn write_frame<T: Serialize>(s: &mut SendHalf, msg: &T) -> Result<(), WireError> {
    let frame = encode_frame(msg).map_err(|e| WireError::Encode(e.to_string()))?;
    s.write_all(&frame).await?;
    Ok(())
}

/// Reads one frame body; `None` when the stream ended cleanly between frames.
async fn read_body(r: &mut RecvHalf) -> Result<Option<Vec<u8>>, WireError> {
    let mut prefix = [0u8; 4];
    if !r.read_exact_or_end(&mut prefix).await? {
        return Ok(None);
    }
    let len = frame_len(prefix)?;
    let mut body = vec![0u8; len];
    r.read_exact(&mut body).await?;
    Ok(Some(body))
}

/// Result of reading a control frame.
#[derive(Debug)]
pub(crate) enum Incoming<T> {
    /// A decoded message.
    Msg(T),
    /// A well-formed frame of a type this version does not know (answer `Unsupported`).
    Unknown(String),
    /// The stream ended cleanly.
    End,
}

/// Reads one control message.
pub(crate) async fn read_control(r: &mut RecvHalf) -> Result<Incoming<ControlMessage>, WireError> {
    match read_body(r).await? {
        None => Ok(Incoming::End),
        Some(body) => match decode_control(&body) {
            Ok(m) => Ok(Incoming::Msg(m)),
            Err(DecodeError::UnknownType(t)) => Ok(Incoming::Unknown(t)),
            Err(e) => Err(e.into()),
        },
    }
}

/// Reads one lane request; `None` when the receiver finished the lane.
pub(crate) async fn read_lane_request(r: &mut RecvHalf) -> Result<Option<LaneRequest>, WireError> {
    match read_body(r).await? {
        None => Ok(None),
        Some(body) => Ok(Some(decode_lane_request(&body)?)),
    }
}

/// Writes a lane response header and its payload.
pub(crate) async fn write_lane_frame(
    s: &mut SendHalf,
    header: &FrameHeader,
    payload: &[u8],
) -> Result<(), WireError> {
    s.write_all(&header.encode()).await?;
    s.write_all(payload).await?;
    Ok(())
}

/// Reads a lane response header (payload validation is the caller's).
pub(crate) async fn read_lane_header(r: &mut RecvHalf) -> Result<FrameHeader, WireError> {
    let mut buf = [0u8; FrameHeader::LEN];
    r.read_exact(&mut buf).await?;
    Ok(FrameHeader::decode(&buf)?)
}

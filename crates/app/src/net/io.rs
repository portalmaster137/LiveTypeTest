//! Async frame I/O on tokio streams.
//!
//! `read_frame` returns `Ok(None)` on a clean EOF (peer closed without a partial frame),
//! matching the intended semantics of the Python `read_frame`. A truncated header or body
//! becomes `Err(FrameError::Truncated)`; an oversized frame becomes `Err(FrameError::Oversize)`.

use std::io;

use livechat_protocol::{DecodeError, EncodeError, Message, HEADER_LEN, MAX_FRAME_LEN};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

#[derive(Debug)]
pub enum FrameError {
    Io(io::Error),
    Encode(EncodeError),
    Decode(DecodeError),
    /// A length prefix exceeded [`MAX_FRAME_LEN`].
    Oversize(u32),
    /// The connection closed mid-frame (partial header or body).
    Truncated,
}

impl std::fmt::Display for FrameError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            FrameError::Io(e) => write!(f, "io: {e}"),
            FrameError::Encode(e) => write!(f, "encode: {e}"),
            FrameError::Decode(e) => write!(f, "decode: {e}"),
            FrameError::Oversize(len) => write!(f, "frame length {len} exceeds cap {MAX_FRAME_LEN}"),
            FrameError::Truncated => write!(f, "connection closed mid-frame"),
        }
    }
}

impl std::error::Error for FrameError {}

impl From<io::Error> for FrameError {
    fn from(e: io::Error) -> Self {
        // `read_exact` reports a clean short read as `UnexpectedEof`; we surface that as
        // a truncation rather than a generic I/O error so callers can tell the two apart.
        if e.kind() == io::ErrorKind::UnexpectedEof {
            FrameError::Truncated
        } else {
            FrameError::Io(e)
        }
    }
}

impl From<EncodeError> for FrameError {
    fn from(e: EncodeError) -> Self {
        FrameError::Encode(e)
    }
}

impl From<DecodeError> for FrameError {
    fn from(e: DecodeError) -> Self {
        FrameError::Decode(e)
    }
}

/// Write one frame (length header + JSON body) and flush.
pub async fn write_frame<W>(writer: &mut W, msg: &Message) -> Result<(), FrameError>
where
    W: AsyncWrite + Unpin,
{
    let frame = livechat_protocol::encode(msg)?;
    writer.write_all(&frame).await?;
    writer.flush().await?;
    Ok(())
}

/// Read one frame and deserialize it.
///
/// Returns `Ok(None)` on a clean EOF (the peer closed the connection at a frame boundary),
/// `Err(Truncated)` if the connection dropped mid-frame, and `Err(Oversize)` for an
/// oversized length prefix.
pub async fn read_frame<R>(reader: &mut R) -> Result<Option<Message>, FrameError>
where
    R: AsyncRead + Unpin,
{
    // Read the first header byte separately so a 0-byte read is an unambiguous clean EOF,
    // while a partial header (1-3 bytes) becomes a truncation.
    let mut first = [0u8; 1];
    loop {
        match reader.read(&mut first).await {
            Ok(0) => return Ok(None),
            Ok(_) => break,
            Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Err(FrameError::Truncated),
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(FrameError::Io(e)),
        }
    }

    let mut rest = [0u8; HEADER_LEN - 1];
    reader.read_exact(&mut rest).await?;
    let mut header = [0u8; HEADER_LEN];
    header[0] = first[0];
    header[1..].copy_from_slice(&rest);
    let len = u32::from_be_bytes(header);
    if len > MAX_FRAME_LEN {
        return Err(FrameError::Oversize(len));
    }

    let mut body = vec![0u8; len as usize];
    reader.read_exact(&mut body).await?;
    let msg = livechat_protocol::decode_body(&body)?;
    Ok(Some(msg))
}
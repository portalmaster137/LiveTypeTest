//! Wire protocol for livechat.
//!
//! Frames are length-prefixed JSON: a 4-byte big-endian unsigned length header followed
//! by that many bytes of UTF-8 JSON. Every message is a JSON object with a `type` field.
//!
//! The serialized bytes are **byte-for-byte identical** to the original Python implementation
//! (`json.dumps(asdict(msg), ensure_ascii=False)`): the `type` tag is emitted last and the
//! separators are `", "` / `": "`. This lets a Rust node talk to a running Python node.
//! Decoding is field-order-robust (internally-tagged), so Rust happily reads Python frames
//! regardless of any ordering differences.

use std::error::Error;
use std::fmt;

use serde::{Deserialize, Serialize};

/// Length of the frame header, in bytes (a big-endian `u32`).
pub const HEADER_LEN: usize = 4;

/// 1 MiB cap on a frame's JSON body. Buffers are short-lived text, so this is plenty.
pub const MAX_FRAME_LEN: u32 = 1 << 20;

// --- Messages ----------------------------------------------------------------

/// One roster entry inside a [`Message::Welcome`].
///
/// Field order matches Python (`asdict`) so the serialized JSON is byte-identical.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerRoster {
    pub id: String,
    pub name: String,
    pub text: String,
}

impl PeerRoster {
    /// Mirror of Python's `protocol.peer_snapshot`.
    pub fn new(id: impl Into<String>, name: impl Into<String>, text: impl Into<String>) -> Self {
        Self { id: id.into(), name: name.into(), text: text.into() }
    }
}

/// Every wire message. Deserialization uses serde's internally-tagged enum on the `type`
/// field, which is field-order-robust. Serialization is hand-written (see the [`Serialize`]
/// impl below) so the `type` tag is emitted **last** and the body matches Python's
/// `json.dumps(asdict(msg))` byte-for-byte.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Message {
    /// client -> host: introduce yourself and authenticate.
    Hello { name: String, password: String },
    /// host -> client: you're in; here is your id, assigned name, and current roster.
    Welcome { your_id: String, name: String, peers: Vec<PeerRoster> },
    /// host -> everyone else: a new peer appeared.
    Join { id: String, name: String },
    /// host -> everyone else: a peer disconnected.
    Leave { id: String },
    /// client -> host: "my buffer is now this text" (full state, every change).
    State { text: String },
    /// host -> everyone: "peer X's buffer is now this text" (relayed State).
    Peer { id: String, name: String, text: String },
    /// host -> client: rejected / kicked, with a reason. Connection then closes.
    Bye { reason: String },
}

/// Serialize a [`Message`] to JSON matching Python's `json.dumps(asdict(msg), ensure_ascii=False)`
/// exactly: declared-field order with `type` last, separators `", "` and `": "`.
impl Serialize for Message {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        use serde::ser::SerializeMap;

        let mut map = serializer.serialize_map(None)?;
        match self {
            Message::Hello { name, password } => {
                map.serialize_entry("name", name)?;
                map.serialize_entry("password", password)?;
                map.serialize_entry("type", "hello")?;
            }
            Message::Welcome { your_id, name, peers } => {
                map.serialize_entry("your_id", your_id)?;
                map.serialize_entry("name", name)?;
                map.serialize_entry("peers", peers)?;
                map.serialize_entry("type", "welcome")?;
            }
            Message::Join { id, name } => {
                map.serialize_entry("id", id)?;
                map.serialize_entry("name", name)?;
                map.serialize_entry("type", "join")?;
            }
            Message::Leave { id } => {
                map.serialize_entry("id", id)?;
                map.serialize_entry("type", "leave")?;
            }
            Message::State { text } => {
                map.serialize_entry("text", text)?;
                map.serialize_entry("type", "state")?;
            }
            Message::Peer { id, name, text } => {
                map.serialize_entry("id", id)?;
                map.serialize_entry("name", name)?;
                map.serialize_entry("text", text)?;
                map.serialize_entry("type", "peer")?;
            }
            Message::Bye { reason } => {
                map.serialize_entry("reason", reason)?;
                map.serialize_entry("type", "bye")?;
            }
        }
        map.end()
    }
}

// --- JSON formatter matching Python's `json.dumps` separators ------------------

/// A `serde_json` [`Formatter`](serde_json::ser::Formatter) whose separators match Python's
/// `json.dumps` defaults: `", "` between elements and `": "` after keys. Everything else is
/// the compact default (`{`, `}`, `[`, `]`, no trailing whitespace).
struct PythonFormatter;

impl serde_json::ser::Formatter for PythonFormatter {
    fn begin_array_value<W>(
        &mut self,
        writer: &mut W,
        first: bool,
    ) -> std::io::Result<()>
    where
        W: ?Sized + std::io::Write,
    {
        if !first {
            writer.write_all(b", ")?;
        }
        Ok(())
    }

    fn begin_object_key<W>(
        &mut self,
        writer: &mut W,
        first: bool,
    ) -> std::io::Result<()>
    where
        W: ?Sized + std::io::Write,
    {
        if !first {
            writer.write_all(b", ")?;
        }
        Ok(())
    }

    fn begin_object_value<W>(&mut self, writer: &mut W) -> std::io::Result<()>
    where
        W: ?Sized + std::io::Write,
    {
        writer.write_all(b": ")?;
        Ok(())
    }
}

/// Errors from [`encode`].
#[derive(Debug)]
pub enum EncodeError {
    /// JSON body exceeded [`MAX_FRAME_LEN`].
    Oversize { len: usize },
    /// JSON serialization failed.
    Json(serde_json::Error),
}

impl fmt::Display for EncodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            EncodeError::Oversize { len } => {
                write!(f, "frame too large: {len} > {MAX_FRAME_LEN}")
            }
            EncodeError::Json(e) => write!(f, "json encode error: {e}"),
        }
    }
}

impl Error for EncodeError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            EncodeError::Json(e) => Some(e),
            _ => None,
        }
    }
}

impl From<serde_json::Error> for EncodeError {
    fn from(e: serde_json::Error) -> Self {
        EncodeError::Json(e)
    }
}

/// Errors from [`decode_body`].
#[derive(Debug)]
pub enum DecodeError {
    /// JSON parsing or shape failed.
    Json(serde_json::Error),
}

impl fmt::Display for DecodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            DecodeError::Json(e) => write!(f, "json decode error: {e}"),
        }
    }
}

impl Error for DecodeError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            DecodeError::Json(e) => Some(e),
        }
    }
}

impl From<serde_json::Error> for DecodeError {
    fn from(e: serde_json::Error) -> Self {
        DecodeError::Json(e)
    }
}

// --- Frame encode / decode ---------------------------------------------------

/// Encode a message to its JSON body bytes, in the exact Python wire format.
pub fn body_bytes(msg: &Message) -> Result<Vec<u8>, serde_json::Error> {
    let mut buf = Vec::new();
    let mut ser = serde_json::Serializer::with_formatter(&mut buf, PythonFormatter);
    msg.serialize(&mut ser)?;
    Ok(buf)
}

/// Encode a message to a full frame: 4-byte big-endian length + JSON body.
pub fn encode(msg: &Message) -> Result<Vec<u8>, EncodeError> {
    let body = body_bytes(msg)?;
    if body.len() > MAX_FRAME_LEN as usize {
        return Err(EncodeError::Oversize { len: body.len() });
    }
    let mut out = Vec::with_capacity(HEADER_LEN + body.len());
    out.extend_from_slice(&(body.len() as u32).to_be_bytes());
    out.extend_from_slice(&body);
    Ok(out)
}

/// Deserialize a JSON body (no length header) into a [`Message`].
pub fn decode_body(body: &[u8]) -> Result<Message, DecodeError> {
    Ok(serde_json::from_slice(body)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A quick parity check: encoding a Hello must place `type` last and use Python's
    /// separators. The full byte-identity suite lives in `tests/golden.rs`.
    #[test]
    fn hello_body_matches_python_shape() {
        let body = body_bytes(&Message::Hello {
            name: "Bob".into(),
            password: "SECRET".into(),
        })
        .unwrap();
        assert_eq!(
            std::str::from_utf8(&body).unwrap(),
            r#"{"name": "Bob", "password": "SECRET", "type": "hello"}"#
        );
    }

    #[test]
    fn round_trip_all_variants() {
        let msgs = [
            Message::Hello { name: "Bob".into(), password: "p".into() },
            Message::Welcome {
                your_id: "c1".into(),
                name: "Bob".into(),
                peers: vec![PeerRoster::new("host", "Alice", "hi")],
            },
            Message::Join { id: "c2".into(), name: "Carol".into() },
            Message::Leave { id: "c2".into() },
            Message::State { text: "hi".into() },
            Message::Peer { id: "c2".into(), name: "Carol".into(), text: "x".into() },
            Message::Bye { reason: "nope".into() },
        ];
        for m in msgs {
            let body = body_bytes(&m).unwrap();
            let back = decode_body(&body).unwrap();
            assert_eq!(m, back);
        }
    }
}
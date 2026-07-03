//! Connection strings: a base64-encoded bundle of `host`/`port`/`password` the host generates
//! and clients paste to skip typing connection details. The display name is intentionally
//! **not** included — each client supplies its own.
//!
//! Format: `livechat1:<base64(json)>` where the JSON is `{"host","port","password"}`. The
//! versioned prefix lets the format evolve; the base64 is standard (`+`, `/`, `=` padding).

use anyhow::{anyhow, Result};
use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use serde::{Deserialize, Serialize};

/// Versioned prefix so the payload format can change later without ambiguity.
pub const PREFIX: &str = "livechat1:";

/// The details a client needs to reach and authenticate with a host.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConnectDetails {
    pub host: String,
    pub port: u16,
    pub password: String,
}

impl ConnectDetails {
    pub fn new(host: impl Into<String>, port: u16, password: impl Into<String>) -> Self {
        Self { host: host.into(), port, password: password.into() }
    }
}

/// Encode connection details into a shareable `livechat1:…` string.
pub fn encode(d: &ConnectDetails) -> String {
    // ConnectDetails is a plain struct of primitives — serialization can't fail in practice.
    let json = serde_json::to_string(d).expect("ConnectDetails serializes");
    format!("{PREFIX}{}", STANDARD.encode(json))
}

/// Decode a `livechat1:…` string (or a bare base64 payload) back into details. Trims
/// whitespace, so a string pasted with surrounding newlines/spaces decodes cleanly.
pub fn decode(input: &str) -> Result<ConnectDetails> {
    let trimmed = input.trim();
    // Accept either the prefixed form or a bare base64 payload (be lenient on input, strict on
    // contents): a bare payload is tried only if there's no prefix.
    let payload = trimmed.strip_prefix(PREFIX).unwrap_or(trimmed);
    let bytes = STANDARD.decode(payload).map_err(|e| anyhow!("invalid base64: {e}"))?;
    let details: ConnectDetails =
        serde_json::from_slice(&bytes).map_err(|e| anyhow!("invalid connection payload: {e}"))?;
    Ok(details)
}

/// True if `input` looks like a livechat connection string (starts with the prefix).
pub fn looks_like(s: &str) -> bool {
    s.trim().starts_with(PREFIX)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip() {
        let d = ConnectDetails::new("192.168.1.10", 5000, "p@ss w/rd");
        let s = encode(&d);
        assert!(s.starts_with(PREFIX), "got {s}");
        assert_eq!(decode(&s).unwrap(), d);
    }

    #[test]
    fn decode_trims_whitespace() {
        let d = ConnectDetails::new("example.com", 7000, "SECRET");
        let s = encode(&d);
        assert_eq!(decode(&format!("  {s}\n")).unwrap(), d);
    }

    #[test]
    fn decode_rejects_garbage() {
        assert!(decode("not a connection string").is_err());
        assert!(decode("livechat1:!!!notbase64!!!").is_err());
    }

    #[test]
    fn encode_omits_name() {
        let d = ConnectDetails::new("host", 5000, "pw");
        let s = encode(&d);
        let json = String::from_utf8(STANDARD.decode(s.strip_prefix(PREFIX).unwrap()).unwrap()).unwrap();
        assert!(json.contains("\"host\""));
        assert!(json.contains("\"port\""));
        assert!(json.contains("\"password\""));
        assert!(!json.contains("name"));
    }
}
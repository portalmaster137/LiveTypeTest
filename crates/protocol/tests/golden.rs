//! Byte-identity gate: `encode` must reproduce the exact frame bytes the Python
//! `livechat.protocol` emits, and `decode_body` must round-trip them back.
//!
//! The `*_frame` hex strings below were captured by running the original Python app's
//! `protocol.encode(...)` on the corresponding messages (length-prefixed: 4-byte BE
//! length + JSON body). If any of these break, byte-compatibility with the Python node
//! has regressed.

use livechat_protocol::{decode_body, encode, Message, PeerRoster};

fn hex_to_bytes(hex: &str) -> Vec<u8> {
    (0..hex.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap())
        .collect()
}

/// One case: the Rust message, the exact Python frame bytes, and (optionally) the body
/// slice length so we can also assert round-trip via `decode_body`.
struct Case {
    name: &'static str,
    msg: Message,
    frame_hex: &'static str,
}

fn cases() -> Vec<Case> {
    vec![
        Case {
            name: "hello",
            msg: Message::Hello { name: "Bob".into(), password: "SECRET".into() },
            frame_hex:
                "000000367b226e616d65223a2022426f62222c202270617373776f7264223a2022534543524554222c202274797065223a202268656c6c6f227d",
        },
        Case {
            name: "welcome",
            msg: Message::Welcome {
                your_id: "c1".into(),
                name: "Bob".into(),
                peers: vec![
                    PeerRoster::new("host", "Alice", "hi"),
                    PeerRoster::new("c2", "Carol", ""),
                ],
            },
            frame_hex:
                "000000987b22796f75725f6964223a20226331222c20226e616d65223a2022426f62222c20227065657273223a205b7b226964223a2022686f7374222c20226e616d65223a2022416c696365222c202274657874223a20226869227d2c207b226964223a20226332222c20226e616d65223a20224361726f6c222c202274657874223a2022227d5d2c202274797065223a202277656c636f6d65227d",
        },
        Case {
            name: "join",
            msg: Message::Join { id: "c2".into(), name: "Carol".into() },
            frame_hex:
                "0000002d7b226964223a20226332222c20226e616d65223a20224361726f6c222c202274797065223a20226a6f696e227d",
        },
        Case {
            name: "leave",
            msg: Message::Leave { id: "c2".into() },
            frame_hex:
                "0000001d7b226964223a20226332222c202274797065223a20226c65617665227d",
        },
        Case {
            name: "state",
            msg: Message::State { text: "hello world".into() },
            frame_hex:
                "000000287b2274657874223a202268656c6c6f20776f726c64222c202274797065223a20227374617465227d",
        },
        Case {
            name: "peer",
            msg: Message::Peer { id: "c2".into(), name: "Carol".into(), text: "typing…".into() },
            frame_hex:
                "000000427b226964223a20226332222c20226e616d65223a20224361726f6c222c202274657874223a2022747970696e67e280a6222c202274797065223a202270656572227d",
        },
        Case {
            name: "bye",
            msg: Message::Bye { reason: "wrong password".into() },
            frame_hex:
                "0000002b7b22726561736f6e223a202277726f6e672070617373776f7264222c202274797065223a2022627965227d",
        },
        Case {
            name: "state_empty",
            msg: Message::State { text: "".into() },
            frame_hex:
                "0000001d7b2274657874223a2022222c202274797065223a20227374617465227d",
        },
        Case {
            name: "state_unicode",
            msg: Message::State { text: "héllo wörld 日本語 emoji🚀".into() },
            frame_hex:
                "0000003e7b2274657874223a202268c3a96c6c6f2077c3b6726c6420e697a5e69cace8aa9e20656d6f6a69f09f9a80222c202274797065223a20227374617465227d",
        },
    ]
}

#[test]
fn encode_matches_python_bytes() {
    for c in cases() {
        let want = hex_to_bytes(c.frame_hex);
        let got = encode(&c.msg).expect("encode must succeed");
        assert_eq!(got, want, "encode({}) byte mismatch with Python frame", c.name);
    }
}

#[test]
fn decode_round_trips_python_frames() {
    for c in cases() {
        let frame = hex_to_bytes(c.frame_hex);
        // Skip the 4-byte length header, decode the JSON body.
        let body = &frame[4..];
        let back = decode_body(body).expect("decode_body must succeed");
        assert_eq!(back, c.msg, "decode_body({}) did not round-trip", c.name);
    }
}

#[test]
fn encode_oversize_rejected() {
    // A body just over the cap must be rejected before framing.
    let huge = Message::State { text: "x".repeat((livechat_protocol::MAX_FRAME_LEN as usize) + 1) };
    let err = encode(&huge).unwrap_err();
    assert!(matches!(err, livechat_protocol::EncodeError::Oversize { .. }));
}
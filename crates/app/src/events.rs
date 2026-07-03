//! The channel boundary between the network layer (host/client) and the UI.
//!
//! This replaces the Python `iface.py` `ChatSink`/`Transport`. The network task pushes
//! [`UiEvent`]s to the UI over an `mpsc` channel; the UI pushes [`UiCommand`]s back over
//! another. Dropping the command sender (or sending `Shutdown`) makes the network task's
//! `recv()` return `None` and triggers graceful teardown.

use std::fmt;

/// Network -> UI events (one per `ChatSink` callback in the Python app).
#[derive(Debug, Clone)]
pub enum UiEvent {
    /// Connected and accepted; `your_id` is this participant's box id, `name` the
    /// (possibly de-duplicated) display name the host assigned.
    Welcome { your_id: String, name: String },
    /// A peer box should appear (other than yourself).
    Join { peer_id: String, name: String },
    /// A peer box should disappear.
    Leave { peer_id: String },
    /// A peer's live buffer changed; update that box's text.
    Peer { peer_id: String, name: String, text: String },
    /// Host refused the connection (e.g. wrong password).
    Rejected { reason: String },
    /// The host's shareable connection string (`livechat1:…`); rendered on a dedicated line so
    /// the host can copy it to hand out to clients.
    ConnectString { text: String },
    /// Free-form status line (listening, connecting, disconnected, ...).
    Status { text: String },
    /// The connection was lost and is not coming back.
    Disconnected,
}

/// UI -> network commands. `Transport.send_state(text)` becomes `SendState`; quitting
/// becomes `Shutdown` (or simply dropping the sender).
#[derive(Debug, Clone)]
pub enum UiCommand {
    SendState { text: String },
    Shutdown,
}

impl fmt::Display for UiEvent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            UiEvent::Welcome { your_id, name } => write!(f, "welcome: you are {your_id} ({name})"),
            UiEvent::Join { peer_id, name } => write!(f, "join: {peer_id} = {name}"),
            UiEvent::Leave { peer_id } => write!(f, "leave: {peer_id}"),
            UiEvent::Peer { peer_id, name, text } => {
                write!(f, "peer {peer_id} ({name}): {:?}", text)
            }
            UiEvent::Rejected { reason } => write!(f, "rejected: {reason}"),
            UiEvent::ConnectString { text } => write!(f, "connect: {text}"),
            UiEvent::Status { text } => write!(f, "status: {text}"),
            UiEvent::Disconnected => write!(f, "disconnected"),
        }
    }
}
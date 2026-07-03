//! The host: a TCP server that is also a chat participant.
//!
//! Mirrors the Python `host.py`. Concurrency is an **actor**: a single `actor_loop` task owns
//! the peer map and mutates it with no locks (mirroring Python's single-event-loop property).
//! Each accepted connection spawns a `handle_conn` task (owns the read half + a per-conn
//! bounded write channel fed to a writer task). Connection tasks send [`HostCmd`]s to the
//! actor; the actor applies them, fans frames out to per-conn write channels, and pushes
//! [`UiEvent`]s to the host UI. The host's own typing arrives as
//! [`UiCommand::SendState`] and is translated to [`HostCmd::HostSendState`].
//!
//! The host is itself a participant with fixed id [`HOST_ID`] and seeds its own roster entry
//! on startup.

use std::collections::{HashMap, HashSet};

use livechat_protocol::{Message, PeerRoster};
use tokio::io::AsyncWriteExt;
use tokio::net::tcp::OwnedWriteHalf;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, oneshot};
use tracing::{debug, info, warn};

use crate::events::{UiCommand, UiEvent};
use crate::net::io::{read_frame, write_frame};

/// The host participant's fixed id; never assigned to a client.
pub const HOST_ID: &str = "host";

/// Default bind address: listen on all interfaces so internet clients can reach it.
pub const DEFAULT_BIND: &str = "0.0.0.0";

/// Per-connection outbound frame channel capacity. Bounded so a slow client can't rack up
/// unbounded memory; on overflow we drop the frame (logged) — a small, deliberate deviation
/// from Python's unbounded fire-and-forget send tasks, chosen to bound memory.
const OUT_CHAN_CAP: usize = 256;

/// Host connection parameters.
pub struct HostConfig {
    pub port: u16,
    pub password: String,
    pub name: String,
    pub bind: String,
    /// Shareable connection string the host renders for clients to paste. Pre-built by the
    /// caller (it depends on the *advertised* address, not the bind address) and simply emitted
    /// to the UI here.
    pub connect: Option<String>,
}

/// In-memory state for one participant (a client connection or the host itself).
struct PeerInfo {
    name: String,
    text: String,
    /// Outbound frame channel; `None` for the host's own entry.
    out: Option<mpsc::Sender<Message>>,
}

/// Commands the actor processes (from connection tasks and the host UI).
enum HostCmd {
    /// First frame from a connection: introduce + authenticate. The actor replies on
    /// `reply` and, if accepted, stores `out` as the peer's write channel.
    Hello {
        name: String,
        password: String,
        out: mpsc::Sender<Message>,
        reply: oneshot::Sender<HelloReply>,
    },
    /// A connected client's buffer changed.
    State { from: String, text: String },
    /// The host UI's own buffer changed.
    HostSendState { text: String },
    /// A connection ended (EOF or read error).
    ConnGone { id: String },
    /// Stop the host.
    Shutdown,
}

/// The actor's response to a `Hello`.
enum HelloReply {
    Accepted { cid: String },
    Rejected,
}

/// Run the host: bind, spawn the accept loop and the UI-command forwarder, then drive the
/// actor until shutdown. Pushes [`UiEvent`]s to `event_tx`; consumes [`UiCommand`]s from
/// `cmd_rx`.
pub async fn run(
    cfg: HostConfig,
    event_tx: mpsc::Sender<UiEvent>,
    cmd_rx: mpsc::Receiver<UiCommand>,
) {
    let listener = match TcpListener::bind((cfg.bind.as_str(), cfg.port)).await {
        Ok(l) => l,
        Err(e) => {
            let _ = event_tx
                .send(UiEvent::Status { text: format!("failed to bind {}:{}: {e}", cfg.bind, cfg.port) })
                .await;
            let _ = event_tx.send(UiEvent::Disconnected).await;
            return;
        }
    };
    let local = listener.local_addr().ok();

    let (actor_tx, actor_rx) = mpsc::channel::<HostCmd>(128);

    // Surface the shareable connection string (if the caller built one) before anything else.
    if let Some(s) = cfg.connect {
        let _ = event_tx.send(UiEvent::ConnectString { text: s }).await;
    }

    // Forward UI commands (SendState -> HostSendState, Shutdown -> Shutdown) to the actor.
    tokio::spawn(forward_ui(cmd_rx, actor_tx.clone()));

    // Stop-accepting signal for the accept loop.
    let (stop_tx, stop_rx) = mpsc::channel::<()>(1);
    tokio::spawn(accept_loop(listener, actor_tx.clone(), stop_rx));

    actor_loop(actor_rx, event_tx, cfg.password, cfg.name, local, stop_tx).await;
}

/// Accept connections and spawn a `handle_conn` task per socket, until the actor signals stop.
async fn accept_loop(
    listener: TcpListener,
    actor_tx: mpsc::Sender<HostCmd>,
    mut stop_rx: mpsc::Receiver<()>,
) {
    loop {
        tokio::select! {
            biased;
            _ = stop_rx.recv() => break,
            res = listener.accept() => match res {
                Ok((stream, addr)) => {
                    debug!("accepted {addr}");
                    tokio::spawn(handle_conn(stream, actor_tx.clone()));
                }
                Err(e) => {
                    warn!("accept failed: {e}");
                    break;
                }
            },
        }
    }
}

/// Translate UI commands into actor commands. When the UI drops its sender, shut down.
async fn forward_ui(mut cmd_rx: mpsc::Receiver<UiCommand>, actor_tx: mpsc::Sender<HostCmd>) {
    while let Some(cmd) = cmd_rx.recv().await {
        match cmd {
            UiCommand::SendState { text } => {
                let _ = actor_tx.send(HostCmd::HostSendState { text }).await;
            }
            UiCommand::Shutdown => {
                let _ = actor_tx.send(HostCmd::Shutdown).await;
                return;
            }
        }
    }
    let _ = actor_tx.send(HostCmd::Shutdown).await;
}

/// The actor: owns the peer map, applies commands, fans out frames, emits UI events.
async fn actor_loop(
    mut actor_rx: mpsc::Receiver<HostCmd>,
    event_tx: mpsc::Sender<UiEvent>,
    password: String,
    host_name: String,
    local: Option<std::net::SocketAddr>,
    stop_tx: mpsc::Sender<()>,
) {
    let mut peers: HashMap<String, PeerInfo> = HashMap::new();
    peers.insert(
        HOST_ID.to_string(),
        PeerInfo { name: host_name.clone(), text: String::new(), out: None },
    );
    let mut next_id = 1usize;

    let addr_str = local.map(|a| a.to_string()).unwrap_or_else(|| "?".into());
    let _ = event_tx
        .send(UiEvent::Status {
            text: format!("hosting as {:?} on {addr_str}  (password set)", host_name),
        })
        .await;
    let _ = event_tx
        .send(UiEvent::Welcome { your_id: HOST_ID.to_string(), name: host_name.clone() })
        .await;

    while let Some(cmd) = actor_rx.recv().await {
        match cmd {
            HostCmd::Hello { name, password: pw, out, reply } => {
                if pw != password {
                    info!("reject: bad password");
                    enqueue(&out, Message::Bye { reason: "wrong password".into() }, "?");
                    let _ = reply.send(HelloReply::Rejected);
                    continue;
                }
                let cid = format!("c{next_id}");
                next_id += 1;
                let assigned = unique_name(&name, &cid, &peers);
                info!("join as {assigned:?}");

                // Roster = everyone currently present (incl. host), i.e. everyone except the
                // newcomer (not inserted yet).
                let roster: Vec<PeerRoster> = peers
                    .iter()
                    .map(|(id, p)| PeerRoster::new(id.clone(), p.name.clone(), p.text.clone()))
                    .collect();
                enqueue(&out, Message::Welcome {
                    your_id: cid.clone(),
                    name: assigned.clone(),
                    peers: roster,
                }, &cid);

                peers.insert(
                    cid.clone(),
                    PeerInfo { name: assigned.clone(), text: String::new(), out: Some(out) },
                );

                broadcast(&peers, &Message::Join { id: cid.clone(), name: assigned.clone() }, &cid);
                let _ = event_tx
                    .send(UiEvent::Join { peer_id: cid.clone(), name: assigned.clone() })
                    .await;
                let _ = reply.send(HelloReply::Accepted { cid });
            }
            HostCmd::State { from, text } => {
                if let Some(info) = peers.get_mut(&from) {
                    info.text = text.clone();
                    let name = info.name.clone();
                    let _ = event_tx
                        .send(UiEvent::Peer { peer_id: from.clone(), name: name.clone(), text: text.clone() })
                        .await;
                    broadcast(&peers, &Message::Peer { id: from.clone(), name, text }, &from);
                }
            }
            HostCmd::HostSendState { text } => {
                if let Some(info) = peers.get_mut(HOST_ID) {
                    info.text = text.clone();
                }
                // Fan out to all clients; do NOT echo to the host UI (it owns its buffer),
                // matching Python's `send_state`.
                broadcast(&peers, &Message::Peer { id: HOST_ID.to_string(), name: host_name.clone(), text }, HOST_ID);
            }
            HostCmd::ConnGone { id } => {
                if id == HOST_ID {
                    continue;
                }
                if peers.remove(&id).is_some() {
                    let _ = event_tx.send(UiEvent::Leave { peer_id: id.clone() }).await;
                    broadcast(&peers, &Message::Leave { id: id.clone() }, &id);
                }
            }
            HostCmd::Shutdown => break,
        }
    }

    // Stop accepting; dropping `peers` drops every per-conn `out` sender, which closes the
    // write halves and lets the connection tasks finish.
    let _ = stop_tx.send(()).await;
}

/// Handle one connection: read Hello, authenticate via the actor, then relay `State` frames.
async fn handle_conn(stream: TcpStream, actor_tx: mpsc::Sender<HostCmd>) {
    let (mut rd, wr) = stream.into_split();
    let (out_tx, out_rx) = mpsc::channel::<Message>(OUT_CHAN_CAP);
    let _writer = tokio::spawn(write_loop(wr, out_rx));

    // 1. Read + validate the Hello (first frame must be a Hello).
    let (name, password) = match read_frame(&mut rd).await {
        Ok(Some(Message::Hello { name, password })) => (name, password),
        Ok(Some(_)) => {
            // Non-Hello first frame -> reject, mirroring Python's `not isinstance(hello, Hello)`.
            enqueue(&out_tx, Message::Bye { reason: "wrong password".into() }, "?");
            return;
        }
        Ok(None) | Err(_) => return,
    };

    // 2. Ask the actor to authenticate + admit us.
    let (reply_tx, reply_rx) = oneshot::channel::<HelloReply>();
    if actor_tx
        .send(HostCmd::Hello { name, password, out: out_tx.clone(), reply: reply_tx })
        .await
        .is_err()
    {
        return;
    }
    let cid = match reply_rx.await {
        Ok(HelloReply::Accepted { cid, .. }) => cid,
        Ok(HelloReply::Rejected) | Err(_) => return, // actor already sent Bye
    };

    // 3. Relay loop.
    loop {
        match read_frame(&mut rd).await {
            Ok(Some(Message::State { text })) => {
                let _ = actor_tx.send(HostCmd::State { from: cid.clone(), text }).await;
            }
            Ok(Some(_)) => continue, // ignore unexpected types (Python ignores unknowns)
            Ok(None) => break,        // clean EOF
            Err(e) => {
                debug!("conn {cid} read ended: {e}");
                break;
            }
        }
    }
    let _ = actor_tx.send(HostCmd::ConnGone { id: cid }).await;
    // `out_tx` (and the actor's clone, dropped on ConnGone) go away here -> writer drains + exits.
}

/// Per-connection writer: drain the outbound channel and write frames; exit when all senders
/// drop (closing the write half).
async fn write_loop(mut wr: OwnedWriteHalf, mut out_rx: mpsc::Receiver<Message>) {
    while let Some(msg) = out_rx.recv().await {
        if write_frame(&mut wr, &msg).await.is_err() {
            break;
        }
    }
    let _ = wr.shutdown().await;
}

/// Try to enqueue a frame; drop (logged) if the per-conn channel is full.
fn enqueue(tx: &mpsc::Sender<Message>, msg: Message, who: &str) {
    if let Err(e) = tx.try_send(msg) {
        warn!("drop frame to {who}: {e}");
    }
}

/// Send `msg` to every connected client except `exclude` (and the host, which has no `out`).
fn broadcast(peers: &HashMap<String, PeerInfo>, msg: &Message, exclude: &str) {
    for (id, p) in peers {
        if id.as_str() == exclude {
            continue;
        }
        if let Some(tx) = &p.out {
            enqueue(tx, msg.clone(), id);
        }
    }
}

/// Disambiguate a name collision by appending the short client id. Mirrors Python's
/// `_unique_name`: empty/whitespace names become `anon-<cid[-4:]>`; collisions become
/// `<name> (<cid[-4:]>)`.
fn unique_name(wanted: &str, cid: &str, peers: &HashMap<String, PeerInfo>) -> String {
    let cid_short = if cid.len() >= 4 { &cid[cid.len() - 4..] } else { cid };
    let base = wanted.trim();
    let base = if base.is_empty() {
        format!("anon-{cid_short}")
    } else {
        base.to_string()
    };
    let names: HashSet<&str> =
        peers.iter().filter(|(i, _)| i.as_str() != cid).map(|(_, p)| p.name.as_str()).collect();
    if names.contains(base.as_str()) {
        format!("{base} ({cid_short})")
    } else {
        base
    }
}
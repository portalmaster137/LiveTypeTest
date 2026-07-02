//! The client: connects to a host, authenticates, and relays live typing both ways.
//!
//! Mirrors the Python `client.py`. The client sends its own buffer as `state` (coalesced so a
//! burst of keystrokes becomes a single frame, one per ~16ms) and renders the host's relayed
//! `peer`/`join`/`leave` events as [`UiEvent`]s.

use std::time::Duration;

use livechat_protocol::Message;
use std::pin::Pin;
use tokio::net::TcpStream;
use tokio::sync::mpsc;
use tokio::time::Sleep;
use tracing::debug;

use crate::events::{UiCommand, UiEvent};
use crate::net::io::{read_frame, write_frame};

/// Coalesce rapid keystrokes into one frame per window. 16ms ≈ one frame at 60fps and keeps
/// the wire quiet without introducing perceptible lag.
pub const COALESCE: Duration = Duration::from_millis(16);

/// Connection parameters.
pub struct ClientConfig {
    pub host: String,
    pub port: u16,
    pub name: String,
    pub password: String,
}

/// Run the client network task. Pushes [`UiEvent`]s to `event_tx`; consumes [`UiCommand`]s
/// from `cmd_rx` (dropping the sender or sending `Shutdown` ends the task). The task returns
/// when the connection ends or the UI shuts down.
pub async fn run(
    cfg: ClientConfig,
    event_tx: mpsc::Sender<UiEvent>,
    mut cmd_rx: mpsc::Receiver<UiCommand>,
) {
    let _ = event_tx
        .send(UiEvent::Status {
            text: format!("connecting to {}:{} as {:?}...", cfg.host, cfg.port, cfg.name),
        })
        .await;

    let stream = match TcpStream::connect((cfg.host.as_str(), cfg.port)).await {
        Ok(s) => s,
        Err(e) => {
            let _ = event_tx
                .send(UiEvent::Status { text: format!("connection failed: {e}") })
                .await;
            let _ = event_tx.send(UiEvent::Disconnected).await;
            return;
        }
    };
    let _ = stream.set_nodelay(true);
    let (mut rd, mut wr) = stream.into_split();

    // 1. Authenticate.
    if let Err(e) = write_frame(
        &mut wr,
        &Message::Hello { name: cfg.name.clone(), password: cfg.password.clone() },
    )
    .await
    {
        handshake_error(&event_tx, &e).await;
        return;
    }

    // 2. Read Welcome / Bye (or fail).
    let first = match read_frame(&mut rd).await {
        Ok(Some(msg)) => msg,
        Ok(None) => {
            let _ = event_tx.send(UiEvent::Disconnected).await;
            return;
        }
        Err(e) => {
            handshake_error(&event_tx, &e).await;
            return;
        }
    };
    match first {
        Message::Bye { reason } => {
            let _ = event_tx.send(UiEvent::Rejected { reason }).await;
            let _ = event_tx.send(UiEvent::Disconnected).await;
            return;
        }
        Message::Welcome { your_id, name, peers } => {
            let n_others = peers.len();
            let _ = event_tx
                .send(UiEvent::Welcome { your_id: your_id.clone(), name })
                .await;
            for p in peers {
                if p.id == your_id {
                    continue;
                }
                let _ = event_tx
                    .send(UiEvent::Join { peer_id: p.id.clone(), name: p.name.clone() })
                    .await;
                if !p.text.is_empty() {
                    let _ = event_tx
                        .send(UiEvent::Peer { peer_id: p.id, name: p.name, text: p.text })
                        .await;
                }
            }
            let _ = event_tx
                .send(UiEvent::Status {
                    text: format!("connected — {n_others} other(s) online"),
                })
                .await;
        }
        other => {
            let _ = event_tx
                .send(UiEvent::Status {
                    text: format!("protocol error: expected welcome, got {other:?}"),
                })
                .await;
            let _ = event_tx.send(UiEvent::Disconnected).await;
            return;
        }
    };

    // 3. Spawn the reader; run the coalesced sender here.
    let (done_tx, mut done_rx) = mpsc::channel::<()>(1);
    let reader_event_tx = event_tx.clone();
    let read_task = tokio::spawn(async move {
        loop {
            match read_frame(&mut rd).await {
                Ok(Some(Message::Join { id, name })) => {
                    let _ = reader_event_tx.send(UiEvent::Join { peer_id: id, name }).await;
                }
                Ok(Some(Message::Leave { id })) => {
                    let _ = reader_event_tx.send(UiEvent::Leave { peer_id: id }).await;
                }
                Ok(Some(Message::Peer { id, name, text })) => {
                    let _ =
                        reader_event_tx.send(UiEvent::Peer { peer_id: id, name, text }).await;
                }
                Ok(Some(Message::Bye { reason })) => {
                    let _ = reader_event_tx.send(UiEvent::Rejected { reason }).await;
                    break;
                }
                Ok(Some(_)) => {
                    // Unexpected mid-stream type; ignore (Python ignores unknowns).
                    debug!("ignoring unexpected mid-stream message");
                    continue;
                }
                Ok(None) => break, // clean EOF
                Err(e) => {
                    debug!("read ended: {e}");
                    break;
                }
            }
        }
        let _ = done_tx.send(()).await;
    });

    // Coalesce loop: latest-wins, at most one State per ~16ms, no frame when idle.
    let outcome = coalesce_sender(&mut wr, &mut cmd_rx, &mut done_rx).await;

    // Teardown.
    read_task.abort();
    if !matches!(outcome, CoalesceOutcome::Quit) {
        // The connection ended (peer disconnect, Bye, or read error) — mirror the Python
        // `finally: on_disconnect`. On an app-initiated `Shutdown` we stay quiet, matching
        // the Python `CancelledError` path.
        let _ = event_tx.send(UiEvent::Disconnected).await;
    }
}

/// Why the coalesce loop exited.
#[derive(Debug)]
enum CoalesceOutcome {
    /// The reader task reported the connection ended.
    ReaderDone,
    /// The UI sent `Shutdown` (or dropped the sender).
    Quit,
    /// A `State` write failed — the connection is dead.
    WriteFailed,
}

/// Coalesced sender: drains [`UiCommand::SendState`] from `cmd_rx` and writes at most one
/// `State` frame per [`COALESCE`] window, latest-wins, none when idle. Exits when the reader
/// signals done, the UI shuts down, or a write fails. Extracted so the coalesce logic is
/// unit-testable against an in-memory writer.
async fn coalesce_sender<W>(
    wr: &mut W,
    cmd_rx: &mut mpsc::Receiver<UiCommand>,
    done_rx: &mut mpsc::Receiver<()>,
) -> CoalesceOutcome
where
    W: tokio::io::AsyncWrite + Unpin,
{
    let mut pending: Option<String> = None;
    let mut timer: Option<Pin<Box<Sleep>>> = None;
    loop {
        tokio::select! {
            biased;
            _ = done_rx.recv() => return CoalesceOutcome::ReaderDone,
            cmd = cmd_rx.recv() => match cmd {
                Some(UiCommand::SendState { text }) => {
                    pending = Some(text);
                    if timer.is_none() {
                        timer = Some(Box::pin(tokio::time::sleep(COALESCE)));
                    }
                }
                Some(UiCommand::Shutdown) | None => return CoalesceOutcome::Quit,
            },
            () = async { timer.as_mut().unwrap().as_mut().await }, if timer.is_some() => {
                timer = None;
                if let Some(text) = pending.take() {
                    if write_frame(wr, &Message::State { text }).await.is_err() {
                        return CoalesceOutcome::WriteFailed;
                    }
                }
            }
        }
    }
}

async fn handshake_error(event_tx: &mpsc::Sender<UiEvent>, e: &crate::net::io::FrameError) {
    let _ = event_tx
        .send(UiEvent::Status { text: format!("handshake error: {e}") })
        .await;
    let _ = event_tx.send(UiEvent::Disconnected).await;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::net::io::read_frame;
    use tokio::io::duplex;

    /// Read all frames from `server` until it sees EOF (i.e. the writer end was dropped).
    async fn drain_frames(server: &mut (impl tokio::io::AsyncRead + Unpin)) -> Vec<Message> {
        let mut out = Vec::new();
        loop {
            match read_frame(server).await {
                Ok(Some(m)) => out.push(m),
                Ok(None) => break,
                Err(e) => panic!("read error while draining: {e}"),
            }
        }
        out
    }

    #[tokio::test]
    async fn coalesce_burst_into_one_frame() {
        let (client, mut server) = duplex(8192);
        let (cmd_tx, mut cmd_rx) = mpsc::channel::<UiCommand>(16);
        let (_done_tx, mut done_rx) = mpsc::channel::<()>(1);

        let mut client = client;
        let handle = tokio::spawn(async move {
            let outcome = coalesce_sender(&mut client, &mut cmd_rx, &mut done_rx).await;
            (outcome, client)
        });

        // Fire five rapid SendStates within one coalesce window.
        for i in 0..5 {
            cmd_tx
                .send(UiCommand::SendState { text: format!("msg{i}") })
                .await
                .unwrap();
        }
        // Wait past the 16ms window so the single timer fires once.
        tokio::time::sleep(Duration::from_millis(40)).await;
        cmd_tx.send(UiCommand::Shutdown).await.unwrap();

        let (outcome, client) = handle.await.unwrap();
        assert!(matches!(outcome, CoalesceOutcome::Quit), "got {outcome:?}");
        drop(client); // close the writer end so the reader sees EOF

        let frames = drain_frames(&mut server).await;
        assert_eq!(
            frames.len(),
            1,
            "expected exactly one coalesced frame, got {frames:?}"
        );
        assert_eq!(frames[0], Message::State { text: "msg4".into() }); // latest wins
    }

    #[tokio::test]
    async fn coalesce_idle_sends_nothing() {
        let (client, mut server) = duplex(8192);
        let (cmd_tx, mut cmd_rx) = mpsc::channel::<UiCommand>(16);
        let (_done_tx, mut done_rx) = mpsc::channel::<()>(1);

        let mut client = client;
        let handle = tokio::spawn(async move {
            let outcome = coalesce_sender(&mut client, &mut cmd_rx, &mut done_rx).await;
            (outcome, client)
        });

        // Idle for a while, then quit — nothing should ever have been written.
        tokio::time::sleep(Duration::from_millis(40)).await;
        cmd_tx.send(UiCommand::Shutdown).await.unwrap();

        let (outcome, client) = handle.await.unwrap();
        assert!(matches!(outcome, CoalesceOutcome::Quit));
        drop(client);
        let frames = drain_frames(&mut server).await;
        assert!(frames.is_empty(), "idle produced frames: {frames:?}");
    }
}
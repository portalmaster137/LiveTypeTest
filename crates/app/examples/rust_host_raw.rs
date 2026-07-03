//! A raw (no-TUI) host driver for cross-testing the Rust host against Python or Rust clients.
//!
//! Usage:
//!   cargo run --example rust_host_raw -- --port 5000 --password SECRET --name Alice
//!
//! Prints every [`UiEvent`] the host emits and sends each line you type on stdin as the host's
//! own `SendState` (so clients see the host typing live).

use std::time::Duration;

use livechat::events::{UiCommand, UiEvent};
use livechat::net::host::{run, HostConfig, DEFAULT_BIND};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::sync::mpsc;

#[tokio::main]
async fn main() {
    let args = parse_args();
    let (event_tx, mut event_rx) = mpsc::channel::<UiEvent>(64);
    let (cmd_tx, cmd_rx) = mpsc::channel::<UiCommand>(64);

    tokio::spawn(run(
        HostConfig {
            port: args.port,
            password: args.password,
            name: args.name,
            bind: args.bind,
            connect: None,
        },
        event_tx,
        cmd_rx,
    ));

    let printer = tokio::spawn(async move {
        while let Some(ev) = event_rx.recv().await {
            println!("[event] {ev}");
        }
    });

    let stdin_cmd_tx = cmd_tx.clone();
    let stdin_task = tokio::spawn(async move {
        let stdin = tokio::io::stdin();
        let mut reader = BufReader::new(stdin);
        let mut line = String::new();
        loop {
            line.clear();
            match reader.read_line(&mut line).await {
                Ok(0) => break,
                Ok(_) => {
                    let trimmed = line.trim_end_matches(['\n', '\r']);
                    let _ = stdin_cmd_tx
                        .send(UiCommand::SendState { text: trimmed.to_string() })
                        .await;
                }
                Err(e) => {
                    eprintln!("stdin error: {e}");
                    break;
                }
            }
        }
    });

    // On stdin EOF, flush the last coalesced State, then shut down.
    let _ = stdin_task.await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    let _ = cmd_tx.send(UiCommand::Shutdown).await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    printer.abort();
}

struct Args {
    port: u16,
    bind: String,
    name: String,
    password: String,
}

fn parse_args() -> Args {
    let mut port: u16 = 5000;
    let mut bind = DEFAULT_BIND.to_string();
    let mut name = None;
    let mut password = None;
    let mut it = std::env::args().skip(1);
    while let Some(a) = it.next() {
        match a.as_str() {
            "--port" => port = it.next().and_then(|s| s.parse().ok()).unwrap_or(port),
            "--bind" => bind = it.next().unwrap_or(bind),
            "--name" => name = it.next(),
            "--password" => password = it.next(),
            other => eprintln!("ignoring unknown arg: {other}"),
        }
    }
    Args {
        port,
        bind,
        name: name.expect("--name required"),
        password: password.expect("--password required"),
    }
}
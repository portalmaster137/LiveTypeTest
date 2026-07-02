//! A raw (no-TUI) client driver for cross-testing the Rust client against a Python host.
//!
//! Usage:
//!   cargo run --example rust_client_raw -- --host 127.0.0.1 --port 5000 --password SECRET --name Bob
//!
//! It prints every [`UiEvent`] the network layer emits, and sends each line you type on stdin
//! as a `SendState` (so you can watch the host relay it to other clients).

use std::time::Duration;

use livechat::events::{UiCommand, UiEvent};
use livechat::net::client::{run, ClientConfig};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::sync::mpsc;

#[tokio::main]
async fn main() {
    let args = parse_args();
    let (event_tx, mut event_rx) = mpsc::channel::<UiEvent>(64);
    let (cmd_tx, cmd_rx) = mpsc::channel::<UiCommand>(64);

    // Network task.
    tokio::spawn(run(
        ClientConfig {
            host: args.host,
            port: args.port,
            name: args.name,
            password: args.password,
        },
        event_tx,
        cmd_rx,
    ));

    // Print events as they arrive.
    let printer = tokio::spawn(async move {
        while let Some(ev) = event_rx.recv().await {
            println!("[event] {ev}");
        }
    });

    // Read stdin lines and push them as SendState.
    let stdin_cmd_tx = cmd_tx.clone();
    let stdin_task = tokio::spawn(async move {
        let stdin = tokio::io::stdin();
        let mut reader = BufReader::new(stdin);
        let mut line = String::new();
        loop {
            line.clear();
            match reader.read_line(&mut line).await {
                Ok(0) => break, // EOF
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

    // Quit when stdin closes; give the coalesce window time to flush the last line before
    // sending Shutdown (otherwise Shutdown preempts the 16ms timer and drops the final State).
    let _ = stdin_task.await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    let _ = cmd_tx.send(UiCommand::Shutdown).await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    printer.abort();
}

struct Args {
    host: String,
    port: u16,
    name: String,
    password: String,
}

fn parse_args() -> Args {
    let mut host = None;
    let mut port: u16 = 5000;
    let mut name = None;
    let mut password = None;
    let mut it = std::env::args().skip(1);
    while let Some(a) = it.next() {
        match a.as_str() {
            "--host" => host = it.next(),
            "--port" => port = it.next().and_then(|s| s.parse().ok()).unwrap_or(port),
            "--name" => name = it.next(),
            "--password" => password = it.next(),
            other => eprintln!("ignoring unknown arg: {other}"),
        }
    }
    Args {
        host: host.expect("--host required"),
        port,
        name: name.expect("--name required"),
        password: password.expect("--password required"),
    }
}
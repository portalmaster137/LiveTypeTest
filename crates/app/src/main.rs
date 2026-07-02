//! livechat entrypoint: `livechat host|client ...`
//!
//! Mirrors `src/livechat/__main__.py`. Wires a `host` or `client` network task to the TUI via
//! the channel types in [`livechat::events`].

use std::process::ExitCode;

use anyhow::Result;
use clap::{Parser, Subcommand};
use tokio::sync::mpsc;
use tracing_subscriber::EnvFilter;

use livechat::events::{UiCommand, UiEvent};
use livechat::net::client::{run as run_client, ClientConfig};
use livechat::net::host::{run as run_host, HostConfig, DEFAULT_BIND};
use livechat::tui;

#[derive(Parser)]
#[command(
    name = "livechat",
    version,
    about = "Live, character-by-character CLI chat. One person hosts, others join."
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Run the chat server and join as a participant.
    Host {
        /// Port to listen on.
        #[arg(long, default_value_t = 5000)]
        port: u16,
        /// Password clients must supply.
        #[arg(long)]
        password: String,
        /// Your display name.
        #[arg(long)]
        name: String,
        /// Interface to bind (default 0.0.0.0 = all interfaces).
        #[arg(long, default_value = DEFAULT_BIND)]
        bind: String,
    },
    /// Connect to a host.
    Client {
        /// Host address to connect to.
        #[arg(long)]
        host: String,
        /// Port to connect to.
        #[arg(long, default_value_t = 5000)]
        port: u16,
        /// Password the host set.
        #[arg(long)]
        password: String,
        /// Your display name.
        #[arg(long)]
        name: String,
    },
}

#[tokio::main]
async fn main() -> Result<ExitCode> {
    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::new("livechat=info"))
        .with_target(false)
        .init();

    let cli = Cli::parse();

    let (event_tx, mut event_rx) = mpsc::channel::<UiEvent>(64);
    let (cmd_tx, cmd_rx) = mpsc::channel::<UiCommand>(64);

    match cli.command {
        Command::Host { port, password, name, bind } => {
            tokio::spawn(run_host(
                HostConfig { port, password, name, bind },
                event_tx,
                cmd_rx,
            ));
        }
        Command::Client { host, port, password, name } => {
            tokio::spawn(run_client(
                ClientConfig { host, port, password, name },
                event_tx,
                cmd_rx,
            ));
        }
    }

    // Terminal setup + RAII guard. The guard restores the terminal on drop, including on the
    // early-return error paths below.
    let (mut terminal, _guard) = match tui::setup_terminal() {
        Ok(t) => t,
        Err(e) => {
            eprintln!("failed to set up terminal: {e}");
            return Ok(ExitCode::from(1));
        }
    };

    let ui_result = tui::run_loop(&mut terminal, &mut event_rx, &cmd_tx).await;

    // Tell the network task to shut down (if it hasn't already), then drop the sender.
    let _ = cmd_tx.send(UiCommand::Shutdown).await;
    drop(cmd_tx);

    if let Err(e) = ui_result {
        eprintln!("livechat ended: {e}");
        return Ok(ExitCode::from(1));
    }
    Ok(ExitCode::SUCCESS)
}
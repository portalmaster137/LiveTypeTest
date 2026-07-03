//! livechat entrypoint: `livechat host|client ...`, or just `livechat` for interactive setup.
//!
//! Mirrors `src/livechat/__main__.py`. Wires a `host` or `client` network task to the TUI via
//! the channel types in [`livechat::events`]. With no subcommand, it interactively asks whether
//! you're hosting or joining and prompts for the needed options before launching.

use std::net::IpAddr;
use std::process::ExitCode;

use anyhow::Result;
use clap::{Parser, Subcommand};
use tokio::sync::mpsc;
use tracing_subscriber::EnvFilter;

use livechat::connect::{self, ConnectDetails};
use livechat::events::{UiCommand, UiEvent};
use livechat::net::client::{run as run_client, ClientConfig};
use livechat::net::host::{run as run_host, HostConfig, DEFAULT_BIND};
use livechat::prompt::Prompter;
use livechat::tui;

#[derive(Parser)]
#[command(
    name = "livechat",
    version,
    about = "Live, character-by-character CLI chat. One person hosts, others join."
)]
struct Cli {
    /// Run `livechat` with no subcommand to be prompted for mode and options interactively.
    #[command(subcommand)]
    command: Option<Command>,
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
        /// Address to put in the connection string clients paste (default: auto-detected local
        /// IP when binding to 0.0.0.0, otherwise the bind address).
        #[arg(long)]
        advertise: Option<String>,
    },
    /// Connect to a host.
    Client {
        /// Connection string from the host (`livechat1:…`). Supplies host/port/password so you
        /// only need `--name`. Mutually exclusive with `--host`/`--password`.
        #[arg(long)]
        connect: Option<String>,
        /// Host address to connect to (required unless `--connect` is given).
        #[arg(long)]
        host: Option<String>,
        /// Port to connect to (ignored when `--connect` is given).
        #[arg(long, default_value_t = 5000)]
        port: u16,
        /// Password the host set (required unless `--connect` is given).
        #[arg(long)]
        password: Option<String>,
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
    let command = match cli.command {
        Some(c) => c,
        None => interactive_configure().await?,
    };

    let (event_tx, mut event_rx) = mpsc::channel::<UiEvent>(64);
    let (cmd_tx, cmd_rx) = mpsc::channel::<UiCommand>(64);

    match command {
        Command::Host { port, password, name, bind, advertise } => {
            let advertise = resolve_advertise(&bind, advertise.as_deref());
            let connect_string = connect::encode(&ConnectDetails::new(
                &advertise,
                port,
                &password,
            ));
            // Print to stderr (the normal screen) so it's in the scrollback even after the
            // alternate-screen TUI exits; the host can copy it from there.
            eprintln!("share this connection string with clients:");
            eprintln!("  {connect_string}");
            eprintln!();
            tokio::spawn(run_host(
                HostConfig {
                    port,
                    password,
                    name,
                    bind,
                    connect: Some(connect_string),
                },
                event_tx,
                cmd_rx,
            ));
        }
        Command::Client { connect, host, port, password, name } => {
            let cfg = resolve_client(connect.as_deref(), host, port, password)?;
            tokio::spawn(run_client(
                ClientConfig { host: cfg.host, port: cfg.port, password: cfg.password, name },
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

/// Resolve the client connection details from either a pasted connection string or explicit
/// `--host`/`--password` flags. `name` is always supplied separately by the caller.
fn resolve_client(
    connect_str: Option<&str>,
    host: Option<String>,
    port: u16,
    password: Option<String>,
) -> Result<ClientConn> {
    if let Some(s) = connect_str {
        let d = connect::decode(s)?;
        return Ok(ClientConn { host: d.host, port: d.port, password: d.password });
    }
    match (host, password) {
        (Some(host), Some(password)) => Ok(ClientConn { host, port, password }),
        _ => {
            eprintln!(
                "client: provide --connect <string> OR --host <addr> and --password <pw> \
                 (and always --name)"
            );
            std::process::exit(2);
        }
    }
}

struct ClientConn {
    host: String,
    port: u16,
    password: String,
}

/// Pick the address to advertise in the connection string. If the host gave an explicit
/// `--advertise`, use it. Otherwise, if it bound to a specific interface, that's the address.
/// When bound to `0.0.0.0` (all interfaces), auto-detect the primary local IP; fall back to
/// loopback if detection fails (LAN-only case with no route).
fn resolve_advertise(bind: &str, advertise: Option<&str>) -> String {
    if let Some(a) = advertise {
        return a.to_string();
    }
    if !is_wildcard(bind) {
        return bind.to_string();
    }
    detect_local_ip().map(|ip| ip.to_string()).unwrap_or_else(|| "127.0.0.1".into())
}

/// True for the "all interfaces" bind addresses.
fn is_wildcard(bind: &str) -> bool {
    matches!(bind, "0.0.0.0" | "::")
}

/// Best-effort primary local IP via the standard UDP-socket trick: connect a UDP socket to a
/// public address (no packets are actually sent) and read the kernel-chosen source address.
/// Returns `None` if there's no usable route.
fn detect_local_ip() -> Option<IpAddr> {
    let sock = std::net::UdpSocket::bind("0.0.0.0:0").ok()?;
    sock.connect("8.8.8.8:80").ok()?;
    sock.local_addr().ok().map(|sa| sa.ip())
}

/// Walk the user through choosing host vs. client and supplying the needed options. Used when
/// the program is launched with no subcommand. Returns the resolved [`Command`] to run.
async fn interactive_configure() -> Result<Command> {
    println!("livechat — live, character-by-character CLI chat.");
    println!("One person hosts; everyone else connects directly to the host.");
    println!();

    let mut p = Prompter::new();

    // 1. Mode.
    let hosting = loop {
        match p.prompt("Are you hosting or joining? [h/c]: ").await? {
            Some(s) => {
                let s = s.to_lowercase();
                match s.as_str() {
                    "h" | "host" => break true,
                    "c" | "client" | "join" => break false,
                    _ => eprintln!("  enter 'h' (host) or 'c' (client)"),
                }
            }
            None => return early_exit(),
        }
    };
    println!();

    let command = if hosting {
        // Host: name, password, port, bind, advertise.
        let name = p.require("Your display name: ").await?;
        let password = p.require("Password (shared with clients): ").await?;
        println!();
        let port = p.u16_or_default("Port to listen on [5000]: ", 5000).await?;
        let bind = p
            .string_or_default(
                &format!("Interface to bind [{}] (0.0.0.0 = all): ", DEFAULT_BIND),
                DEFAULT_BIND,
            )
            .await?;
        let default_advertise = resolve_advertise(&bind, None);
        let advertise = p
            .string_or_default(
                &format!("Address to advertise to clients [{default_advertise}]: ",),
                &default_advertise,
            )
            .await?;
        println!();
        println!(
            "share this connection string with clients:\n  {}\n",
            connect::encode(&ConnectDetails::new(&advertise, port, &password))
        );
        Command::Host {
            port,
            password,
            name,
            bind,
            advertise: Some(advertise),
        }
    } else {
        // Client: paste a connection string, or type details; then a name.
        let (host, port, password) = loop {
            match p.prompt("Paste the host's connection string (or blank to type details): ").await? {
                Some(s) if !s.is_empty() => match connect::decode(&s) {
                    Ok(d) => break (d.host, d.port, d.password),
                    Err(e) => eprintln!("  couldn't parse that ({e}); try again or leave blank"),
                },
                // Blank line -> fall back to manual entry.
                Some(_) => {
                    let host = p.require("Host address to connect to: ").await?;
                    let port = p.u16_or_default("Port to connect to [5000]: ", 5000).await?;
                    let password = p.require("Password: ").await?;
                    break (host, port, password);
                }
                None => return early_exit(),
            }
        };
        println!();
        let name = p.require("Your display name: ").await?;
        Command::Client {
            connect: None,
            host: Some(host),
            port,
            password: Some(password),
            name,
        }
    };

    Ok(command)
}

/// Bail out of `interactive_configure` on EOF (stdin closed). There's no terminal state to
/// restore yet, so a plain exit is correct.
fn early_exit<T>() -> Result<T> {
    eprintln!("\ninput closed — aborting.");
    std::process::exit(0);
}
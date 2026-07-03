//! Interactive prompts used when the program is launched with no subcommand.
//!
//! Reads from stdin *before* the TUI takes over the terminal. The [`Prompter`] keeps a single
//! buffered reader so read-ahead from one prompt can't swallow the next prompt's input.

use std::io::{self, Write};

use tokio::io::{AsyncBufReadExt, BufReader};

/// A small line-oriented stdin reader. Create once, reuse across prompts.
pub struct Prompter {
    reader: BufReader<tokio::io::Stdin>,
}

impl Default for Prompter {
    fn default() -> Self {
        Self::new()
    }
}

impl Prompter {
    pub fn new() -> Self {
        Self { reader: BufReader::new(tokio::io::stdin()) }
    }

    /// Read one line, trimmed. Returns `None` on EOF (stdin closed).
    async fn read_line(&mut self) -> io::Result<Option<String>> {
        let mut line = String::new();
        let n = self.reader.read_line(&mut line).await?;
        if n == 0 {
            Ok(None)
        } else {
            Ok(Some(line.trim().to_string()))
        }
    }

    /// Print `label` (no newline), flush, then read one line.
    pub async fn prompt(&mut self, label: &str) -> io::Result<Option<String>> {
        print!("{label}");
        io::stdout().flush()?;
        self.read_line().await
    }

    /// Prompt for a non-empty string, re-asking on blank input. Aborts the process on EOF.
    pub async fn require(&mut self, label: &str) -> io::Result<String> {
        loop {
            match self.prompt(label).await? {
                Some(s) if !s.is_empty() => return Ok(s),
                Some(_) => eprintln!("  (required — please enter a value)"),
                None => abort("input closed"),
            }
        }
    }

    /// Prompt for a string; return `default` on a blank line. Aborts on EOF.
    pub async fn string_or_default(&mut self, label: &str, default: &str) -> io::Result<String> {
        match self.prompt(label).await? {
            Some(s) if !s.is_empty() => Ok(s),
            Some(_) => Ok(default.to_string()),
            None => abort("input closed"),
        }
    }

    /// Prompt for a `u16`; return `default` on a blank line. Re-asks on non-numeric. Aborts on EOF.
    pub async fn u16_or_default(&mut self, label: &str, default: u16) -> io::Result<u16> {
        loop {
            match self.prompt(label).await? {
                Some(s) if s.is_empty() => return Ok(default),
                Some(s) => match s.parse::<u16>() {
                    Ok(v) => return Ok(v),
                    Err(_) => eprintln!("  (not a valid number)"),
                },
                None => abort("input closed"),
            }
        }
    }
}

/// Print `why` to stderr and exit cleanly. Used when stdin closes mid-prompt — there's nothing
/// to clean up yet (the TUI hasn't taken over the terminal).
fn abort(why: &str) -> ! {
    eprintln!("\n{why} — aborting.");
    std::process::exit(0);
}
//! The ratatui TUI, shared by host and client.
//!
//! Layout mirrors the Textual CSS in `tui.py`:
//!   status line (1 row) → scrollable peer area (fills remaining space, round border) →
//!   self-label "you — <name>" (1 row) → editor (6 rows, round border).
//!
//! The network task pushes [`UiEvent`]s over a channel; we push [`UiCommand`]s back. The event
//! loop is a single `tokio::select!` over the event channel and crossterm's `EventStream`, so
//! tokio + crossterm + ratatui share one async main loop. `Ctrl+Q` quits (a bare key can't be
//! used — the editor is focused and would type it).

use std::io;

use crossterm::event::{
    Event, EventStream, KeyCode, KeyEvent, KeyEventKind, KeyModifiers,
};
use futures::StreamExt;
use ratatui::backend::Backend;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::Span;
use ratatui::widgets::{Block, BorderType, Borders, Paragraph, Wrap};
use ratatui::{Frame, Terminal};
use tokio::sync::mpsc;
use tracing::error;

use crate::events::{UiCommand, UiEvent};
use crate::tui::editor::Editor;

mod editor;

/// One read-only peer box: id, display name, and their current (live) buffer.
#[derive(Debug, Clone)]
pub struct PeerState {
    pub peer_id: String,
    pub name: String,
    pub text: String,
}

/// All UI state. Mutated only by [`AppState::apply_event`] (network) and key handling, both on
/// the UI loop — no locks needed, mirroring the Python message-handler model.
#[derive(Debug, Clone)]
pub struct AppState {
    pub your_id: Option<String>,
    pub name: Option<String>,
    pub peers: Vec<PeerState>,
    pub status: String,
    /// The host's shareable connection string, shown on its own line below the status line.
    pub connect: Option<String>,
    pub welcomed: bool,
    pub rejected: Option<String>,
    pub disconnected: bool,
    /// Top peer-area row scrolled into view. Clamped at draw time to the available range; set to
    /// `u16::MAX` to pin to the bottom (used on join, matching Python's scroll-to-new-widget).
    pub peer_scroll: u16,
}

impl Default for AppState {
    fn default() -> Self {
        Self::new()
    }
}

impl AppState {
    pub fn new() -> Self {
        Self {
            your_id: None,
            name: None,
            peers: Vec::new(),
            status: "starting…".into(),
            connect: None,
            welcomed: false,
            rejected: None,
            disconnected: false,
            peer_scroll: 0,
        }
    }

    /// True when the self-box accepts input (welcomed, not rejected, still connected).
    pub fn editor_enabled(&self) -> bool {
        self.welcomed && self.rejected.is_none() && !self.disconnected
    }

    /// Apply a network event. Mirrors the `@on(...)` handlers in `tui.py`.
    pub fn apply_event(&mut self, ev: UiEvent) {
        match ev {
            UiEvent::Welcome { your_id, name } => {
                self.your_id = Some(your_id);
                self.name = Some(name);
                self.welcomed = true;
            }
            UiEvent::Join { peer_id, name } => {
                // Roster + Join both fire on connect; de-dupe, matching Python's `_has_peer`.
                if !self.peers.iter().any(|p| p.peer_id == peer_id) {
                    self.peers.push(PeerState { peer_id, name, text: String::new() });
                    // Scroll the new (bottom) box into view.
                    self.peer_scroll = u16::MAX;
                }
            }
            UiEvent::Leave { peer_id } => {
                self.peers.retain(|p| p.peer_id != peer_id);
            }
            UiEvent::Peer { peer_id, name, text } => {
                if let Some(p) = self.peers.iter_mut().find(|p| p.peer_id == peer_id) {
                    p.text = text;
                    if !name.is_empty() && name != p.name {
                        p.name = name;
                    }
                } else {
                    // First we hear of a peer is its state; create the box on the fly.
                    self.peers.push(PeerState { peer_id, name, text });
                }
            }
            UiEvent::Rejected { reason } => {
                self.rejected = Some(reason.clone());
                self.status = format!("rejected: {reason}");
            }
            UiEvent::ConnectString { text } => {
                self.connect = Some(text);
            }
            UiEvent::Status { text } => {
                self.status = text;
            }
            UiEvent::Disconnected => {
                self.disconnected = true;
                self.status = "disconnected — press Ctrl+Q to quit".into();
            }
        }
    }

    /// Mark the connection lost if we hadn't already heard it from the network (e.g. the net
    /// task simply ended). Keeps the "press Ctrl+Q to quit" affordance visible.
    pub fn mark_disconnected_if_needed(&mut self) {
        if !self.disconnected && self.rejected.is_none() {
            self.disconnected = true;
            self.status = "disconnected — press Ctrl+Q to quit".into();
        }
    }

    /// Scroll the peer area by `delta` rows (clamped to >= 0; large values pin to the bottom at
    /// draw time).
    pub fn scroll_peers(&mut self, delta: i32) {
        let new = self.peer_scroll as i32 + delta;
        self.peer_scroll = new.clamp(0, u16::MAX as i32) as u16;
    }
}

/// What a handled key wants the loop to do.
#[derive(PartialEq, Eq)]
enum Action {
    Continue,
    Quit,
}

/// Run the UI loop until quit. `event_rx` feeds network events; `cmd_tx` sends commands back.
/// The terminal must already be in raw mode + alternate screen (see [`setup_terminal`] /
/// [`TermGuard`]); this function does not touch terminal modes itself.
pub async fn run_loop<B: Backend>(
    terminal: &mut Terminal<B>,
    event_rx: &mut mpsc::Receiver<UiEvent>,
    cmd_tx: &mpsc::Sender<UiCommand>,
) -> anyhow::Result<()>
where
    <B as Backend>::Error: Send + Sync + 'static,
{
    let mut state = AppState::new();
    let mut editor = Editor::new();
    let mut events = EventStream::new();
    let mut net_done = false;

    loop {
        let size = terminal.size()?;
        let (_, _, _, _, editor_area) = layout(size.into(), state.connect.is_some());
        let ew = editor_area.width.saturating_sub(2) as usize;
        let eh = editor_area.height.saturating_sub(2) as usize;
        editor.ensure_visible(ew, eh);

        // Redraw every iteration — the loop blocks on the select below between draws, so there's
        // no busy-spin, and every wake corresponds to a state-changing event.
        terminal.draw(|f| draw_frame(f, &state, &editor))?;
        if state.editor_enabled() {
            let (row, col) = editor.cursor_row_col(ew);
            let vis_row = row.saturating_sub(editor.scroll());
            if vis_row < eh {
                terminal.set_cursor_position((
                    editor_area.x + 1 + col as u16,
                    editor_area.y + 1 + vis_row as u16,
                ))?;
            }
        }

        if !net_done {
            tokio::select! {
                biased;
                ev = event_rx.recv() => match ev {
                    Some(ev) => state.apply_event(ev),
                    None => { state.mark_disconnected_if_needed(); net_done = true; }
                },
                maybe = events.next() => match maybe {
                    Some(Ok(ev)) => {
                        if handle_event(&mut state, &mut editor, ev, cmd_tx, ew).await? == Action::Quit {
                            break;
                        }
                    }
                    Some(Err(e)) => return Err(anyhow::anyhow!("event read: {e}")),
                    None => break,
                },
            }
        } else {
            match events.next().await {
                Some(Ok(ev)) => {
                    if handle_event(&mut state, &mut editor, ev, cmd_tx, ew).await? == Action::Quit {
                        break;
                    }
                }
                Some(Err(e)) => return Err(anyhow::anyhow!("event read: {e}")),
                None => break,
            }
        }
    }

    Ok(())
}

async fn handle_event(
    state: &mut AppState,
    editor: &mut Editor,
    ev: Event,
    cmd_tx: &mpsc::Sender<UiCommand>,
    editor_width: usize,
) -> anyhow::Result<Action> {
    // Windows' console backend fires a `Release` (and `Repeat` while held) event for every
    // keypress in addition to `Press`; Unix only fires `Press`. Without filtering, each keystroke
    // is processed twice on Windows — every typed character is doubled. Act on press/repeat only.
    match ev {
        Event::Key(k) if matches!(k.kind, KeyEventKind::Press | KeyEventKind::Repeat) => {
            handle_key(state, editor, k, cmd_tx, editor_width).await
        }
        Event::Key(_) => Ok(Action::Continue),
        Event::Resize(_, _) => Ok(Action::Continue),
        _ => Ok(Action::Continue),
    }
}

async fn handle_key(
    state: &mut AppState,
    editor: &mut Editor,
    key: KeyEvent,
    cmd_tx: &mpsc::Sender<UiCommand>,
    editor_width: usize,
) -> anyhow::Result<Action> {
    // Ctrl+Q quits (matches the Python binding).
    if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('q') {
        let _ = cmd_tx.send(UiCommand::Shutdown).await;
        return Ok(Action::Quit);
    }

    // Peer-area scrolling works regardless of editor state.
    match key.code {
        KeyCode::PageUp => {
            state.scroll_peers(-3);
            return Ok(Action::Continue);
        }
        KeyCode::PageDown => {
            state.scroll_peers(3);
            return Ok(Action::Continue);
        }
        _ => {}
    }

    if !state.editor_enabled() {
        return Ok(Action::Continue);
    }

    let mut changed = false;
    match key.code {
        KeyCode::Char(c) => {
            // Other Ctrl+ combos are ignored (don't type a control char).
            if key.modifiers.contains(KeyModifiers::CONTROL) {
                return Ok(Action::Continue);
            }
            editor.input_char(c);
            changed = true;
        }
        KeyCode::Backspace => {
            editor.backspace();
            changed = true;
        }
        KeyCode::Delete => {
            editor.delete();
            changed = true;
        }
        KeyCode::Enter => {
            editor.enter();
            changed = true;
        }
        KeyCode::Left => editor.left(),
        KeyCode::Right => editor.right(),
        KeyCode::Up => editor.up(editor_width),
        KeyCode::Down => editor.down(editor_width),
        KeyCode::Home => editor.home(),
        KeyCode::End => editor.end(),
        _ => {}
    }

    // Push the new buffer to the network, but only once welcomed (matches Python's
    // `if self.your_id is None: return`).
    if changed && state.welcomed {
        let _ = cmd_tx
            .send(UiCommand::SendState { text: editor.text().to_string() })
            .await;
    }
    Ok(Action::Continue)
}

// --- layout & drawing --------------------------------------------------------

/// Editor block height in rows (matches `#self-box { height: 6 }`).
const EDITOR_HEIGHT: u16 = 6;
const STATUS_HEIGHT: u16 = 1;
const LABEL_HEIGHT: u16 = 1;
const CONNECT_HEIGHT: u16 = 1;

/// Compute the stacked areas from the whole screen. Returns `(status, connect, peers, label,
/// editor)`; the connect area has zero height when there's no connection string to show so the
/// peer area can use the extra row.
fn layout(area: Rect, show_connect: bool) -> (Rect, Rect, Rect, Rect, Rect) {
    let connect_h = if show_connect { CONNECT_HEIGHT } else { 0 };
    let fixed = STATUS_HEIGHT + connect_h + LABEL_HEIGHT + EDITOR_HEIGHT;
    let peers_h = area.height.saturating_sub(fixed);
    let status = Rect { x: area.x, y: area.y, width: area.width, height: STATUS_HEIGHT };
    let connect = Rect { x: area.x, y: status.bottom(), width: area.width, height: connect_h };
    let peers = Rect { x: area.x, y: connect.bottom(), width: area.width, height: peers_h };
    let label = Rect { x: area.x, y: peers.bottom(), width: area.width, height: LABEL_HEIGHT };
    let editor = Rect { x: area.x, y: label.bottom(), width: area.width, height: EDITOR_HEIGHT };
    (status, connect, peers, label, editor)
}

/// Render the whole app into a frame. Factored out of the io::Result wrapper so it can be driven
/// by a `TestBackend` in tests.
pub fn draw_frame(frame: &mut Frame, state: &AppState, editor: &Editor) {
    let area = frame.area();
    let (status_area, connect_area, peers_area, label_area, editor_area) =
        layout(area, state.connect.is_some());

    // Status line.
    frame.render_widget(
        Paragraph::new(state.status.clone()).style(Style::default().fg(Color::DarkGray)),
        status_area,
    );

    // Connection-string line (host only): a shareable `livechat1:…` string the host hands out.
    if let Some(s) = &state.connect {
        frame.render_widget(
            Paragraph::new(s.clone()).style(Style::default().fg(Color::Yellow)),
            connect_area,
        );
    }

    // Peer area (round border) + the stacked peer boxes inside.
    let peers_block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .title("peers");
    let peers_inner = peers_block.inner(peers_area);
    frame.render_widget(peers_block, peers_area);
    if peers_inner.width > 0 && peers_inner.height > 0 {
        render_peers(frame, peers_inner, state);
    }

    // Self label.
    let label = match &state.name {
        Some(n) => format!("you — {n}"),
        None => "you".to_string(),
    };
    frame.render_widget(
        Paragraph::new(label).style(Style::default().fg(Color::Cyan)),
        label_area,
    );

    // Editor (round border) + our own row rendering so the caret matches.
    let editor_block = Block::default().borders(Borders::ALL).border_type(BorderType::Rounded);
    let editor_inner = editor_block.inner(editor_area);
    frame.render_widget(editor_block, editor_area);
    if editor_inner.width > 0 && editor_inner.height > 0 {
        render_editor(frame, editor_inner, editor, state);
    }
}

fn render_peers(frame: &mut Frame, area: Rect, state: &AppState) {
    let inner_w = area.width.saturating_sub(2) as usize; // -2 for each box's border

    // First pass: total height of all boxes (with 1-row margins) to clamp the scroll.
    let total: i32 = state
        .peers
        .iter()
        .map(|p| box_height(p, inner_w) as i32 + 1)
        .sum::<i32>()
        .saturating_sub(if state.peers.is_empty() { 0 } else { 1 });
    let max_offset = (total - area.height as i32).max(0);
    let effective = (state.peer_scroll as i32).min(max_offset);

    let mut y = area.y as i32 - effective;
    for peer in &state.peers {
        let h = box_height(peer, inner_w) as i32;
        let top = y;
        let bottom = y + h;
        if bottom > area.y as i32 && top < (area.y + area.height) as i32 {
            let ry = top.max(area.y as i32) as u16;
            let rbottom = bottom.min((area.y + area.height) as i32) as u16;
            let rect = Rect { x: area.x, y: ry, width: area.width, height: rbottom.saturating_sub(ry) };
            let block = Block::default()
                .borders(Borders::ALL)
                .border_type(BorderType::Rounded)
                .title(Span::styled(peer.name.clone(), Style::default().add_modifier(Modifier::BOLD)));
            let inner = block.inner(rect);
            frame.render_widget(block, rect);
            if inner.width > 0 && inner.height > 0 {
                let shown = if peer.text.is_empty() { "…".to_string() } else { peer.text.clone() };
                frame.render_widget(Paragraph::new(shown).wrap(Wrap { trim: false }), inner);
            }
        }
        y = bottom + 1; // 1-row margin between boxes
    }
}

/// Height (rows) of one peer box: top + bottom border + at least one content row.
fn box_height(peer: &PeerState, inner_w: usize) -> u16 {
    let rows = wrap_text_lines(&peer.text, inner_w).len().max(1);
    (2 + rows) as u16
}

fn render_editor(frame: &mut Frame, area: Rect, editor: &Editor, state: &AppState) {
    let rows = editor.rows(area.width as usize);
    let scroll = editor.scroll();
    let style = if state.editor_enabled() {
        Style::default()
    } else {
        Style::default().fg(Color::DarkGray)
    };
    for (i, row) in rows.iter().enumerate() {
        if i < scroll {
            continue;
        }
        let vis = i - scroll;
        if vis >= area.height as usize {
            break;
        }
        let line_text = &editor.text()[row.start..row.end];
        frame.render_widget(
            Paragraph::new(line_text.to_string()).style(style),
            Rect { x: area.x, y: area.y + vis as u16, width: area.width, height: 1 },
        );
    }
}

/// Split `text` into wrapped rows at most `width` chars wide, breaking on newlines and wrapping
/// long lines (char-based, matching the editor's layout).
fn wrap_text_lines(text: &str, width: usize) -> Vec<String> {
    if width == 0 {
        return vec![String::new()];
    }
    let mut out = Vec::new();
    for line in text.split('\n') {
        if line.is_empty() {
            out.push(String::new());
            continue;
        }
        let chars: Vec<char> = line.chars().collect();
        let mut i = 0;
        while i < chars.len() {
            let end = (i + width).min(chars.len());
            out.push(chars[i..end].iter().collect());
            i = end;
        }
    }
    if out.is_empty() {
        out.push(String::new());
    }
    out
}

// --- terminal setup / teardown ----------------------------------------------

use crossterm::execute;
use crossterm::terminal::{disable_raw_mode, enable_raw_mode, EnterAlternateScreen};
use std::io::Stdout;
type CrosstermBackend = ratatui::backend::CrosstermBackend<Stdout>;

/// RAII guard that restores the terminal on drop — the normal exit path.
pub struct TermGuard;

impl Drop for TermGuard {
    fn drop(&mut self) {
        if let Err(e) = disable_raw_mode() {
            error!("disable_raw_mode: {e}");
        }
        if let Err(e) = execute!(io::stdout(), crossterm::terminal::LeaveAlternateScreen) {
            error!("leave alternate screen: {e}");
        }
    }
}

/// Put the terminal into raw mode + alternate screen and return a `Terminal` plus the guard that
/// restores it.
pub fn setup_terminal() -> io::Result<(Terminal<CrosstermBackend>, TermGuard)> {
    install_panic_hook();
    enable_raw_mode()?;
    let mut stdout = io::stdout();
    execute!(stdout, EnterAlternateScreen)?;
    let backend = CrosstermBackend::new(stdout);
    let terminal = Terminal::new(backend)?;
    Ok((terminal, TermGuard))
}

/// Install a panic hook that restores the terminal before the default hook runs, so a panic
/// mid-draw doesn't brick the user's terminal.
pub fn install_panic_hook() {
    let original = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let _ = disable_raw_mode();
        let _ = execute!(io::stdout(), crossterm::terminal::LeaveAlternateScreen);
        original(info);
    }));
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::backend::TestBackend;

    fn draw_to_buffer(state: &AppState, editor: &Editor, w: u16, h: u16) -> String {
        let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
        terminal.draw(|f| draw_frame(f, state, editor)).unwrap();
        // Flatten the buffer into a string with line breaks, trimming trailing spaces per row.
        let buf = terminal.backend().buffer();
        let mut out = String::new();
        for y in 0..h {
            let mut line = String::new();
            for x in 0..w {
                let cell = &buf[(x, y)];
                if cell.symbol().is_empty() {
                    line.push(' ');
                } else {
                    line.push_str(cell.symbol());
                }
            }
            out.push_str(line.trim_end());
            out.push('\n');
        }
        out
    }

    #[test]
    fn layout_shows_status_peers_label_and_editor() {
        let mut state = AppState::new();
        state.welcomed = true;
        state.name = Some("Alice".into());
        state.your_id = Some("host".into());
        state.status = "hosting as Alice on 127.0.0.1:5000".into();
        state.peers.push(PeerState { peer_id: "c1".into(), name: "Bob".into(), text: "hi there".into() });
        let editor = {
            let mut e = Editor::new();
            e.set_text("draft");
            e
        };
        let rendered = draw_to_buffer(&state, &editor, 60, 24);

        assert!(rendered.contains("hosting as Alice on 127.0.0.1:5000"), "status line present");
        assert!(rendered.contains("Bob"), "peer name (box title) present");
        assert!(rendered.contains("hi there"), "peer text present");
        assert!(rendered.contains("you — Alice"), "self label present");
        assert!(rendered.contains("draft"), "editor text present");
    }

    #[test]
    fn connect_string_renders_on_its_own_line() {
        let mut state = AppState::new();
        state.welcomed = true;
        state.name = Some("Alice".into());
        state.status = "hosting as Alice".into();
        state.apply_event(UiEvent::ConnectString {
            text: "livechat1:eyJob3N0IjoiMTkyLjAuMi41IiwicG9ydCI6NTAwMCwicGFzc3dvcmQiOiJTRUNSRVQifQ==".into(),
        });
        let rendered = draw_to_buffer(&state, &Editor::new(), 80, 24);
        assert!(
            rendered.contains("livechat1:"),
            "connection string rendered: {rendered}"
        );
        assert!(state.connect.is_some());
    }

    #[test]
    fn empty_peer_shows_placeholder() {
        let mut state = AppState::new();
        state.welcomed = true;
        state.name = Some("Alice".into());
        state.peers.push(PeerState { peer_id: "c1".into(), name: "Bob".into(), text: String::new() });
        let rendered = draw_to_buffer(&state, &Editor::new(), 40, 20);
        assert!(rendered.contains('…'), "placeholder shown for empty peer buffer");
    }

    #[test]
    fn apply_event_join_dedupes_and_leave_removes() {
        let mut state = AppState::new();
        state.apply_event(UiEvent::Join { peer_id: "c1".into(), name: "Bob".into() });
        state.apply_event(UiEvent::Join { peer_id: "c1".into(), name: "Bob".into() }); // dup
        assert_eq!(state.peers.len(), 1);
        state.apply_event(UiEvent::Peer { peer_id: "c1".into(), name: "Bob".into(), text: "x".into() });
        assert_eq!(state.peers[0].text, "x");
        state.apply_event(UiEvent::Leave { peer_id: "c1".into() });
        assert!(state.peers.is_empty());
    }

    #[test]
    fn apply_event_rejected_disables_editor() {
        let mut state = AppState::new();
        state.welcomed = true;
        state.apply_event(UiEvent::Rejected { reason: "wrong password".into() });
        assert!(!state.editor_enabled(), "editor disabled after rejection");
        assert!(state.status.contains("rejected: wrong password"));
    }

    #[test]
    fn peer_created_on_first_state() {
        let mut state = AppState::new();
        // Peer text arrives before any Join (roster edge case): create the box on the fly.
        state.apply_event(UiEvent::Peer { peer_id: "c2".into(), name: "Carol".into(), text: "hey".into() });
        assert_eq!(state.peers.len(), 1);
        assert_eq!(state.peers[0].name, "Carol");
        assert_eq!(state.peers[0].text, "hey");
    }
}
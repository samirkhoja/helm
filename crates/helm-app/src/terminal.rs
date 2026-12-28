//! Terminals: [`Pty`], a program running in a pseudo-terminal that both the
//! shell tab and the sign-in terminal use, and [`TerminalView`], a login
//! shell in a rail tab.

use std::cell::Cell;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use alacritty_terminal::event::{Event as TermEvent, EventListener, WindowSize};
use alacritty_terminal::event_loop::{EventLoop, EventLoopSender, Msg};
use alacritty_terminal::grid::{Dimensions, Scroll};
use alacritty_terminal::sync::FairMutex;
use alacritty_terminal::term::cell::Flags;
use alacritty_terminal::term::{Config, Term, TermMode};
use alacritty_terminal::tty::{self, Options, Shell};
use alacritty_terminal::vte::ansi::{
    Color as AnsiColor, CursorShape, Handler as _, NamedColor, NamedPrivateMode, Rgb,
};
use gpui_kit::component::ActiveTheme as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::{Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::*;

use crate::app_state::AppState;
use crate::commands;
use crate::theme::palette;

/// One row of a terminal: its text and the styled ranges in it.
pub type StyledLine = (String, Vec<(Range<usize>, HighlightStyle)>);

pub const FONT_SIZE: f32 = 12.;
pub const LINE_HEIGHT: f32 = 17.;
/// Menlo's advance at 12px; the real one is measured once laid out.
pub const CELL_WIDTH: f32 = 7.3;

/// How often a new shell is looked at while a command waits for its prompt.
const PROMPT_CHECK: Duration = Duration::from_millis(60);
/// How long a shell that can't say it's at its prompt has to be quiet.
const PROMPT_QUIET: Duration = Duration::from_secs(1);
/// How long a command waits for the terminal's tab to be laid out.
const LAYOUT_WAIT: Duration = Duration::from_secs(1);
/// How long a command waits for the prompt before it's dropped: one that ran
/// minutes after the click would be a surprise.
const PROMPT_WAIT: Duration = Duration::from_secs(20);

actions!(terminal, [SendEscape, SendTab]);

pub fn init(cx: &mut App) {
    // In a terminal or on a simulator's screen, these keys belong to the
    // program, not to Helm.
    for context in ["Terminal", "SimulatorScreen"] {
        cx.bind_keys([
            KeyBinding::new("escape", SendEscape, Some(context)),
            KeyBinding::new("tab", SendTab, Some(context)),
        ]);
    }
}

#[derive(Clone)]
pub struct Listener(pub async_channel::Sender<TermEvent>);

impl EventListener for Listener {
    fn send_event(&self, event: TermEvent) {
        let _ = self.0.try_send(event);
    }
}

/// A terminal's size in cells.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GridSize {
    pub columns: u16,
    pub rows: u16,
}

impl Dimensions for GridSize {
    fn total_lines(&self) -> usize {
        self.rows as usize
    }

    fn screen_lines(&self) -> usize {
        self.rows as usize
    }

    fn columns(&self) -> usize {
        self.columns as usize
    }
}

impl GridSize {
    pub fn window_size(&self, cell_width: f32) -> WindowSize {
        WindowSize {
            num_lines: self.rows,
            num_cols: self.columns,
            cell_width: cell_width as u16,
            cell_height: LINE_HEIGHT as u16,
        }
    }
}

/// The bytes a key press sends to the program, if any.
pub fn key_bytes(keystroke: &Keystroke, mode: TermMode) -> Option<Vec<u8>> {
    let modifiers = keystroke.modifiers;
    let app_cursor = mode.contains(TermMode::APP_CURSOR);
    let arrow = |code: char| {
        if app_cursor {
            format!("\x1bO{code}")
        } else {
            format!("\x1b[{code}")
        }
    };
    match keystroke.key.as_str() {
        "enter" => Some(b"\r".to_vec()),
        "backspace" => Some(vec![0x7f]),
        "tab" => Some(b"\t".to_vec()),
        "escape" => Some(vec![0x1b]),
        "up" => Some(arrow('A').into_bytes()),
        "down" => Some(arrow('B').into_bytes()),
        "right" => Some(arrow('C').into_bytes()),
        "left" => Some(arrow('D').into_bytes()),
        "home" => Some(b"\x1b[H".to_vec()),
        "end" => Some(b"\x1b[F".to_vec()),
        "delete" => Some(b"\x1b[3~".to_vec()),
        "pageup" => Some(b"\x1b[5~".to_vec()),
        "pagedown" => Some(b"\x1b[6~".to_vec()),
        key if modifiers.control && key.len() == 1 => {
            let byte = key.as_bytes()[0].to_ascii_lowercase();
            byte.is_ascii_lowercase().then(|| vec![byte & 0x1f])
        }
        _ => keystroke
            .key_char
            .clone()
            .or_else(|| (keystroke.key == "space").then(|| " ".to_string()))
            .map(|text| {
                let mut bytes = Vec::new();
                if modifiers.alt {
                    bytes.push(0x1b);
                }
                bytes.extend(text.into_bytes());
                bytes
            }),
    }
}

/// Text from the clipboard as the program should get it: without control
/// characters, which don't show where it was copied. Among them could be the
/// code that ends a bracketed paste, and what follows that counts as typed, so
/// a line of it would run at once.
pub fn paste_bytes(text: &str, mode: TermMode) -> Vec<u8> {
    let text: String = text
        .replace("\r\n", "\r")
        .replace('\n', "\r")
        .chars()
        .filter(|c| !c.is_control() || matches!(c, '\r' | '\t'))
        .collect();
    if mode.contains(TermMode::BRACKETED_PASTE) {
        format!("\x1b[200~{text}\x1b[201~").into_bytes()
    } else {
        text.into_bytes()
    }
}

/// The visible rows as text with styled ranges.
pub fn styled_lines<L: EventListener>(
    term: &Term<L>,
    rows: usize,
    show_cursor: bool,
) -> Vec<StyledLine> {
    let mut lines: Vec<StyledLine> = vec![(String::new(), Vec::new()); rows];
    let content = term.renderable_content();
    let cursor = content.cursor;
    let show_cursor = show_cursor && cursor.shape != CursorShape::Hidden;
    let offset = content.display_offset as i32;
    for indexed in content.display_iter {
        let row = indexed.point.line.0 + offset;
        if row < 0 || row >= rows as i32 {
            continue;
        }
        let cell = indexed.cell;
        if cell.flags.contains(Flags::WIDE_CHAR_SPACER) {
            continue;
        }
        let (text, runs) = &mut lines[row as usize];
        let mut fg = color(cell.fg, true);
        let mut bg = color(cell.bg, false);
        if cell.flags.contains(Flags::INVERSE) {
            std::mem::swap(&mut fg, &mut bg);
            bg = bg.or(Some(palette::text()));
            fg = fg.or(Some(palette::base()));
        }
        if show_cursor && indexed.point == cursor.point {
            fg = Some(palette::base());
            bg = Some(palette::accent());
        }
        let mut style = HighlightStyle {
            color: fg,
            background_color: bg,
            ..Default::default()
        };
        if cell.flags.contains(Flags::BOLD) {
            style.font_weight = Some(FontWeight::BOLD);
        }
        if cell.flags.contains(Flags::DIM) {
            style.color = Some(style.color.unwrap_or(palette::text()).opacity(0.6));
        }
        if cell.flags.contains(Flags::ITALIC) {
            style.font_style = Some(FontStyle::Italic);
        }
        let start = text.len();
        text.push(if cell.c == '\0' { ' ' } else { cell.c });
        let end = text.len();
        match runs.last_mut() {
            Some((range, last)) if *last == style && range.end == start => range.end = end,
            _ => runs.push((start..end, style)),
        }
    }
    lines
}

/// A cell's color, or `None` for the terminal's default.
fn color(color: AnsiColor, foreground: bool) -> Option<Hsla> {
    match color {
        AnsiColor::Named(NamedColor::Foreground) if foreground => None,
        AnsiColor::Named(NamedColor::Background) if !foreground => None,
        AnsiColor::Named(name) => Some(to_hsla(rgb_for(name as usize))),
        AnsiColor::Spec(rgb) => Some(to_hsla(rgb)),
        AnsiColor::Indexed(index) => Some(to_hsla(rgb_for(index as usize))),
    }
}

fn to_hsla(rgb: Rgb) -> Hsla {
    crate::theme::hex(((rgb.r as u32) << 16) | ((rgb.g as u32) << 8) | rgb.b as u32)
}

/// The 16 named colors (Helm's warm palette), the 6×6×6 cube, the grays,
/// and the special foreground, background and cursor colors.
pub fn rgb_for(index: usize) -> Rgb {
    use crate::theme::rgb::*;
    const NAMED: [u32; 16] = [
        BASE, DANGER, SUCCESS, ATTENTION, RUNNING, REVIEW, 0x8fbcb4, 0xd8d2c8, 0x6e6a63, 0xe0a493,
        0xb2c9a3, 0xe3bd7e, 0xa9bfd6, 0xc6bbdd, 0xa8cfc8, TEXT,
    ];
    let hex = |value: u32| Rgb {
        r: (value >> 16) as u8,
        g: (value >> 8) as u8,
        b: value as u8,
    };
    match index {
        0..=15 => hex(NAMED[index]),
        16..=231 => {
            let index = index - 16;
            let level = |n: usize| if n == 0 { 0 } else { (55 + n * 40) as u8 };
            Rgb {
                r: level(index / 36),
                g: level((index / 6) % 6),
                b: level(index % 6),
            }
        }
        232..=255 => {
            let gray = (8 + (index - 232) * 10) as u8;
            Rgb {
                r: gray,
                g: gray,
                b: gray,
            }
        }
        // Foreground, background (what the terminal is drawn on), cursor.
        256 => hex(TEXT),
        257 => hex(BASE),
        258 => hex(ACCENT),
        _ => hex(TEXT),
    }
}

/// A program running in a pseudo-terminal, its screen kept by
/// `alacritty_terminal`. Dropping it hangs the program up.
pub struct Pty {
    term: Arc<FairMutex<Term<Listener>>>,
    sender: EventLoopSender,
    size: GridSize,
    cell_width: f32,
    /// The program's exit code, once it ended.
    pub exited: Option<i32>,
    #[cfg(target_os = "macos")]
    process: Option<process::Process>,
}

impl Pty {
    /// Starts `program` in `cwd`. Feed the returned events back through
    /// [`Pty::handle`] (see [`forward_events`]).
    pub fn spawn(
        program: &str,
        args: Vec<String>,
        cwd: Option<PathBuf>,
        env: impl IntoIterator<Item = (String, String)>,
        size: GridSize,
    ) -> Result<(Self, async_channel::Receiver<TermEvent>), String> {
        let mut env: std::collections::HashMap<String, String> = env.into_iter().collect();
        env.insert("TERM".into(), "xterm-256color".into());
        env.insert("COLORTERM".into(), "truecolor".into());
        env.insert("TERM_PROGRAM".into(), "Helm".into());
        let (events, incoming) = async_channel::unbounded();
        let listener = Listener(events);
        let term = Arc::new(FairMutex::new(Term::new(
            Config::default(),
            &size,
            listener.clone(),
        )));
        let options = Options {
            shell: Some(Shell::new(program.to_string(), args)),
            working_directory: cwd,
            drain_on_exit: true,
            env,
            #[cfg(target_os = "windows")]
            escape_args: true,
        };
        let pty = tty::new(&options, size.window_size(CELL_WIDTH), 0)
            .map_err(|error| format!("Couldn't start {program}: {error}"))?;
        #[cfg(target_os = "macos")]
        let process = process::Process::new(&pty);
        let event_loop = EventLoop::new(term.clone(), listener, pty, true, false)
            .map_err(|error| error.to_string())?;
        let sender = event_loop.channel();
        event_loop.spawn();
        Ok((
            Self {
                term,
                sender,
                size,
                cell_width: CELL_WIDTH,
                exited: None,
                #[cfg(target_os = "macos")]
                process,
            },
            incoming,
        ))
    }

    /// Answers what the program asked of the terminal and notes its exit.
    pub fn handle(&mut self, event: TermEvent) {
        match event {
            TermEvent::ChildExit(code) => self.exited = Some(code),
            TermEvent::Exit => {
                self.exited.get_or_insert(0);
            }
            TermEvent::PtyWrite(text) => self.write(text.into_bytes()),
            TermEvent::ColorRequest(index, format) => {
                self.write(format(rgb_for(index)).into_bytes());
            }
            TermEvent::TextAreaSizeRequest(format) => {
                let size = self.size.window_size(self.cell_width);
                self.write(format(size).into_bytes());
            }
            // Programs can't set the clipboard (OSC 52): output alone, a file
            // `cat`ed say, could otherwise swap what you're about to paste.
            _ => {}
        }
    }

    pub fn write(&self, bytes: Vec<u8>) {
        if self.exited.is_none() {
            let _ = self.sender.send(Msg::Input(bytes.into()));
        }
    }

    pub fn mode(&self) -> TermMode {
        *self.term.lock().mode()
    }

    /// A key press: ⌘V pastes, other ⌘ keys are left to Helm, the rest go to
    /// the program. True when the terminal took it.
    pub fn key(&self, keystroke: &Keystroke, cx: &App) -> bool {
        if keystroke.modifiers.platform {
            if keystroke.key == "v"
                && let Some(text) = cx.read_from_clipboard().and_then(|item| item.text())
            {
                self.write(paste_bytes(&text, self.mode()));
                return true;
            }
            return false;
        }
        let Some(bytes) = key_bytes(keystroke, self.mode()) else {
            return false;
        };
        self.term.lock().scroll_display(Scroll::Bottom);
        self.write(bytes);
        true
    }

    /// The visible rows, with the cursor when `cursor` is set.
    pub fn lines(&self, cursor: bool) -> Vec<StyledLine> {
        styled_lines(
            &self.term.lock(),
            self.size.rows as usize,
            cursor && self.exited.is_none(),
        )
    }

    /// Fits the terminal to `size` cells of `cell_width`. False when it
    /// already was.
    pub fn resize(&mut self, size: GridSize, cell_width: f32) -> bool {
        if size == self.size && cell_width == self.cell_width {
            return false;
        }
        self.size = size;
        self.cell_width = cell_width;
        self.term.lock().resize(size);
        let _ = self.sender.send(Msg::Resize(size.window_size(cell_width)));
        true
    }

    pub fn scroll(&self, scroll: Scroll) {
        self.term.lock().scroll_display(scroll);
    }

    /// Whether the program itself is in front, not one it started. `None`
    /// where Helm can't tell.
    fn in_front(&self) -> Option<bool> {
        #[cfg(target_os = "macos")]
        return self.process.as_ref()?.in_front();
        #[cfg(not(target_os = "macos"))]
        None
    }

    /// The folder the program is in, where Helm can tell.
    fn folder(&self) -> Option<PathBuf> {
        #[cfg(target_os = "macos")]
        return self.process.as_ref()?.folder();
        #[cfg(not(target_os = "macos"))]
        None
    }

    /// Whether a shell is reading a command. Shells ask for bracketed paste
    /// while they do, and take that back when a command starts; so do some
    /// programs, but then the shell isn't in front.
    fn at_prompt(&self) -> bool {
        let mode = self.mode();
        self.exited.is_none()
            && mode.contains(TermMode::BRACKETED_PASTE)
            && !mode.contains(TermMode::ALT_SCREEN)
            && self.in_front() != Some(false)
    }

    /// The row the cursor is in, and how far in: the prompt, when a shell is
    /// at an empty one.
    fn cursor_row(&self) -> CursorRow {
        let term = self.term.lock();
        let cursor = term.grid().cursor.point;
        let text: String = term.grid()[cursor.line]
            .into_iter()
            .map(|cell| cell.c)
            .collect();
        (text.trim_end().to_string(), cursor.column.0)
    }

    /// Gives a shell at its prompt a whole command, and starts it.
    fn submit(&self, command: &str) {
        let mode = self.mode();
        let mut bytes = if mode.contains(TermMode::BRACKETED_PASTE) {
            paste_bytes(command, mode)
        } else {
            // Typed a line at a time. ⌃V keeps a tab from completing a name.
            command
                .replace('\n', "\r")
                .replace('\t', "\x16\t")
                .into_bytes()
        };
        bytes.push(b'\r');
        self.leave_prompt(bytes);
    }

    /// Sends what ends the shell's prompt. The shell asks for bracketed paste
    /// again at its next one, so `at_prompt` can't mistake this one for that.
    fn leave_prompt(&self, bytes: Vec<u8>) {
        let mut term = self.term.lock();
        term.scroll_display(Scroll::Bottom);
        term.unset_private_mode(NamedPrivateMode::BracketedPaste.into());
        drop(term);
        self.write(bytes);
    }
}

type CursorRow = (String, usize);

/// What macOS says about the program in a terminal.
#[cfg(target_os = "macos")]
mod process {
    use std::ffi::OsStr;
    use std::fs::File;
    use std::os::fd::AsRawFd as _;
    use std::os::unix::ffi::OsStrExt as _;
    use std::path::PathBuf;

    pub struct Process {
        id: libc::pid_t,
        /// Helm's side of the terminal.
        terminal: File,
    }

    impl Process {
        pub fn new(pty: &alacritty_terminal::tty::Pty) -> Option<Self> {
            Some(Self {
                id: pty.child().id().try_into().ok()?,
                terminal: pty.file().try_clone().ok()?,
            })
        }

        pub fn in_front(&self) -> Option<bool> {
            // SAFETY: the file is open for as long as `self` is.
            let front = unsafe { libc::tcgetpgrp(self.terminal.as_raw_fd()) };
            (front > 0).then_some(front == self.id)
        }

        pub fn folder(&self) -> Option<PathBuf> {
            // SAFETY: the struct is plain numbers, for which zero is valid.
            let mut info: libc::proc_vnodepathinfo = unsafe { std::mem::zeroed() };
            let size = std::mem::size_of_val(&info) as libc::c_int;
            // SAFETY: the call writes at most `size` bytes to `info`.
            let written = unsafe {
                libc::proc_pidinfo(
                    self.id,
                    libc::PROC_PIDVNODEPATHINFO,
                    0,
                    (&raw mut info).cast(),
                    size,
                )
            };
            if written != size {
                return None;
            }
            let path: Vec<u8> = info
                .pvi_cdir
                .vip_path
                .as_flattened()
                .iter()
                .map(|byte| *byte as u8)
                .take_while(|byte| *byte != 0)
                .collect();
            Some(PathBuf::from(OsStr::from_bytes(&path)))
        }
    }
}

impl Drop for Pty {
    fn drop(&mut self) {
        // Stopping the event loop drops the PTY, which hangs up the program.
        let _ = self.sender.send(Msg::Shutdown);
    }
}

/// Feeds a terminal's events to the view holding its [`Pty`], a burst at a
/// time, redrawing once per burst.
pub fn forward_events<V: 'static>(
    incoming: async_channel::Receiver<TermEvent>,
    cx: &mut Context<V>,
    pty: fn(&mut V) -> Option<&mut Pty>,
) -> Task<()> {
    cx.spawn(async move |this, cx| {
        while let Ok(event) = incoming.recv().await {
            let mut batch = vec![event];
            while let Ok(more) = incoming.try_recv() {
                batch.push(more);
            }
            let updated = this.update(cx, |view, cx| {
                if let Some(pty) = pty(view) {
                    for event in batch {
                        pty.handle(event);
                    }
                }
                cx.notify();
            });
            if updated.is_err() {
                break;
            }
        }
    })
}

/// The rows of a terminal as elements.
pub fn line_elements(lines: Vec<StyledLine>) -> impl Iterator<Item = Stateful<Div>> {
    lines.into_iter().enumerate().map(|(index, (text, runs))| {
        div()
            .id(("terminal-line", index))
            .h(px(LINE_HEIGHT))
            .whitespace_nowrap()
            .child(StyledText::new(text).with_highlights(runs))
    })
}

/// A command waiting for the shell to be at its prompt.
struct Waiting {
    command: String,
    since: Instant,
    /// What the cursor's row was when last looked at, and since when.
    row: CursorRow,
    still_since: Instant,
    /// The shell started somewhere else and was sent to the folder.
    sent_home: bool,
}

/// A login shell running in a folder, sized to fit its tab.
pub struct TerminalView {
    root: PathBuf,
    /// Opened to run commands from the thread.
    for_commands: bool,
    waiting: Option<Waiting>,
    /// The row of the shell's first prompt, with nothing typed.
    prompt: Option<CursorRow>,
    /// The human typed something since the last command from the thread, or
    /// that command left the shell waiting for the rest of it.
    touched: bool,
    /// Why a command didn't run.
    notice: Option<SharedString>,
    _waiting: Option<Task<()>>,
    pty: Option<Pty>,
    error: Option<String>,
    /// Wheel movement not yet scrolled a whole line.
    scroll_rest: f32,
    /// The size last measured for the tab, so a resize is asked for only
    /// when it changes.
    measured: Rc<Cell<Option<(GridSize, f32)>>>,
    focus: FocusHandle,
    /// The shell's name.
    shell: String,
    _events: Option<Task<()>>,
}

/// Whether two paths are the same folder.
fn same(a: &Path, b: &Path) -> bool {
    let real = |path: &Path| path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    a == b || real(a) == real(b)
}

/// Options that make an interactive `shell` take a command as a script would.
/// Without them zsh has no comments, so `rm a # not b` removes b too, and
/// `!` stands for an earlier command, in `#!/bin/sh` as well.
fn literal_options(shell: &str) -> &'static [&'static str] {
    match shell {
        "zsh" => &["-o", "interactivecomments", "-o", "nobanghist"],
        "bash" => &["+H"],
        _ => &[],
    }
}

impl TerminalView {
    pub fn new(root: PathBuf, cx: &mut Context<Self>) -> Self {
        Self::open(root, false, cx)
    }

    /// A terminal for the commands the human runs from a thread.
    pub fn for_commands(root: PathBuf, cx: &mut Context<Self>) -> Self {
        Self::open(root, true, cx)
    }

    fn open(root: PathBuf, for_commands: bool, cx: &mut Context<Self>) -> Self {
        let mut view = Self {
            root,
            for_commands,
            waiting: None,
            prompt: None,
            touched: false,
            notice: None,
            _waiting: None,
            pty: None,
            error: None,
            scroll_rest: 0.,
            measured: Rc::new(Cell::new(None)),
            focus: cx.focus_handle(),
            shell: String::new(),
            _events: None,
        };
        view.spawn(cx);
        view
    }

    pub fn focus(&self, window: &mut Window, cx: &mut App) {
        self.focus.focus(window, cx);
    }

    /// Whether a command from the thread can go straight in: this terminal
    /// was opened for them, and its shell is at an empty prompt in the
    /// thread's folder.
    pub fn takes_commands(&self) -> bool {
        self.for_commands
            && self.waiting.is_none()
            && self.pty.as_ref().is_some_and(|pty| {
                pty.at_prompt()
                    && pty.in_front() == Some(true)
                    && pty.folder().is_some_and(|folder| same(&folder, &self.root))
                    && (!self.touched || self.prompt.as_ref() == Some(&pty.cursor_row()))
            })
    }

    /// Runs `command` in the shell, as soon as it's at its prompt. It goes in
    /// as one paste, so all of its lines are one command to the shell, and
    /// programs it starts can't read the rest of it as their input.
    ///
    /// The caller has checked it for control characters (`commands::read`)
    /// and, but for a new terminal, that this one `takes_commands`.
    pub fn run(&mut self, command: String, cx: &mut Context<Self>) {
        self.notice = None;
        if self.takes_commands() {
            self.submit(&command);
            return;
        }
        let now = Instant::now();
        self.waiting = Some(Waiting {
            command,
            since: now,
            row: CursorRow::default(),
            still_since: now,
            sent_home: false,
        });
        self._waiting = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(PROMPT_CHECK).await;
                match this.update(cx, |view, cx| view.run_waiting(cx)) {
                    Ok(true) => {}
                    _ => break,
                }
            }
        }));
    }

    fn submit(&mut self, command: &str) {
        if let Some(pty) = &self.pty {
            pty.submit(command);
            self.touched = commands::is_unfinished(command);
        }
    }

    /// Sends the waiting command if the shell is ready for it. False once
    /// there's nothing to wait for.
    fn run_waiting(&mut self, cx: &mut Context<Self>) -> bool {
        let (Some(waiting), Some(pty)) = (&mut self.waiting, &self.pty) else {
            // The shell didn't start; `error` says why.
            self.waiting = None;
            return false;
        };
        if pty.exited.is_some() || waiting.since.elapsed() > PROMPT_WAIT {
            self.waiting = None;
            self.notice = Some("The shell didn't get to its prompt, so nothing was run.".into());
            cx.notify();
            return false;
        }
        // Before its tab is laid out the shell's size is a guess, and what's
        // on screen would have to wrap again.
        if self.measured.get().is_none() && waiting.since.elapsed() < LAYOUT_WAIT {
            return true;
        }
        // The prompt has been drawn once the row stays as it is.
        let row = pty.cursor_row();
        if row != waiting.row {
            waiting.row = row;
            waiting.still_since = Instant::now();
            return true;
        }
        let ready = pty.at_prompt()
            // An old Bash (macOS has 3.2) and `sh` never say so.
            || (!matches!(self.shell.as_str(), "zsh" | "fish")
                && pty.in_front() != Some(false)
                && waiting.row != CursorRow::default()
                && waiting.still_since.elapsed() > PROMPT_QUIET);
        if !ready {
            return true;
        }
        if self.touched {
            // Typed while the shell was starting: ⌃C for an empty prompt.
            pty.leave_prompt(vec![0x03]);
            self.touched = false;
            waiting.row = CursorRow::default();
            return true;
        }
        if pty
            .folder()
            .is_some_and(|folder| !same(&folder, &self.root))
        {
            // The shell's own startup files went somewhere else.
            if waiting.sent_home {
                self.waiting = None;
                self.notice =
                    Some("The shell won't stay in this folder, so nothing was run.".into());
                cx.notify();
                return false;
            }
            waiting.sent_home = true;
            waiting.row = CursorRow::default();
            let folder = self.root.display().to_string().replace('\'', "'\\''");
            pty.submit(&format!("cd '{folder}'"));
            return true;
        }
        self.prompt = Some(waiting.row.clone());
        let command = std::mem::take(&mut waiting.command);
        self.waiting = None;
        self.submit(&command);
        false
    }

    fn spawn(&mut self, cx: &mut Context<Self>) {
        // The shell would start in Helm's own folder instead.
        if self.for_commands && !self.root.is_dir() {
            self.error = Some("This folder isn't there any more.".into());
            return;
        }
        // The login shell's environment, so the PATH matches a real terminal's.
        let mut env: Vec<(String, String)> = AppState::global(cx)
            .env()
            .map(|env| env.vars.clone())
            .unwrap_or_else(|| std::env::vars().collect());
        let shell = env
            .iter()
            .find(|(name, value)| name == "SHELL" && !value.is_empty())
            .map(|(_, value)| value.clone())
            .unwrap_or_else(|| "/bin/zsh".into());
        self.shell = shell.rsplit('/').next().unwrap_or(&shell).to_string();
        let mut args = vec!["-l".to_string()];
        if self.for_commands {
            args.extend(
                literal_options(&self.shell)
                    .iter()
                    .map(|arg| arg.to_string()),
            );
            // Oh My Zsh rewrites addresses as they're pasted.
            env.push(("DISABLE_MAGIC_FUNCTIONS".into(), "true".into()));
        }
        let size = self
            .measured
            .get()
            .map(|(size, _)| size)
            .unwrap_or(GridSize {
                columns: 80,
                rows: 24,
            });
        match Pty::spawn(&shell, args, Some(self.root.clone()), env, size) {
            Ok((mut pty, incoming)) => {
                if let Some((size, cell_width)) = self.measured.get() {
                    pty.resize(size, cell_width);
                }
                self.pty = Some(pty);
                self.error = None;
                self._events = Some(forward_events(incoming, cx, |view: &mut Self| {
                    view.pty.as_mut()
                }));
            }
            Err(error) => self.error = Some(error),
        }
    }

    fn restart(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.pty = None;
        self.waiting = None;
        self.prompt = None;
        self.touched = false;
        self.notice = None;
        self.spawn(cx);
        self.focus(window, cx);
        cx.notify();
    }

    fn on_key(&mut self, event: &KeyDownEvent, cx: &mut Context<Self>) {
        if self
            .pty
            .as_ref()
            .is_some_and(|pty| pty.key(&event.keystroke, cx))
        {
            self.touched = true;
            cx.stop_propagation();
        }
    }

    fn write(&mut self, bytes: Vec<u8>) {
        if let Some(pty) = &self.pty {
            self.touched = true;
            pty.write(bytes);
        }
    }

    fn on_scroll(&mut self, event: &ScrollEvent, cx: &mut Context<Self>) {
        let Some(pty) = &self.pty else {
            return;
        };
        let delta = event.delta.pixel_delta(px(LINE_HEIGHT)).y;
        self.scroll_rest += f32::from(delta) / LINE_HEIGHT;
        let lines = self.scroll_rest.trunc() as i32;
        if lines == 0 {
            return;
        }
        self.scroll_rest -= lines as f32;
        let mode = pty.mode();
        if mode.contains(TermMode::ALT_SCREEN) {
            // Full-screen programs scroll with the arrow keys, as in other terminals.
            let key = if lines > 0 { "A" } else { "B" };
            let prefix = if mode.contains(TermMode::APP_CURSOR) {
                "\x1bO"
            } else {
                "\x1b["
            };
            let bytes = format!("{prefix}{key}").repeat(lines.unsigned_abs() as usize);
            self.write(bytes.into_bytes());
        } else {
            pty.scroll(Scroll::Delta(lines));
            cx.notify();
        }
    }

    /// Fits the terminal to the space it was given.
    fn fit(&mut self, size: GridSize, cell_width: f32, cx: &mut Context<Self>) {
        if self
            .pty
            .as_mut()
            .is_some_and(|pty| pty.resize(size, cell_width))
        {
            cx.notify();
        }
    }
}

impl Focusable for TerminalView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for TerminalView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mono = cx.theme().mono_font_family.clone();
        let focused = self.focus.is_focused(window);
        let lines = self
            .pty
            .as_ref()
            .map(|pty| pty.lines(focused))
            .unwrap_or_default();
        let exited = self.pty.as_ref().and_then(|pty| pty.exited);
        let ended: Option<SharedString> = match (&self.error, exited) {
            (Some(error), _) => Some(error.clone().into()),
            (None, Some(0)) => Some("The shell exited.".into()),
            (None, Some(code)) => Some(format!("The shell exited with code {code}.").into()),
            (None, None) => None,
        };
        let restart = ended.is_some();
        let note = ended.or_else(|| self.notice.clone());
        let entity = cx.entity().downgrade();
        let measured = self.measured.clone();
        let measure = {
            let mono = mono.clone();
            canvas(
                move |bounds, window, cx| {
                    let font_id = window.text_system().resolve_font(&font(mono.clone()));
                    let cell_width = window
                        .text_system()
                        .advance(font_id, px(FONT_SIZE), 'm')
                        .map(|advance| f32::from(advance.width))
                        .unwrap_or(CELL_WIDTH)
                        .max(1.);
                    let size = GridSize {
                        columns: (f32::from(bounds.size.width) / cell_width).floor().max(2.) as u16,
                        rows: (f32::from(bounds.size.height) / LINE_HEIGHT)
                            .floor()
                            .max(1.) as u16,
                    };
                    // Only a new size is worth a resize, after this frame
                    // (the view isn't free while it paints).
                    if measured.get() != Some((size, cell_width)) {
                        measured.set(Some((size, cell_width)));
                        let entity = entity.clone();
                        cx.defer(move |cx| {
                            let _ = entity.update(cx, |view, cx| view.fit(size, cell_width, cx));
                        });
                    }
                },
                |_, _, _, _| {},
            )
            .absolute()
            .size_full()
        };

        v_flex()
            .id("terminal")
            .key_context("Terminal")
            .track_focus(&self.focus)
            .size_full()
            .bg(palette::base())
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| this.on_key(event, cx)))
            .on_action(cx.listener(|this, _: &SendEscape, _, _| this.write(vec![0x1b])))
            .on_action(cx.listener(|this, _: &SendTab, _, _| this.write(b"\t".to_vec())))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _: &MouseDownEvent, window, cx| this.focus(window, cx)),
            )
            .on_scroll(cx.listener(|this, event: &ScrollEvent, _, cx| this.on_scroll(event, cx)))
            .child(
                div().flex_1().min_h_0().px_2().py_1p5().child(
                    div()
                        .relative()
                        .size_full()
                        .overflow_hidden()
                        .font_family(mono)
                        .text_size(px(FONT_SIZE))
                        .line_height(px(LINE_HEIGHT))
                        .text_color(palette::text())
                        .child(measure)
                        .children(line_elements(lines)),
                ),
            )
            .when_some(note, |view, note| {
                view.child(
                    h_flex()
                        .flex_shrink_0()
                        .gap_2()
                        .px_3()
                        .py_2()
                        .border_t_1()
                        .border_color(palette::hairline())
                        .text_xs()
                        .text_color(palette::muted())
                        .child(div().flex_1().min_w_0().truncate().child(note))
                        .when(restart, |bar| {
                            bar.child(
                                Button::new("terminal-restart")
                                    .label("Start a new shell")
                                    .ghost()
                                    .xsmall()
                                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                        this.restart(window, cx)
                                    })),
                            )
                        }),
                )
            })
    }
}

// macOS always has zsh, and only there can Helm tell who's in front.
#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::{GridSize, Pty, literal_options, paste_bytes, same};
    use alacritty_terminal::term::TermMode;
    use std::path::Path;
    use std::time::{Duration, Instant};

    const SIZE: GridSize = GridSize {
        columns: 100,
        rows: 40,
    };

    /// A shell as Run opens it, without the human's startup files.
    fn shell(program: &str, folder: &Path) -> Pty {
        let name = program.rsplit('/').next().unwrap();
        let args = ["-l"].iter().chain(literal_options(name));
        let home = folder.display().to_string();
        let env = [
            ("PATH", "/usr/bin:/bin"),
            ("HOME", &home),
            ("ZDOTDIR", &home),
            ("HISTFILE", "/dev/null"),
            ("PS1", "here> "),
        ];
        let (pty, _) = Pty::spawn(
            program,
            args.map(|arg| arg.to_string()).collect(),
            Some(folder.to_path_buf()),
            env.map(|(name, value)| (name.to_string(), value.to_string())),
            SIZE,
        )
        .unwrap();
        pty
    }

    fn wait(what: &str, pty: &Pty, done: impl Fn(&Pty) -> bool) {
        let start = Instant::now();
        while !done(pty) {
            assert!(
                start.elapsed() < Duration::from_secs(20),
                "{what}: {:#?}",
                screen(pty)
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn screen(pty: &Pty) -> Vec<String> {
        pty.lines(false)
            .into_iter()
            .map(|(line, _)| line.trim_end().to_string())
            .filter(|line| !line.is_empty())
            .collect()
    }

    #[test]
    fn zsh_takes_a_command_as_it_is_shown() {
        let folder = tempfile::tempdir().unwrap();
        // zsh's first-run questions are for shells without a startup file.
        std::fs::write(folder.path().join(".zshrc"), "PS1='here> '\n").unwrap();
        let pty = shell("/bin/zsh", folder.path());
        wait("the first prompt", &pty, Pty::at_prompt);
        let prompt = pty.cursor_row();
        assert_eq!(prompt, ("here>".to_string(), 6));
        assert!(same(&pty.folder().unwrap(), folder.path()));

        // Several lines, a comment, a heredoc with `#!` and a tab, and a
        // command that would read the lines after it if it could.
        pty.submit(
            "echo one # two\ncat > x <<'EOF'\n#!/bin/sh\n\techo \"hi!there\"\nEOF\ncat\necho last",
        );
        assert!(!pty.at_prompt(), "until the shell is back at one");
        wait("cat to be in front", &pty, |pty| {
            pty.in_front() == Some(false) && screen(pty).contains(&"one".to_string())
        });
        assert!(!pty.at_prompt());
        assert!(!screen(&pty).contains(&"last".to_string()));
        pty.write(vec![0x04]);
        wait("the next prompt", &pty, Pty::at_prompt);
        assert!(screen(&pty).contains(&"last".to_string()));
        assert_eq!(pty.cursor_row(), prompt);
        assert_eq!(
            std::fs::read_to_string(folder.path().join("x")).unwrap(),
            "#!/bin/sh\n\techo \"hi!there\"\n"
        );

        // Something typed shows in the prompt's row.
        pty.write(b"rm ".to_vec());
        wait("the typed text", &pty, |pty| pty.cursor_row() != prompt);
        assert!(pty.at_prompt());
    }

    #[test]
    fn a_paste_has_no_control_characters() {
        let hidden = "a\x1b[201~\r\n\tb\u{9b}201~\x03\x7f\nç";
        let text = "a[201~\r\tb201~\rç";
        assert_eq!(paste_bytes(hidden, TermMode::NONE), text.as_bytes());
        assert_eq!(
            paste_bytes(hidden, TermMode::BRACKETED_PASTE),
            format!("\x1b[200~{text}\x1b[201~").into_bytes()
        );
    }

    #[test]
    fn a_paste_that_tries_to_end_itself_does_not_run() {
        let folder = tempfile::tempdir().unwrap();
        std::fs::write(folder.path().join(".zshrc"), "PS1='here> '\n").unwrap();
        let pty = shell("/bin/zsh", folder.path());
        wait("the first prompt", &pty, Pty::at_prompt);
        pty.write(paste_bytes("echo hi\x1b[201~\n> ran\n", pty.mode()));
        // Another key shows that the shell has dealt with all of the paste.
        pty.write(b"#end".to_vec());
        wait("the paste", &pty, |pty| {
            screen(pty).iter().any(|line| line.contains("#end"))
        });
        assert!(pty.at_prompt());
        assert!(!folder.path().join("ran").exists(), "{:#?}", screen(&pty));
    }

    #[test]
    fn a_shell_without_bracketed_paste_takes_it_line_by_line() {
        let folder = tempfile::tempdir().unwrap();
        let pty = shell("/bin/bash", folder.path());
        wait("the first prompt", &pty, |pty| pty.cursor_row().1 > 0);
        pty.submit("cat > x <<EOF\n#!/bin/sh\n\ta!b\nEOF\necho finished > y");
        wait("the last line", &pty, |_| folder.path().join("y").exists());
        assert_eq!(
            std::fs::read_to_string(folder.path().join("x")).unwrap(),
            "#!/bin/sh\n\ta!b\n"
        );
    }
}

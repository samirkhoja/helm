//! The sign-in terminal: runs an agent's own login command (`claude`, then
//! `/login`; `codex login`; an ACP terminal sign-in method) in a small
//! terminal inside Helm, so signing in never means leaving the app.
//!
//! It is a real terminal (a PTY with `alacritty_terminal` parsing its output),
//! so interactive login screens work: arrow keys, Enter, Esc, pasting a code.
//! When it closes, the threads waiting on that agent try again.

use std::path::{Path, PathBuf};

use gpui_kit::assets::IconName;
use gpui_kit::component::ActiveTheme as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::{Icon, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::*;
use helm_acp::AuthChoice;
use helm_harness::{Environment, Harness};

use crate::items::icon;
use crate::terminal::{
    CELL_WIDTH, FONT_SIZE, GridSize, LINE_HEIGHT, Pty, SendEscape, SendTab, StyledLine,
    forward_events, line_elements,
};
use crate::theme::palette;

const SIZE: GridSize = GridSize {
    columns: 100,
    rows: 26,
};

/// What to run, and for which agent.
#[derive(Clone, Debug)]
pub struct LoginRequest {
    pub harness: String,
    pub title: String,
    pub program: PathBuf,
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
    /// What to do once it's running.
    pub note: Option<String>,
}

impl LoginRequest {
    /// `harness`'s own login command (`claude`, `codex login`, …).
    pub fn command(harness: &Harness, env: &Environment) -> Result<Self, String> {
        let (program, args) = harness.login_program(env)?;
        Ok(Self::new(
            harness,
            program,
            args,
            env.vars.clone(),
            harness.login_note.clone(),
        ))
    }

    /// One of the agent's ACP terminal sign-in methods: its own program, run
    /// with the method's arguments and environment.
    pub fn method(
        harness: &Harness,
        method: &AuthChoice,
        env: &Environment,
        root: &Path,
    ) -> Result<Self, String> {
        let launch = harness
            .launch(env, root)
            .map_err(|_| format!("{} isn't installed yet.", harness.name))?;
        let mut args = launch.args;
        args.extend(method.terminal_args.iter().cloned());
        let mut vars = launch.env;
        vars.extend(method.terminal_env.iter().cloned());
        Ok(Self::new(
            harness,
            launch.program,
            args,
            vars,
            method.description.clone(),
        ))
    }

    fn new(
        harness: &Harness,
        program: PathBuf,
        args: Vec<String>,
        env: Vec<(String, String)>,
        note: Option<String>,
    ) -> Self {
        Self {
            harness: harness.id.clone(),
            title: format!("Sign in to {}", harness.name),
            program,
            args,
            env,
            note,
        }
    }
}

/// The label for a button that runs `command` (a login command):
/// "Sign in with claude".
pub fn login_label(command: &[String]) -> String {
    format!(
        "Sign in with {}",
        command
            .first()
            .map(|program| program_name(program))
            .unwrap_or("")
    )
}

pub enum LoginEvent {
    /// The user closed the terminal (the command may still have been running).
    Closed,
}

pub struct LoginTerminal {
    pub request: LoginRequest,
    pty: Option<Pty>,
    error: Option<String>,
    focus: FocusHandle,
    _events: Option<Task<()>>,
}

impl EventEmitter<LoginEvent> for LoginTerminal {}

impl LoginTerminal {
    /// Whether the command has ended (development builds only).
    #[cfg(feature = "dev-tools")]
    pub fn dev_finished(&self) -> bool {
        self.exited().is_some() || self.error.is_some()
    }

    pub fn new(request: LoginRequest, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let focus = cx.focus_handle();
        focus.focus(window, cx);
        let mut terminal = Self {
            request,
            pty: None,
            error: None,
            focus,
            _events: None,
        };
        let program = terminal.request.program.to_string_lossy().into_owned();
        match Pty::spawn(
            &program,
            terminal.request.args.clone(),
            dirs::home_dir(),
            terminal.request.env.clone(),
            SIZE,
        ) {
            Ok((pty, incoming)) => {
                terminal.pty = Some(pty);
                terminal._events = Some(forward_events(incoming, cx, |this: &mut Self| {
                    this.pty.as_mut()
                }));
            }
            Err(error) => terminal.error = Some(error),
        }
        terminal
    }

    fn exited(&self) -> Option<i32> {
        self.pty.as_ref().and_then(|pty| pty.exited)
    }

    fn write(&self, bytes: Vec<u8>) {
        if let Some(pty) = &self.pty {
            pty.write(bytes);
        }
    }

    fn paste(&self, cx: &App) {
        if let Some(pty) = &self.pty
            && let Some(text) = cx.read_from_clipboard().and_then(|item| item.text())
        {
            pty.write(crate::terminal::paste_bytes(&text, pty.mode()));
        }
    }

    fn on_key(&mut self, event: &KeyDownEvent, cx: &mut Context<Self>) {
        if self
            .pty
            .as_ref()
            .is_some_and(|pty| pty.key(&event.keystroke, cx))
        {
            cx.stop_propagation();
        }
    }

    /// Visible lines as text with styled ranges, plus links in them.
    fn lines(&self) -> (Vec<StyledLine>, Vec<String>) {
        let Some(pty) = &self.pty else {
            return (Vec::new(), Vec::new());
        };
        let lines = pty.lines(true);
        let mut links = Vec::new();
        for (text, _) in &lines {
            for word in text.split_whitespace() {
                let word = word.trim_matches(|c: char| {
                    matches!(c, '(' | ')' | '<' | '>' | '"' | '\'' | ',' | '.')
                });
                if (word.starts_with("https://") || word.starts_with("http://localhost"))
                    && !links.iter().any(|link: &String| link == word)
                {
                    links.push(word.to_string());
                }
            }
        }
        (lines, links)
    }
}

impl Render for LoginTerminal {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mono = cx.theme().mono_font_family.clone();
        let (lines, links) = self.lines();
        let status: SharedString = match (&self.error, self.exited()) {
            (Some(error), _) => error.clone().into(),
            (None, Some(0)) => "Finished. Close this to continue.".into(),
            (None, Some(code)) => format!("Ended with code {code}. Close this to continue.").into(),
            (None, None) => "Running".into(),
        };
        let command =
            std::iter::once(program_name(&self.request.program.to_string_lossy()).to_string())
                .chain(self.request.args.iter().cloned())
                .collect::<Vec<_>>()
                .join(" ");

        v_flex()
            .id("login-terminal")
            .key_context("Terminal")
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| this.on_key(event, cx)))
            .on_action(cx.listener(|this, _: &SendEscape, _, _| this.write(vec![0x1b])))
            .on_action(cx.listener(|this, _: &SendTab, _, _| this.write(b"\t".to_vec())))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _: &MouseDownEvent, window, cx| this.focus.focus(window, cx)),
            )
            .w(px(SIZE.columns as f32 * CELL_WIDTH + 48.))
            .rounded_xl()
            .border_1()
            .border_color(palette::hairline())
            .bg(palette::panel_raised())
            .shadow_lg()
            .overflow_hidden()
            .child(
                h_flex()
                    .px_4()
                    .py_3()
                    .gap_2()
                    .border_b_1()
                    .border_color(palette::hairline())
                    .child(icon(IconName::CircleUser).text_color(palette::accent()))
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .child(
                                div()
                                    .text_sm()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(palette::text())
                                    .child(self.request.title.clone()),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(palette::subtle())
                                    .child(format!("{command} · {status}")),
                            ),
                    )
                    .child(
                        Button::new("login-paste")
                            .label("Paste")
                            .ghost()
                            .small()
                            .tooltip("Paste into the terminal (⌘V)")
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.paste(cx))),
                    )
                    .child(
                        Button::new("login-close")
                            .label(if self.exited().is_some() {
                                "Done"
                            } else {
                                "Close"
                            })
                            .primary()
                            .small()
                            .on_click(
                                cx.listener(|_, _: &ClickEvent, _, cx| cx.emit(LoginEvent::Closed)),
                            ),
                    ),
            )
            .when_some(self.request.note.clone(), |sheet, note| {
                sheet.child(
                    div()
                        .px_4()
                        .py_2()
                        .text_xs()
                        .text_color(palette::muted())
                        .bg(palette::accent().opacity(0.06))
                        .child(note),
                )
            })
            .child(
                v_flex()
                    .p_3()
                    .bg(palette::base())
                    .font_family(mono)
                    .text_size(px(FONT_SIZE))
                    .line_height(px(LINE_HEIGHT))
                    .text_color(palette::text())
                    .children(line_elements(lines)),
            )
            .when(!links.is_empty(), |sheet| {
                sheet.child(
                    h_flex()
                        .px_3()
                        .py_2()
                        .gap_1p5()
                        .flex_wrap()
                        .border_t_1()
                        .border_color(palette::hairline())
                        .children(links.into_iter().take(3).enumerate().map(|(index, link)| {
                            let shown: String = link.chars().take(60).collect();
                            Button::new(("login-link", index))
                                .label(if link.chars().count() > 60 {
                                    format!("{shown}…")
                                } else {
                                    shown
                                })
                                .icon(Icon::new(IconName::ExternalLink))
                                .ghost()
                                .xsmall()
                                .tooltip("Open in your browser")
                                .on_click(move |_, _, cx| cx.open_url(&link))
                        })),
                )
            })
    }
}

/// A command's program as people call it: `claude`, not `/usr/local/bin/claude`.
fn program_name(program: &str) -> &str {
    std::path::Path::new(program)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(program)
}

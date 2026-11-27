//! The thread view: transcript, plan, and composer for one `ThreadModel`.

use std::collections::{HashMap, HashSet};

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{InputEvent, Textarea, TextareaState};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::message_scroller::{MessageScroller, MessageScrollerState};
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::text::{TextView, TextViewState};
use gpui_kit::component::{ActiveTheme as _, Disableable as _, Icon, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::*;
use helm_core::{
    ConfigCategory, ConfigKind, ConfigOption, Item, NoticeSeverity, PermissionKind,
    PermissionOutcome, PlanStatus, StopReason, ToolCall, ToolContent, ToolStatus, TurnOrigin,
};

use crate::app_state::AppState;
use crate::items::{self, display_path, icon};
use crate::swarm_view::mcp_chip;
use crate::swarms;
use crate::theme::palette;
use crate::thread::{ThreadModel, ThreadModelEvent, ThreadStatus};
use helm_harness::Availability;

/// A cached Markdown document and how much of the item's text it has seen.
struct MarkdownCache {
    state: Entity<TextViewState>,
    synced_len: usize,
}

pub struct ThreadView {
    thread: Entity<ThreadModel>,
    scroller: Entity<MessageScrollerState>,
    composer: Entity<TextareaState>,
    markdown: HashMap<usize, MarkdownCache>,
    /// Items whose default expansion the user toggled.
    toggled: HashSet<usize>,
    _subscriptions: Vec<Subscription>,
}

impl ThreadView {
    pub fn new(thread: Entity<ThreadModel>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let count = thread.read(cx).transcript.len();
        let scroller = cx.new(|cx| MessageScrollerState::new(count, cx));
        let composer = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(1, 12)
                .placeholder("Ask the agent to do something…")
                .submit_on_enter(true)
        });

        let subscriptions = vec![
            cx.subscribe_in(&composer, window, Self::on_composer_event),
            cx.subscribe(
                &thread,
                |this, _, event: &ThreadModelEvent, cx| match event {
                    ThreadModelEvent::Transcript => this.sync_transcript(cx),
                    ThreadModelEvent::Status => cx.notify(),
                },
            ),
        ];

        Self {
            thread,
            scroller,
            composer,
            markdown: HashMap::new(),
            toggled: HashSet::new(),
            _subscriptions: subscriptions,
        }
    }

    pub fn thread(&self) -> &Entity<ThreadModel> {
        &self.thread
    }

    pub fn focus_composer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.composer
            .update(cx, |composer, cx| composer.focus(window, cx));
    }

    fn on_composer_event(
        &mut self,
        _: &Entity<TextareaState>,
        event: &InputEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let InputEvent::PressEnter { shift: false, .. } = event {
            self.submit(window, cx);
        }
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.composer.read(cx).value().to_string();
        if text.trim().is_empty() {
            return;
        }
        self.composer
            .update(cx, |composer, cx| composer.set_value("", window, cx));
        self.thread
            .update(cx, |thread, cx| thread.send_prompt(text, cx));
        self.scroller
            .update(cx, |scroller, cx| scroller.scroll_to_end(cx));
    }

    fn stop(&mut self, cx: &mut Context<Self>) {
        self.thread.update(cx, |thread, cx| thread.cancel(cx));
    }

    /// Brings the virtual list and cached Markdown in line with the transcript.
    fn sync_transcript(&mut self, cx: &mut Context<Self>) {
        let thread = self.thread.read(cx);
        let len = thread.transcript.len();
        let mut grown: Vec<(usize, String)> = Vec::new();
        for (&index, cache) in &self.markdown {
            if let Some(text) = item_markdown(thread.transcript.item(index))
                && text.len() > cache.synced_len
            {
                grown.push((index, text[cache.synced_len..].to_string()));
            }
        }

        let mut remeasure = Vec::new();
        for (index, delta) in grown {
            if let Some(cache) = self.markdown.get_mut(&index) {
                cache.synced_len += delta.len();
                cache
                    .state
                    .update(cx, |state, cx| state.push_str(&delta, cx));
                remeasure.push(index);
            }
        }

        self.scroller.update(cx, |scroller, cx| {
            let count = scroller.item_count();
            if len > count {
                scroller.append(len - count, cx);
            } else if len < count {
                scroller.reset(len, cx);
            }
            // Cards change height when tools update or permissions resolve.
            let start = count.saturating_sub(4);
            if start < len.min(count) {
                scroller.remeasure_items(start..len.min(count), cx);
            }
            for index in remeasure {
                if index < len {
                    scroller.remeasure_items(index..index + 1, cx);
                }
            }
        });
        cx.notify();
    }

    fn markdown_state(
        &mut self,
        index: usize,
        text: &str,
        cx: &mut Context<Self>,
    ) -> Entity<TextViewState> {
        if let Some(cache) = self.markdown.get(&index) {
            return cache.state.clone();
        }
        let state = cx.new(|cx| TextViewState::markdown(text, cx).selectable(true));
        self.markdown.insert(
            index,
            MarkdownCache {
                state: state.clone(),
                synced_len: text.len(),
            },
        );
        state
    }

    fn is_expanded(&self, index: usize, default: bool) -> bool {
        default != self.toggled.contains(&index)
    }

    fn toggle(&mut self, index: usize, cx: &mut Context<Self>) {
        if !self.toggled.remove(&index) {
            self.toggled.insert(index);
        }
        self.scroller.update(cx, |scroller, cx| {
            scroller.remeasure_items(index..index + 1, cx)
        });
        cx.notify();
    }

    fn render_item(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(item) = self.thread.read(cx).transcript.item(index).cloned() else {
            return div().into_any_element();
        };
        let body = match item {
            Item::User { text, origin, .. } => self.render_user(text, origin, cx),
            Item::Agent { text, .. } => {
                let state = self.markdown_state(index, &text, cx);
                div()
                    .w_full()
                    .text_sm()
                    .text_color(palette::text())
                    .child(TextView::new(&state))
                    .into_any_element()
            }
            Item::Thought { text, done, .. } => self.render_thought(index, text, done, cx),
            Item::Tool(call) => self.render_tool(index, call, window, cx),
            Item::Permission { request, outcome } => self.render_permission(request, outcome, cx),
            Item::TurnEnd {
                stop_reason,
                error,
                duration_ms,
                usage,
                ..
            } => render_turn_end(stop_reason, error, duration_ms, usage),
            Item::Notice { severity, text } => {
                let color = match severity {
                    NoticeSeverity::Error => palette::danger(),
                    NoticeSeverity::Warning => palette::attention(),
                    NoticeSeverity::Info => palette::running(),
                };
                v_flex()
                    .w_full()
                    .gap_1()
                    .px_3()
                    .py_2()
                    .rounded_lg()
                    .border_1()
                    .border_color(color.opacity(0.4))
                    .bg(color.opacity(0.06))
                    .text_sm()
                    .child(TextView::markdown(
                        SharedString::from(format!("notice-{index}")),
                        text,
                    ))
                    .into_any_element()
            }
        };
        // Keep the transcript at a readable measure, centered in wide windows.
        h_flex()
            .w_full()
            .justify_center()
            .px_6()
            .py_1p5()
            .child(div().w_full().max_w(px(780.)).child(body))
            .into_any_element()
    }

    fn render_user(
        &mut self,
        text: String,
        origin: TurnOrigin,
        _cx: &mut Context<Self>,
    ) -> AnyElement {
        match origin {
            TurnOrigin::Messages => {
                if let Some(messages) = helm_core::swarm::parse_delivery(&text) {
                    return render_incoming(messages);
                }
            }
            TurnOrigin::System => return render_from_helm(text),
            TurnOrigin::User => {}
        }
        let label = match origin {
            TurnOrigin::Messages => Some("Incoming messages"),
            _ => None,
        };
        h_flex()
            .w_full()
            .justify_end()
            .pt_2()
            .child(
                v_flex()
                    .max_w(px(620.))
                    .gap_1()
                    .px_3p5()
                    .py_2p5()
                    .rounded_xl()
                    .bg(palette::selected())
                    .text_sm()
                    .text_color(palette::text())
                    .when_some(label, |el, label| {
                        el.child(div().text_xs().text_color(palette::muted()).child(label))
                    })
                    .child(text),
            )
            .into_any_element()
    }

    fn render_thought(
        &mut self,
        index: usize,
        text: String,
        done: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let expanded = self.is_expanded(index, !done);
        let first_line: String = text
            .lines()
            .find(|line| !line.trim().is_empty())
            .unwrap_or("")
            .chars()
            .take(120)
            .collect();
        let state = expanded.then(|| self.markdown_state(index, &text, cx));
        v_flex()
            .w_full()
            .gap_1()
            .child(
                h_flex()
                    .id(SharedString::from(format!("thought-{index}")))
                    .gap_2()
                    .text_xs()
                    .text_color(palette::subtle())
                    .cursor_pointer()
                    .on_click(
                        cx.listener(move |this, _: &ClickEvent, _, cx| this.toggle(index, cx)),
                    )
                    .child(if done {
                        icon(IconName::Brain).into_any_element()
                    } else {
                        Spinner::new().with_size(px(16.)).into_any_element()
                    })
                    .child(if done { "Thought" } else { "Thinking" })
                    .when(!expanded, |el| {
                        el.child(div().truncate().max_w(px(520.)).child(first_line))
                    }),
            )
            .when_some(state, |el, state| {
                el.child(
                    div()
                        .pl_5()
                        .border_l_1()
                        .border_color(palette::hairline())
                        .text_xs()
                        .text_color(palette::muted())
                        .child(TextView::new(&state)),
                )
            })
            .into_any_element()
    }

    fn render_tool(
        &mut self,
        index: usize,
        call: ToolCall,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let root = self.thread.read(cx).root.clone();
        let has_diff = call
            .content
            .iter()
            .any(|content| matches!(content, ToolContent::Diff { .. }));
        let expanded = self.is_expanded(index, has_diff || call.status == ToolStatus::Failed);
        let has_body = !call.content.is_empty() || call.raw_input.is_some();

        let header = h_flex()
            .id(SharedString::from(format!("tool-{index}")))
            .w_full()
            .gap_2()
            .px_3()
            .py_2()
            .text_sm()
            .when(has_body, |el| {
                el.cursor_pointer().on_click(
                    cx.listener(move |this, _: &ClickEvent, _, cx| this.toggle(index, cx)),
                )
            })
            .child(match call.status {
                ToolStatus::InProgress => Spinner::new().with_size(px(16.)).into_any_element(),
                _ => icon(items::tool_icon(call.kind))
                    .text_color(palette::muted())
                    .into_any_element(),
            })
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_color(palette::text())
                    .child(call.title.clone()),
            )
            .children(call.locations.first().map(|location| {
                div()
                    .flex_shrink_0()
                    .text_xs()
                    .text_color(palette::subtle())
                    .child(match location.line {
                        Some(line) => format!("{}:{line}", display_path(&location.path, &root)),
                        None => display_path(&location.path, &root),
                    })
            }))
            .child(items::tool_status_chip(call.status))
            .when(has_body, |el| {
                el.child(
                    icon(if expanded {
                        IconName::ChevronDown
                    } else {
                        IconName::ChevronRight
                    })
                    .text_color(palette::subtle()),
                )
            });

        let mut body: Vec<AnyElement> = Vec::new();
        if expanded {
            for (content_index, content) in call.content.iter().enumerate() {
                body.push(match content {
                    ToolContent::Text { text } => div()
                        .text_xs()
                        .text_color(palette::muted())
                        .child(TextView::markdown(
                            SharedString::from(format!("tool-{index}-{content_index}")),
                            text.clone(),
                        ))
                        .into_any_element(),
                    ToolContent::Diff {
                        path,
                        old_text,
                        new_text,
                    } => items::diff_block(
                        &display_path(path, &root),
                        old_text.as_deref(),
                        new_text,
                        cx,
                    )
                    .into_any_element(),
                    ToolContent::Terminal { terminal_id } => items::mono_block(
                        format!("Command output is in the agent's terminal ({terminal_id})."),
                        cx,
                    )
                    .into_any_element(),
                    ToolContent::Other { summary } => {
                        items::mono_block(summary.clone(), cx).into_any_element()
                    }
                });
            }
            if call.content.is_empty()
                && let Some(input) = &call.raw_input
            {
                let pretty = serde_json::to_string_pretty(input).unwrap_or_default();
                body.push(items::mono_block(truncate(&pretty, 4000), cx).into_any_element());
            }
        }

        v_flex()
            .w_full()
            .rounded_lg()
            .border_1()
            .border_color(palette::hairline())
            .bg(palette::panel())
            .child(header)
            .when(!body.is_empty(), |el| {
                el.child(v_flex().gap_2().px_3().pb_3().children(body))
            })
            .into_any_element()
    }

    fn render_permission(
        &mut self,
        request: helm_core::PermissionRequest,
        outcome: Option<PermissionOutcome>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let request_id = request.request_id;
        if let Some(PermissionOutcome::Selected {
            automatic: true, ..
        }) = &outcome
        {
            return h_flex()
                .w_full()
                .gap_2()
                .px_3()
                .py_1()
                .text_xs()
                .text_color(palette::subtle())
                .child(icon(IconName::ShieldCheck).text_color(palette::success()))
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_color(palette::muted())
                        .child(request.title.clone()),
                )
                .child("· allowed by the swarm's policy")
                .into_any_element();
        }
        let resolved = outcome.as_ref().map(|outcome| match outcome {
            PermissionOutcome::Selected {
                option_id, kind, ..
            } => {
                let name = request
                    .options
                    .iter()
                    .find(|option| &option.id == option_id)
                    .map(|option| option.name.clone())
                    .unwrap_or_else(|| option_id.clone());
                (
                    name,
                    if kind.is_allow() {
                        palette::success()
                    } else {
                        palette::danger()
                    },
                )
            }
            PermissionOutcome::Cancelled => ("Cancelled".to_string(), palette::subtle()),
        });

        let buttons = request.options.iter().map(|option| {
            let option_id = option.id.clone();
            let button = Button::new(SharedString::from(format!(
                "perm-{request_id}-{}",
                option.id
            )))
            .label(option.name.clone());
            let button = match option.kind {
                PermissionKind::AllowOnce => button.primary(),
                PermissionKind::AllowAlways => button.outline(),
                _ => button.ghost(),
            };
            button.on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                let option_id = option_id.clone();
                this.thread.update(cx, |thread, cx| {
                    thread.respond_permission(request_id, Some(option_id), cx)
                });
            }))
        });

        v_flex()
            .w_full()
            .gap_2()
            .px_3()
            .py_2p5()
            .rounded_lg()
            .border_1()
            .border_color(if resolved.is_some() {
                palette::hairline()
            } else {
                palette::attention().opacity(0.5)
            })
            .bg(if resolved.is_some() {
                palette::panel()
            } else {
                palette::attention().opacity(0.06)
            })
            .child(
                h_flex()
                    .gap_2()
                    .text_sm()
                    .child(icon(IconName::ShieldAlert).text_color(palette::attention()))
                    .child(
                        div()
                            .flex_1()
                            .text_color(palette::text())
                            .child(request.title.clone()),
                    )
                    .when_some(resolved.clone(), |el, (label, color)| {
                        el.child(div().text_xs().text_color(color).child(label))
                    }),
            )
            .when(resolved.is_none(), |el| {
                el.child(h_flex().gap_2().flex_wrap().children(buttons))
            })
            .into_any_element()
    }

    fn render_header(&self, cx: &mut Context<Self>) -> AnyElement {
        let thread = self.thread.read(cx);
        let status = thread.status.clone();
        let status_label = match thread.turn_elapsed() {
            Some(elapsed) if status.is_busy() => {
                format!("{} · {}", status.label(), items::duration_label(elapsed))
            }
            _ => status.label().to_string(),
        };
        let title = thread.display_title();
        // The title bar's breadcrumb names the project; here, the agent and model.
        let mut subtitle = thread
            .agent_name
            .clone()
            .unwrap_or_else(|| thread.harness.name.clone());
        let swarm_info = thread.membership.as_ref().and_then(|membership| {
            let swarms = swarms::swarms(cx)?;
            let swarms = swarms.read(cx);
            let swarm = swarms.get(membership.swarm)?;
            let branch = swarm
                .agent(&membership.handle)
                .and_then(|agent| agent.branch.clone());
            Some((
                swarms.is_attached(thread.id),
                membership.role.label(),
                branch,
            ))
        });
        if let Some((_, role, branch)) = &swarm_info {
            subtitle = match branch {
                Some(branch) => format!("{role} · {branch} · {subtitle}"),
                None => format!("{role} · {subtitle}"),
            };
        }
        if let Some(model) = thread
            .transcript
            .config
            .iter()
            .find(|option| option.category == Some(ConfigCategory::Model))
        {
            subtitle.push_str(" · ");
            subtitle.push_str(&model.current_label());
        }
        h_flex()
            .w_full()
            .h(px(48.))
            .flex_shrink_0()
            .px_4()
            .gap_3()
            .border_b_1()
            .border_color(palette::hairline())
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .truncate()
                            .text_sm()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(palette::text())
                            .child(title),
                    )
                    .child(
                        div()
                            .truncate()
                            .text_xs()
                            .text_color(palette::muted())
                            .child(subtitle),
                    ),
            )
            .when_some(swarm_info, |header, (attached, _, _)| {
                header.child(mcp_chip(attached))
            })
            .child(
                h_flex()
                    .gap_1p5()
                    .text_xs()
                    .text_color(palette::muted())
                    .when(status.is_busy(), |el| el.child(Spinner::new().small()))
                    .child(status_label),
            )
            .into_any_element()
    }

    /// Offers the agent's sign-in methods while it waits for one.
    fn render_sign_in(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let thread = self.thread.read(cx);
        let methods = thread.auth_methods();
        if methods.is_empty() {
            return None;
        }
        let harness = thread.harness.name.clone();
        let hint = thread.harness.login_hint.clone();
        let buttons: Vec<AnyElement> = methods
            .iter()
            .filter(|method| !method.in_terminal)
            .enumerate()
            .map(|(index, method)| {
                let method_id = method.id.clone();
                let button = Button::new(SharedString::from(format!("sign-in-{}", method.id)))
                    .label(method.name.clone())
                    .when_some(method.description.clone(), |button, description| {
                        button.tooltip(description)
                    });
                let button = if index == 0 {
                    button.primary()
                } else {
                    button.outline()
                };
                button
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        let method_id = method_id.clone();
                        this.thread
                            .update(cx, |thread, cx| thread.authenticate(method_id, cx));
                    }))
                    .into_any_element()
            })
            .collect();
        Some(
            v_flex()
                .w_full()
                .gap_2()
                .px_3()
                .py_2p5()
                .rounded_lg()
                .border_1()
                .border_color(palette::attention().opacity(0.5))
                .bg(palette::attention().opacity(0.06))
                .child(
                    h_flex()
                        .gap_2()
                        .text_sm()
                        .text_color(palette::text())
                        .child(icon(IconName::CircleUser).text_color(palette::attention()))
                        .child(format!("{harness} needs you to sign in.")),
                )
                .when_some(hint, |card, hint| {
                    card.child(div().text_xs().text_color(palette::muted()).child(hint))
                })
                .child(h_flex().gap_2().flex_wrap().children(buttons))
                .into_any_element(),
        )
    }

    fn render_plan(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let plan = &self.thread.read(cx).transcript.plan;
        if plan.is_empty() {
            return None;
        }
        let done = plan
            .iter()
            .filter(|entry| entry.status == PlanStatus::Completed)
            .count();
        Some(
            v_flex()
                .w_full()
                .gap_1()
                .px_3()
                .py_2()
                .rounded_lg()
                .border_1()
                .border_color(palette::hairline())
                .bg(palette::panel())
                .text_xs()
                .child(
                    h_flex()
                        .gap_2()
                        .text_color(palette::muted())
                        .child(icon(IconName::ListChecks))
                        .child(format!("Plan · {done}/{}", plan.len())),
                )
                .children(plan.iter().map(|entry| {
                    let (marker, color) = match entry.status {
                        PlanStatus::Completed => ("✓", palette::success()),
                        PlanStatus::InProgress => ("•", palette::running()),
                        PlanStatus::Pending => ("○", palette::subtle()),
                    };
                    h_flex()
                        .gap_2()
                        .child(div().w(px(12.)).text_color(color).child(marker))
                        .child(
                            div()
                                .text_color(if entry.status == PlanStatus::Completed {
                                    palette::subtle()
                                } else {
                                    palette::text()
                                })
                                .child(entry.content.clone()),
                        )
                }))
                .into_any_element(),
        )
    }

    fn render_composer(&self, cx: &mut Context<Self>) -> AnyElement {
        let thread = self.thread.read(cx);
        let busy = thread.status.is_busy();
        let draft = thread.status == ThreadStatus::Draft;
        let queued = thread.queued_count();
        let context = thread.transcript.usage.clone();
        let pickers = self.render_pickers(draft, cx);

        v_flex()
            .w_full()
            .rounded_xl()
            .border_1()
            .border_color(palette::hairline())
            .bg(palette::panel_raised())
            .child(
                div()
                    .px_3()
                    .pt_2p5()
                    .text_sm()
                    .child(Textarea::new(&self.composer).appearance(false)),
            )
            .child(
                h_flex()
                    .w_full()
                    .px_2()
                    .py_1p5()
                    .gap_1()
                    .children(pickers)
                    .child(div().flex_1())
                    .children(context.and_then(|usage| render_context_meter(&usage)))
                    .when(queued > 0, |el| {
                        el.child(
                            div()
                                .text_xs()
                                .text_color(palette::muted())
                                .child(format!("{queued} queued")),
                        )
                    })
                    .child(if busy {
                        Button::new("stop")
                            .icon(Icon::new(IconName::Square))
                            .tooltip("Stop (⌘.)")
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.stop(cx)))
                    } else {
                        Button::new("send")
                            .icon(Icon::new(IconName::ArrowUp))
                            .primary()
                            .tooltip("Send (Enter)")
                            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                this.submit(window, cx)
                            }))
                    }),
            )
            .into_any_element()
    }

    fn render_pickers(&self, draft: bool, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let thread = self.thread.read(cx);
        let mut pickers = Vec::new();

        // Harness: changeable until the first prompt starts the agent.
        let harness_label = thread.harness.name.clone();
        if draft {
            let entity = self.thread.clone();
            let harnesses: Vec<_> = AppState::global(cx)
                .harnesses()
                .iter()
                .map(|harness| {
                    let label = match AppState::global(cx).availability(&harness.id) {
                        None | Some(Availability::Ready) => harness.name.clone(),
                        Some(Availability::Installable { .. }) => {
                            format!("{} (downloads on first use)", harness.name)
                        }
                        Some(Availability::Missing { .. }) => {
                            format!("{} (not installed)", harness.name)
                        }
                    };
                    (harness.clone(), label)
                })
                .collect();
            let current = thread.harness.id.clone();
            pickers.push(
                Button::new("harness-picker")
                    .label(harness_label)
                    .icon(Icon::new(IconName::Bot))
                    .ghost()
                    .small()
                    .dropdown_caret(true)
                    .dropdown_menu(move |mut menu, _, _| {
                        for (harness, label) in &harnesses {
                            let entity = entity.clone();
                            let chosen = harness.clone();
                            let label = label.clone();
                            menu = menu.item(
                                PopupMenuItem::new(label)
                                    .checked(harness.id == current)
                                    .on_click(move |_, _, cx| {
                                        let chosen = chosen.clone();
                                        entity.update(cx, |thread, cx| {
                                            thread.set_harness(chosen, cx)
                                        });
                                    }),
                            );
                        }
                        menu
                    })
                    .into_any_element(),
            );
        } else {
            pickers.push(
                Button::new("harness-label")
                    .label(harness_label)
                    .icon(Icon::new(IconName::Bot))
                    .ghost()
                    .small()
                    .disabled(true)
                    .into_any_element(),
            );
        }

        // Model, mode and reasoning options the agent advertises.
        let mut options: Vec<&ConfigOption> = thread.transcript.config.iter().collect();
        options.sort_by_key(|option| match option.category {
            Some(ConfigCategory::Model) => 0,
            Some(ConfigCategory::ThoughtLevel) => 1,
            Some(ConfigCategory::Mode) => 2,
            _ => 3,
        });
        for option in options {
            let ConfigKind::Select { current, choices } = &option.kind else {
                continue;
            };
            let entity = self.thread.clone();
            let option_id = option.id.clone();
            let current = current.clone();
            let choices = choices.clone();
            // The model speaks for itself; other options need their name.
            let label = match option.category {
                Some(ConfigCategory::Model) => option.current_label(),
                _ => format!("{}: {}", option.name, option.current_label()),
            };
            pickers.push(
                Button::new(SharedString::from(format!("config-{}", option.id)))
                    .label(label)
                    .tooltip(option.name.clone())
                    .ghost()
                    .small()
                    .dropdown_caret(true)
                    .dropdown_menu(move |mut menu, _, _| {
                        let mut last_group: Option<String> = None;
                        for choice in &choices {
                            if choice.group != last_group {
                                if let Some(group) = &choice.group {
                                    menu = menu.label(group.clone());
                                }
                                last_group = choice.group.clone();
                            }
                            let entity = entity.clone();
                            let option_id = option_id.clone();
                            let value = choice.value.clone();
                            menu = menu.item(
                                PopupMenuItem::new(choice.name.clone())
                                    .checked(choice.value == current)
                                    .on_click(move |_, _, cx| {
                                        let (option_id, value) = (option_id.clone(), value.clone());
                                        entity.update(cx, |thread, cx| {
                                            thread.set_config(option_id, value, cx)
                                        });
                                    }),
                            );
                        }
                        menu.max_h(px(420.)).scrollable(true)
                    })
                    .into_any_element(),
            );
        }
        pickers
    }

    fn render_empty(&self, cx: &mut Context<Self>) -> AnyElement {
        let thread = self.thread.read(cx);
        v_flex()
            .flex_1()
            .items_center()
            .justify_center()
            .gap_2()
            .child(
                Icon::new(IconName::Sparkles)
                    .size(px(28.))
                    .text_color(palette::subtle()),
            )
            .child(
                div()
                    .text_lg()
                    .text_color(palette::text())
                    .child(format!("What should {} do?", thread.harness.name)),
            )
            .child(
                div()
                    .text_sm()
                    .text_color(palette::muted())
                    .child(format!("Working in {}", thread.root.display())),
            )
            .into_any_element()
    }
}

impl Render for ThreadView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let empty = self.thread.read(cx).transcript.is_empty();
        let header = self.render_header(cx);
        let plan = self.render_plan(cx);
        let sign_in = self.render_sign_in(cx);
        let composer = self.render_composer(cx);
        let background = cx.theme().colors.background;
        let _ = window;

        v_flex()
            .size_full()
            .bg(background)
            .child(header)
            .child(if empty {
                self.render_empty(cx)
            } else {
                div()
                    .flex_1()
                    .min_h_0()
                    .child(
                        MessageScroller::new(
                            "transcript",
                            self.scroller.clone(),
                            cx.processor(|this, index: usize, window, cx| {
                                this.render_item(index, window, cx)
                            }),
                        )
                        .size_full(),
                    )
                    .into_any_element()
            })
            .child(
                h_flex()
                    .w_full()
                    .justify_center()
                    .px_6()
                    .pb_4()
                    .pt_2()
                    .child(
                        v_flex()
                            .w_full()
                            .max_w(px(780.))
                            .gap_2()
                            .children(plan)
                            .children(sign_in)
                            .child(composer),
                    ),
            )
    }
}

fn render_turn_end(
    stop_reason: StopReason,
    error: Option<String>,
    duration_ms: Option<u64>,
    usage: Option<helm_core::TurnUsage>,
) -> AnyElement {
    let color = match stop_reason {
        StopReason::EndTurn => palette::subtle(),
        StopReason::Cancelled => palette::subtle(),
        StopReason::Error | StopReason::Refusal => palette::danger(),
        _ => palette::attention(),
    };
    let mut label = stop_reason.label().to_string();
    if let Some(error) = error {
        label.push_str(": ");
        label.push_str(&error);
    }
    let mut details = Vec::new();
    if let Some(ms) = duration_ms {
        details.push(items::duration_label(std::time::Duration::from_millis(ms)));
    }
    if let Some(usage) = usage {
        details.push(items::usage_label(&usage));
    }
    h_flex()
        .w_full()
        .gap_2()
        .py_1()
        .text_xs()
        .text_color(color)
        .child(div().h(px(1.)).w(px(16.)).bg(palette::hairline()))
        .child(label)
        .when(!details.is_empty(), |row| {
            row.child(
                div()
                    .text_color(palette::subtle())
                    .child(format!("· {}", details.join(" · "))),
            )
        })
        .into_any_element()
}

/// How full the agent's context window is, when the agent reports it.
fn render_context_meter(usage: &helm_core::Usage) -> Option<AnyElement> {
    if usage.context_size == 0 {
        return None;
    }
    let fraction = (usage.used_tokens as f32 / usage.context_size as f32).clamp(0.0, 1.0);
    let color = if fraction >= 0.9 {
        palette::danger()
    } else if fraction >= 0.75 {
        palette::attention()
    } else {
        palette::running()
    };
    Some(
        h_flex()
            .gap_1p5()
            .mr_1()
            .text_xs()
            .text_color(palette::muted())
            .child(
                div()
                    .w(px(36.))
                    .h(px(4.))
                    .rounded_full()
                    .bg(palette::hairline())
                    .child(
                        div()
                            .h_full()
                            .w(px(36. * fraction))
                            .rounded_full()
                            .bg(color),
                    ),
            )
            .child(format!("{}% of context", (fraction * 100.0).round() as u32))
            .into_any_element(),
    )
}

/// The Markdown text an item renders through a cached `TextViewState`.
fn item_markdown(item: Option<&Item>) -> Option<&str> {
    match item? {
        Item::Agent { text, .. } | Item::Thought { text, .. } => Some(text),
        _ => None,
    }
}

fn truncate(text: &str, max: usize) -> String {
    if text.len() <= max {
        return text.to_string();
    }
    let mut end = max;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", &text[..end])
}

/// A turn the Mailroom started: the messages it delivered, as a card.
fn render_incoming(messages: Vec<helm_core::swarm::IncomingMessage>) -> AnyElement {
    use helm_core::swarm::{HELM, HUMAN, MessageKind};
    let rows = messages.into_iter().map(|message| {
        let from = match message.from.as_str() {
            HUMAN => "You".to_string(),
            HELM => "Helm".to_string(),
            handle => format!("@{handle}"),
        };
        let note = message.kind != MessageKind::Message;
        v_flex()
            .gap_0p5()
            .child(
                h_flex()
                    .gap_1p5()
                    .text_xs()
                    .child(
                        div()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(if note {
                                palette::muted()
                            } else {
                                palette::text()
                            })
                            .child(from),
                    )
                    .when(note, |row| {
                        row.child(
                            div()
                                .px_1p5()
                                .rounded_md()
                                .bg(palette::base())
                                .text_color(palette::subtle())
                                .child(message.kind.key()),
                        )
                    }),
            )
            .child(
                div()
                    .text_sm()
                    .text_color(palette::text())
                    .child(message.body),
            )
    });
    v_flex()
        .w_full()
        .mt_2()
        .gap_2()
        .px_3()
        .py_2p5()
        .rounded_lg()
        .border_1()
        .border_color(palette::accent().opacity(0.3))
        .bg(palette::accent().opacity(0.05))
        .child(
            h_flex()
                .gap_2()
                .text_xs()
                .text_color(palette::accent())
                .child(icon(IconName::MessagesSquare))
                .child("Incoming messages"),
        )
        .children(rows)
        .into_any_element()
}

/// A prompt Helm sent on its own, such as a swarm's kickoff.
fn render_from_helm(text: String) -> AnyElement {
    v_flex()
        .w_full()
        .mt_2()
        .gap_1()
        .px_3()
        .py_2()
        .rounded_lg()
        .border_1()
        .border_color(palette::hairline())
        .bg(palette::panel())
        .child(
            h_flex()
                .gap_2()
                .text_xs()
                .text_color(palette::muted())
                .child(icon(IconName::UsersRound).text_color(palette::accent()))
                .child("From Helm"),
        )
        .child(div().text_sm().text_color(palette::muted()).child(text))
        .into_any_element()
}

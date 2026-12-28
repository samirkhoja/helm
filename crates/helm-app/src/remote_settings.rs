//! The Remote access tab of the settings page: turning it on, pairing a
//! phone, who is paired, how phones reach this computer, and what they did.

use std::time::Duration;

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::{Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::*;
use helm_remote::net::Relay;
use helm_store::{RemoteAuditRecord, RemoteDeviceRecord, now_ms};

use crate::app_state::AppState;
use crate::harness_settings::section;
use crate::items::{icon, relative_time};
use crate::remote::{Access, Pairing, Qr, Remote, remote};
use crate::theme::palette;

/// How many of the latest things phones did are listed.
const RECENT: usize = 10;
/// The side of a QR code's square.
const QR_SQUARE: f32 = 4.;

pub struct RemoteSettings {
    remote: Option<Entity<Remote>>,
    /// The address of the human's own relay.
    relay: Entity<InputState>,
    /// The human is choosing their own relay.
    own_relay: bool,
    relay_error: Option<String>,
    recent: Vec<RemoteAuditRecord>,
    _subscriptions: Vec<Subscription>,
}

impl RemoteSettings {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let remote = remote(cx);
        let address = match remote.as_ref().map(|remote| &remote.read(cx).relay) {
            Some(Relay::Own(url)) => url.clone(),
            _ => String::new(),
        };
        let own_relay = !address.is_empty();
        let relay = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("https://relay.example.com")
                .default_value(address)
        });
        let mut subscriptions = vec![
            cx.subscribe(&relay, |this, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    this.use_own_relay(cx);
                }
            }),
            // A code is only good while it's on screen.
            cx.on_release(|this, cx| {
                if let Some(remote) = &this.remote {
                    remote.update(cx, |remote, cx| remote.stop_pairing(cx));
                }
            }),
        ];
        if let Some(remote) = &remote {
            subscriptions.push(cx.observe(remote, |this, _, cx| {
                this.load_recent(cx);
                cx.notify();
            }));
        }
        let mut settings = Self {
            remote,
            relay,
            own_relay,
            relay_error: None,
            recent: Vec::new(),
            _subscriptions: subscriptions,
        };
        settings.load_recent(cx);
        settings
    }

    fn load_recent(&mut self, cx: &mut Context<Self>) {
        let Some(store) = AppState::global(cx).store().cloned() else {
            return;
        };
        let load = cx
            .background_executor()
            .spawn(async move { store.load_remote_audit(RECENT) });
        cx.spawn(async move |this, cx| {
            if let Ok(recent) = load.await {
                let _ = this.update(cx, |this, cx| {
                    this.recent = recent;
                    cx.notify();
                });
            }
        })
        .detach();
    }

    fn set_relay(&mut self, relay: Relay, cx: &mut Context<Self>) {
        let Some(remote) = &self.remote else { return };
        self.relay_error = remote
            .update(cx, |remote, cx| remote.set_relay(relay, cx))
            .err();
        cx.notify();
    }

    fn use_own_relay(&mut self, cx: &mut Context<Self>) {
        let url = self.relay.read(cx).value().trim().to_string();
        self.set_relay(Relay::Own(url), cx);
    }

    fn confirm_remove(
        &mut self,
        device: &RemoteDeviceRecord,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let answer = window.prompt(
            PromptLevel::Warning,
            &format!("Remove “{}”?", device.name),
            Some("It's disconnected now and can't connect again until you pair it again."),
            &["Remove", "Cancel"],
            cx,
        );
        let id = device.id.clone();
        cx.spawn_in(window, async move |this, cx| {
            if answer.await == Ok(0) {
                let _ = this.update(cx, |this, cx| {
                    if let Some(remote) = &this.remote {
                        remote.update(cx, |remote, cx| remote.remove_device(&id, cx));
                    }
                });
            }
        })
        .detach();
    }

    fn render_access(&self, access: &Access, cx: &mut Context<Self>) -> AnyElement {
        let on = *access != Access::Off;
        let (status, color): (SharedString, Hsla) = match access {
            Access::Off => (
                "While it's off, nothing listens and no phone can connect.".into(),
                palette::subtle(),
            ),
            Access::Starting => ("Starting…".into(), palette::running()),
            Access::On => (
                "On. Closing the window keeps Helm running; quitting stops it.".into(),
                palette::success(),
            ),
            Access::Failed(error) => (
                format!("It didn't start: {error}").into(),
                palette::attention(),
            ),
        };
        v_flex()
            .gap_2()
            .child(
                Checkbox::new("remote-access")
                    .text_sm()
                    .label("Let my paired phones use Helm on this computer")
                    .checked(on)
                    .on_click(cx.listener(|this, checked: &bool, _, cx| {
                        if let Some(remote) = &this.remote {
                            remote.update(cx, |remote, cx| remote.set_on(*checked, cx));
                        }
                    })),
            )
            .child(
                v_flex()
                    .pl_6()
                    .gap_1()
                    .text_xs()
                    .child(div().text_color(color).child(status))
                    .child(div().text_color(palette::subtle()).child(
                        "From your phone you can follow and answer threads, approve what agents \
                         ask for, start threads and swarms, and review, commit and push changes. \
                         The agents, your code and your keys stay on this computer. Everything \
                         sent is encrypted between the two, against future quantum computers \
                         too, and approving something takes Face ID.",
                    )),
            )
            .into_any_element()
    }

    fn render_pairing(&self, pairing: &Pairing, cx: &mut Context<Self>) -> AnyElement {
        let card = v_flex()
            .gap_3()
            .p_4()
            .rounded_lg()
            .border_1()
            .border_color(palette::hairline())
            .bg(palette::panel());
        let text = |text: SharedString| div().text_sm().text_color(palette::text()).child(text);
        let small = |text: SharedString| div().text_xs().text_color(palette::subtle()).child(text);
        let show_code = |label: &'static str, cx: &mut Context<Self>| {
            Button::new("pair-phone")
                .label(label)
                .primary()
                .small()
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                    if let Some(remote) = &this.remote {
                        remote.update(cx, |remote, cx| remote.start_pairing(cx));
                    }
                }))
        };
        match pairing {
            Pairing::Idle => h_flex()
                .gap_3()
                .child(show_code("Pair an iPhone…", cx))
                .into_any_element(),
            Pairing::Ended(note) => h_flex()
                .gap_3()
                .child(show_code("Pair an iPhone…", cx))
                .child(small(note.clone()))
                .into_any_element(),
            Pairing::Code { text: code, qr } => {
                let copied = code.clone();
                card.child(
                    h_flex()
                        .items_start()
                        .gap_5()
                        .children(qr.clone().map(qr_code))
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .gap_3()
                                .child(text("Scan this in Helm on your iPhone".into()))
                                .child(small(
                                    "The code works once, for five minutes. Whoever scans it can \
                                     ask to pair, so don't share it. You'll confirm the phone \
                                     here."
                                        .into(),
                                ))
                                .child(
                                    h_flex()
                                        .gap_2()
                                        .child(
                                            Button::new("copy-code")
                                                .label("Copy code")
                                                .small()
                                                .on_click(move |_, _, cx| {
                                                    cx.write_to_clipboard(
                                                        ClipboardItem::new_string(
                                                            copied.to_string(),
                                                        ),
                                                    )
                                                }),
                                        )
                                        .child(self.stop_pairing_button("Cancel", cx)),
                                ),
                        ),
                )
                .into_any_element()
            }
            Pairing::Asking { name, digits, .. } => card
                .border_color(palette::attention().opacity(0.5))
                .child(text(format!("Pair “{name}”?").into()))
                .child(small(
                    "Only if the phone in your hand shows this number too:".into(),
                ))
                .child(
                    div()
                        .text_2xl()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(palette::text())
                        .child(digits.clone()),
                )
                .child(
                    h_flex()
                        .gap_2()
                        .child(
                            Button::new("pair-yes")
                                .label("They match: pair")
                                .primary()
                                .small()
                                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                    this.answer_pairing(true, cx)
                                })),
                        )
                        .child(Button::new("pair-no").label("Don't pair").small().on_click(
                            cx.listener(|this, _: &ClickEvent, _, cx| {
                                this.answer_pairing(false, cx)
                            }),
                        )),
                )
                .into_any_element(),
        }
    }

    fn answer_pairing(&mut self, yes: bool, cx: &mut Context<Self>) {
        if let Some(remote) = &self.remote {
            remote.update(cx, |remote, cx| remote.answer_pairing(yes, cx));
        }
    }

    fn stop_pairing_button(&self, label: &'static str, cx: &mut Context<Self>) -> Button {
        Button::new("stop-pairing")
            .label(label)
            .ghost()
            .small()
            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                if let Some(remote) = &this.remote {
                    remote.update(cx, |remote, cx| remote.stop_pairing(cx));
                }
            }))
    }

    fn render_device(
        &self,
        device: &RemoteDeviceRecord,
        connection: Option<Option<bool>>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let (status, color) = match connection {
            Some(Some(true)) => ("Connected through a relay".to_string(), palette::success()),
            Some(Some(false)) => ("Connected directly".to_string(), palette::success()),
            Some(None) => ("Connected".to_string(), palette::success()),
            None => (
                match device.last_seen {
                    Some(at) => format!("Last connected {}", ago(at)),
                    None => "Hasn't connected yet".into(),
                },
                palette::subtle(),
            ),
        };
        let removed = device.clone();
        h_flex()
            .gap_2()
            .px_3()
            .py_2()
            .rounded_lg()
            .border_1()
            .border_color(palette::hairline())
            .bg(palette::panel())
            .child(icon(IconName::Smartphone).text_color(palette::muted()))
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(palette::text())
                            .truncate()
                            .child(device.name.clone()),
                    )
                    .child(
                        h_flex()
                            .gap_1p5()
                            .text_xs()
                            .child(div().text_color(color).child(status))
                            .child(
                                div()
                                    .text_color(palette::subtle())
                                    .child(format!("· paired {}", ago(device.paired_at))),
                            ),
                    ),
            )
            .child(
                Button::new(SharedString::from(format!("remove-{}", device.id)))
                    .label("Remove…")
                    .ghost()
                    .small()
                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                        this.confirm_remove(&removed, window, cx)
                    })),
            )
            .into_any_element()
    }

    fn render_relay(&self, relay: &Relay, cx: &mut Context<Self>) -> AnyElement {
        let own = self.own_relay || matches!(relay, Relay::Own(_));
        let choice = |id: &'static str, label: &'static str, selected: bool| {
            div()
                .id(id)
                .px_3()
                .h(px(28.))
                .flex()
                .items_center()
                .rounded_md()
                .text_sm()
                .cursor_pointer()
                .when(selected, |choice| {
                    choice
                        .bg(palette::selected())
                        .text_color(palette::text())
                        .font_weight(FontWeight::MEDIUM)
                })
                .when(!selected, |choice| {
                    choice
                        .text_color(palette::muted())
                        .hover(|style| style.text_color(palette::text()))
                })
                .child(label)
        };
        let about = if own {
            "Traffic that can't go directly goes through your own iroh relay, and nothing is \
             published anywhere. Phones learn its address when they pair or connect."
        } else if *relay == Relay::Off {
            "Phones connect only on the same network as this computer, or over your own VPN. \
             Nothing is published anywhere."
        } else {
            "Phones connect directly when the networks allow it, and otherwise through public \
             relays run by n0, the makers of iroh. A relay passes on encrypted traffic: it sees \
             which addresses talk and how much, never what. To be found, this computer publishes \
             a random id and its relay to n0's lookup service while remote access is on."
        };
        v_flex()
            .gap_2()
            .child(section("How phones reach this computer"))
            .child(
                h_flex()
                    .gap_1()
                    .p(px(3.))
                    .rounded_lg()
                    .bg(palette::panel())
                    .child(
                        choice(
                            "relay-public",
                            "From anywhere",
                            !own && *relay == Relay::Public,
                        )
                        .on_click(cx.listener(
                            |this, _: &ClickEvent, _, cx| {
                                this.own_relay = false;
                                this.set_relay(Relay::Public, cx);
                            },
                        )),
                    )
                    .child(
                        choice("relay-own", "Through my own relay", own).on_click(cx.listener(
                            |this, _: &ClickEvent, _, cx| {
                                this.own_relay = true;
                                this.relay_error = None;
                                cx.notify();
                            },
                        )),
                    )
                    .child(
                        choice(
                            "relay-off",
                            "Same network only",
                            !own && *relay == Relay::Off,
                        )
                        .on_click(cx.listener(
                            |this, _: &ClickEvent, _, cx| {
                                this.own_relay = false;
                                this.set_relay(Relay::Off, cx);
                            },
                        )),
                    ),
            )
            .when(own, |list| {
                list.child(
                    h_flex()
                        .gap_2()
                        .child(div().flex_1().child(Input::new(&self.relay).small()))
                        .child(
                            Button::new("relay-use")
                                .label("Use this relay")
                                .small()
                                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                    this.use_own_relay(cx)
                                })),
                        ),
                )
            })
            .children(self.relay_error.clone().map(|error| {
                div()
                    .text_xs()
                    .text_color(palette::attention())
                    .child(error)
            }))
            .child(div().text_xs().text_color(palette::subtle()).child(about))
            .into_any_element()
    }

    fn render_recent(&self) -> Option<AnyElement> {
        if self.recent.is_empty() {
            return None;
        }
        let rows = self.recent.iter().map(|entry| {
            let done = entry.outcome == "done";
            h_flex()
                .gap_2()
                .text_xs()
                .child(
                    div()
                        .w(px(72.))
                        .flex_shrink_0()
                        .text_color(palette::subtle())
                        .child(ago(entry.at)),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_color(palette::text())
                        .child(entry.action.replace('\n', " ")),
                )
                .when(!done, |row| {
                    row.child(
                        div()
                            .max_w(px(260.))
                            .truncate()
                            .text_color(palette::attention())
                            .child(entry.outcome.replace('\n', " ")),
                    )
                })
                .when(entry.signed && done, |row| {
                    row.child(div().text_color(palette::success()).child("Face ID"))
                })
                .child(
                    div()
                        .max_w(px(140.))
                        .truncate()
                        .text_color(palette::subtle())
                        .child(entry.device_name.clone()),
                )
        });
        Some(
            v_flex()
                .gap_2()
                .child(section("Lately from your phones"))
                .child(v_flex().gap_1().children(rows))
                .into_any_element(),
        )
    }
}

/// "just now", or "5m ago".
fn ago(at: i64) -> String {
    let elapsed = Duration::from_millis(now_ms().saturating_sub(at).max(0) as u64);
    match relative_time(elapsed).as_str() {
        "now" => "just now".into(),
        time => format!("{time} ago"),
    }
}

/// The code, dark on white with the margin scanners need, whatever the theme.
fn qr_code(qr: Qr) -> AnyElement {
    let margin = 4. * QR_SQUARE;
    let side = qr.width as f32 * QR_SQUARE + 2. * margin;
    div()
        .flex_shrink_0()
        .rounded_lg()
        .bg(white())
        .child(
            canvas(
                |_, _, _| {},
                move |bounds, _, window, _| {
                    for (row, start, length) in &qr.runs {
                        let origin = bounds.origin
                            + point(
                                px(margin + *start as f32 * QR_SQUARE),
                                px(margin + *row as f32 * QR_SQUARE),
                            );
                        let run = size(px(*length as f32 * QR_SQUARE), px(QR_SQUARE));
                        window.paint_quad(fill(Bounds::new(origin, run), black()));
                    }
                },
            )
            .size(px(side)),
        )
        .into_any_element()
}

impl Render for RemoteSettings {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(remote) = self.remote.clone() else {
            return div();
        };
        let (access, relay, keep_awake) = {
            let remote = remote.read(cx);
            (
                remote.access.clone(),
                remote.relay.clone(),
                remote.keep_awake,
            )
        };
        let devices: Vec<(RemoteDeviceRecord, Option<Option<bool>>)> = {
            let remote = remote.read(cx);
            remote
                .devices
                .iter()
                .map(|device| (device.clone(), remote.connection(&device.id)))
                .collect()
        };
        let pairing = (access == Access::On).then(|| {
            // Taken out while it's drawn, since the buttons need `cx` too.
            let pairing = remote.update(cx, |remote, _| {
                std::mem::replace(&mut remote.pairing, Pairing::Idle)
            });
            let element = self.render_pairing(&pairing, cx);
            remote.update(cx, |remote, _| remote.pairing = pairing);
            element
        });
        let rows: Vec<AnyElement> = devices
            .iter()
            .map(|(device, connection)| self.render_device(device, *connection, cx))
            .collect();
        v_flex()
            .gap_5()
            .child(self.render_access(&access, cx))
            .when(!rows.is_empty() || pairing.is_some(), |page| {
                page.child(
                    v_flex()
                        .gap_2()
                        .child(section("Paired phones"))
                        .children(rows)
                        .children(pairing),
                )
            })
            .child(self.render_relay(&relay, cx))
            .child(
                v_flex()
                    .gap_2()
                    .child(section("Sleep"))
                    .child(
                        Checkbox::new("remote-keep-awake")
                            .text_sm()
                            .label("Keep this computer awake while remote access is on")
                            .checked(keep_awake)
                            .on_click(cx.listener(|this, checked: &bool, _, cx| {
                                if let Some(remote) = &this.remote {
                                    remote.update(cx, |remote, cx| {
                                        remote.set_keep_awake(*checked, cx)
                                    });
                                }
                            })),
                    )
                    .child(div().pl_6().text_xs().text_color(palette::subtle()).child(
                        "A sleeping computer can't be reached. Its display still turns off, and \
                         closing a laptop's lid still puts it to sleep.",
                    )),
            )
            .children(self.render_recent())
    }
}

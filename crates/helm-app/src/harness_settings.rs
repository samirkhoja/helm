//! The settings page: the harnesses Helm offers, their status, the ACP
//! registry to add more from, and custom agents in `harnesses.json`. Its
//! Remote access tab is in remote_settings.rs.

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::{Disableable as _, Icon, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::*;
use helm_acp::SignOut;
use helm_harness::{
    Availability, Harness, HarnessSource, RegistryEntry, overrides_path, prepare_overrides_file,
};

use crate::app_state::{self, AppState, data_dir};
use crate::items::{self, icon};
use crate::login_terminal::LoginRequest;
use crate::remote_settings::RemoteSettings;
use crate::theme::palette;

pub enum SettingsEvent {
    Close,
    /// Open the sign-in terminal.
    Login(LoginRequest),
    /// A key was saved for this harness; threads waiting on it can retry.
    KeySaved(String),
    /// The user signed out of this harness; its idle agents should stop.
    SignedOut(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SettingsTab {
    Yours,
    Registry,
    Remote,
}

pub struct HarnessSettings {
    pub tab: SettingsTab,
    remote: Entity<RemoteSettings>,
    search: Entity<InputState>,
    query: String,
    /// The harness whose API key is being entered, and the field.
    key_for: Option<String>,
    key_input: Entity<InputState>,
    /// A problem to show on one harness's card.
    problem: Option<(String, String)>,
    /// What happened, to show on one harness's card.
    notice: Option<(String, String)>,
    /// The harness being signed out of.
    signing_out: Option<String>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<SettingsEvent> for HarnessSettings {}

impl HarnessSettings {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("Search the registry…"));
        app_state::look_up_clis(cx);
        let subscriptions = vec![
            cx.observe_global::<AppState>(|_, cx| cx.notify()),
            cx.subscribe(&search, |this, search, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    this.query = search.read(cx).value().to_string();
                    cx.notify();
                }
            }),
        ];
        Self {
            tab: SettingsTab::Yours,
            remote: cx.new(|cx| RemoteSettings::new(window, cx)),
            search,
            query: String::new(),
            key_for: None,
            key_input: items::api_key_input(window, cx),
            problem: None,
            notice: None,
            signing_out: None,
            _subscriptions: subscriptions,
        }
    }

    /// Shows the registry tab filtered by `query` (development builds only).
    #[cfg(feature = "dev-tools")]
    pub fn dev_search(&mut self, query: String, window: &mut Window, cx: &mut Context<Self>) {
        self.tab = SettingsTab::Registry;
        self.search
            .update(cx, |search, cx| search.set_value(query.clone(), window, cx));
        self.query = query;
        cx.notify();
    }

    fn render_tabs(&self, registry_total: usize, cx: &mut Context<Self>) -> AnyElement {
        let tab = |label: String, which: SettingsTab, cx: &mut Context<Self>| {
            let selected = self.tab == which;
            div()
                .id(SharedString::from(format!("settings-tab-{which:?}")))
                .px_3()
                .h(px(28.))
                .flex()
                .items_center()
                .rounded_md()
                .text_sm()
                .cursor_pointer()
                .when(selected, |tab| {
                    tab.bg(palette::selected())
                        .text_color(palette::text())
                        .font_weight(FontWeight::MEDIUM)
                })
                .when(!selected, |tab| {
                    tab.text_color(palette::muted())
                        .hover(|style| style.text_color(palette::text()))
                })
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    this.tab = which;
                    cx.notify();
                }))
                .child(label)
        };
        h_flex()
            .gap_1()
            .p(px(3.))
            .rounded_lg()
            .bg(palette::panel())
            .child(tab("Your agents".into(), SettingsTab::Yours, cx))
            .child(tab(
                format!("Add from the registry · {registry_total}"),
                SettingsTab::Registry,
                cx,
            ))
            .child(tab("Remote access".into(), SettingsTab::Remote, cx))
            .into_any_element()
    }

    fn render_listed(&self, harness: &Harness, cx: &mut Context<Self>) -> AnyElement {
        let state = AppState::global(cx);
        let id = harness.id.clone();
        let is_default = state.is_default(&id);
        let installing = state.is_installing(&id);
        let install_error = state.install_errors.get(&id).cloned();
        // Worked out when the environment or the agents change, not here:
        // drawing (every scroll) mustn't touch the disk.
        let status = state.status(&id);
        let availability = status.map(|status| status.availability.clone());
        let runs = status.and_then(|status| status.runs.clone());
        let agent = state.cli(&id).filter(|cli| cli.version.is_some());
        let agent = agent.map(|cli| match cli.own {
            Some(_) => format!("your {cli}"),
            None => cli.to_string(),
        });
        let older = status
            .map(|status| status.older_versions.clone())
            .unwrap_or_default();

        let (status, color) = match (&availability, installing) {
            (_, true) => ("Installing…".to_string(), palette::running()),
            (None, _) => ("Checking…".to_string(), palette::subtle()),
            (Some(Availability::Ready), _) => (
                match (&runs, &agent) {
                    (Some(runs), Some(agent)) => format!("Ready · {agent} · runs {runs}"),
                    (Some(runs), None) => format!("Ready · runs {runs}"),
                    (None, _) => "Ready".to_string(),
                },
                palette::success(),
            ),
            (Some(Availability::Installable { version }), _) if !older.is_empty() => (
                format!(
                    "Update to {version} available (installed {})",
                    older.join(", ")
                ),
                palette::attention(),
            ),
            (Some(Availability::Installable { version }), _) => (
                format!("Helm downloads {version} on first use"),
                palette::muted(),
            ),
            (Some(Availability::Missing { what, .. }), _) => {
                (format!("Needs {what}"), palette::attention())
            }
        };
        let hint = match &availability {
            Some(Availability::Missing { hint, .. }) => Some(hint.clone()),
            _ => None,
        };
        let can_install =
            matches!(availability, Some(Availability::Installable { .. })) && !installing;

        v_flex()
            .id(SharedString::from(format!("listed-{id}")))
            .gap_0p5()
            .px_3()
            .py_2()
            .rounded_lg()
            .border_1()
            .border_color(if is_default {
                palette::accent().opacity(0.45)
            } else {
                palette::hairline()
            })
            .bg(palette::panel())
            .child(
                h_flex()
                    .gap_2()
                    .child(icon(IconName::Bot).text_color(palette::muted()))
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(palette::text())
                            .child(harness.name.clone()),
                    )
                    .child(source_chip(&harness.source))
                    .when(is_default, |row| {
                        row.child(chip("Default", palette::accent()))
                    })
                    .child(div().flex_1())
                    .when(can_install, |row| {
                        let id = id.clone();
                        row.child(
                            Button::new(SharedString::from(format!("install-{id}")))
                                .label(if older.is_empty() {
                                    "Install"
                                } else {
                                    "Update"
                                })
                                .icon(Icon::new(IconName::Download))
                                .outline()
                                .small()
                                .on_click(move |_, _, cx| app_state::install(&id, cx)),
                        )
                    })
                    .when(!is_default, |row| {
                        let id = id.clone();
                        row.child(
                            Button::new(SharedString::from(format!("default-{id}")))
                                .label("Make default")
                                .ghost()
                                .small()
                                .on_click(move |_, _, cx| {
                                    cx.global_mut::<AppState>().set_default(&id);
                                    cx.refresh_windows();
                                }),
                        )
                    })
                    .child({
                        let id = id.clone();
                        Button::new(SharedString::from(format!("remove-{id}")))
                            .icon(Icon::new(IconName::EyeOff))
                            .ghost()
                            .small()
                            .tooltip("Remove from the pickers (threads that use it keep working)")
                            .on_click(move |_, _, cx| {
                                cx.global_mut::<AppState>().remove(&id);
                                cx.refresh_windows();
                            })
                    }),
            )
            .child(div().pl(px(24.)).text_xs().text_color(color).child(status))
            .when_some(hint.or(install_error), |card, hint| {
                card.child(
                    div()
                        .pl(px(24.))
                        .text_xs()
                        .text_color(palette::subtle())
                        .child(hint),
                )
            })
            .children(self.render_sign_in_row(harness, cx))
            .into_any_element()
    }

    /// Signing in to a harness from here: its login command in Helm's
    /// terminal, and its API key in the Keychain; and signing out, for an
    /// agent that can.
    fn render_sign_in_row(&self, harness: &Harness, cx: &mut Context<Self>) -> Option<AnyElement> {
        let id = harness.id.clone();
        let variable = harness.api_key_env.clone();
        let login = AppState::global(cx).login_command(harness);
        let can_sign_out = AppState::global(cx).can_sign_out(&id);
        let on_this = |message: &Option<(String, String)>| {
            message
                .as_ref()
                .filter(|(harness, _)| *harness == id)
                .map(|(_, text)| text.clone())
        };
        let (problem, notice) = (on_this(&self.problem), on_this(&self.notice));
        if login.is_none()
            && variable.is_none()
            && !can_sign_out
            && problem.is_none()
            && notice.is_none()
        {
            return None;
        }
        let saved = variable.as_ref().is_some_and(|variable| {
            AppState::global(cx)
                .api_key_variables(&id)
                .contains(variable)
        });
        let editing = self.key_for.as_deref() == Some(id.as_str());
        let mut row = h_flex().pl(px(24.)).pt_1().gap_1p5().flex_wrap();
        if login.is_some() {
            let harness = harness.clone();
            row = row.child(
                Button::new(SharedString::from(format!("login-{id}")))
                    .label("Sign in")
                    .icon(Icon::new(IconName::Terminal))
                    .ghost()
                    .xsmall()
                    .tooltip("Run its sign-in here, in Helm")
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        let env = AppState::global(cx).env_or_inherited();
                        match LoginRequest::command(&harness, &env) {
                            Ok(request) => cx.emit(SettingsEvent::Login(request)),
                            Err(error) => this.problem = Some((harness.id.clone(), error)),
                        }
                        cx.notify();
                    })),
            );
        }
        if let Some(variable) = variable.clone() {
            if saved {
                let (id, remove) = (id.clone(), variable.clone());
                row = row
                    .child(
                        div()
                            .text_xs()
                            .text_color(palette::success())
                            .child(format!("{variable} saved in your Keychain")),
                    )
                    .child(
                        Button::new(SharedString::from(format!("key-remove-{id}")))
                            .label("Remove")
                            .ghost()
                            .xsmall()
                            .on_click(move |_, _, cx| {
                                app_state::forget_api_key(&id, &remove, cx);
                                cx.refresh_windows();
                            }),
                    );
            } else if !editing {
                let id = id.clone();
                row = row.child(
                    Button::new(SharedString::from(format!("key-add-{id}")))
                        .label("Add API key")
                        .ghost()
                        .xsmall()
                        .tooltip(format!(
                            "Kept in your Keychain, given to the agent as {variable}"
                        ))
                        .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                            this.key_for = Some(id.clone());
                            this.key_input
                                .update(cx, |input, cx| input.focus(window, cx));
                            cx.notify();
                        })),
                );
            }
        }
        if can_sign_out {
            let harness = harness.clone();
            let busy = self.signing_out.as_deref() == Some(id.as_str());
            row = row.child(
                Button::new(SharedString::from(format!("sign-out-{id}")))
                    .label(if busy { "Signing out…" } else { "Sign out" })
                    .ghost()
                    .xsmall()
                    .loading(busy)
                    .disabled(self.signing_out.is_some())
                    .tooltip("Forget your sign-in; the agent asks you to sign in next time")
                    .on_click(
                        cx.listener(move |this, _: &ClickEvent, _, cx| this.sign_out(&harness, cx)),
                    ),
            );
        }
        let editor = (editing && !saved).then(|| {
            let variable = variable.clone().unwrap_or_default();
            let id = id.clone();
            let cancel_id = SharedString::from(format!("key-cancel-{id}"));
            h_flex()
                .pl(px(24.))
                .pt_1p5()
                .gap_2()
                .child(items::framed_field(&self.key_input))
                .child(
                    Button::new(SharedString::from(format!("key-save-{id}")))
                        .label(format!("Save as {variable}"))
                        .primary()
                        .small()
                        .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                            let key = this.key_input.read(cx).value().trim().to_string();
                            if key.is_empty() {
                                return;
                            }
                            this.key_input
                                .update(cx, |input, cx| input.set_value("", window, cx));
                            this.key_for = None;
                            this.save_key(id.clone(), variable.clone(), key, cx);
                        })),
                )
                .child(
                    Button::new(cancel_id)
                        .label("Cancel")
                        .ghost()
                        .small()
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                            this.key_for = None;
                            cx.notify();
                        })),
                )
        });
        Some(
            v_flex()
                .child(row)
                .children(editor)
                .when_some(notice, |column, notice| {
                    column.child(
                        div()
                            .pl(px(24.))
                            .text_xs()
                            .text_color(palette::success())
                            .child(notice),
                    )
                })
                .when_some(problem, |column, problem| {
                    column.child(
                        div()
                            .pl(px(24.))
                            .text_xs()
                            .text_color(palette::danger())
                            .child(problem),
                    )
                })
                .into_any_element(),
        )
    }

    /// Signs out of `harness` in the background, then says how it went on
    /// its card.
    fn sign_out(&mut self, harness: &Harness, cx: &mut Context<Self>) {
        if self.signing_out.is_some() {
            return;
        }
        self.signing_out = Some(harness.id.clone());
        self.problem = None;
        self.notice = None;
        let signing_out = app_state::sign_out(harness, cx);
        let (id, name) = (harness.id.clone(), harness.name.clone());
        cx.spawn(async move |this, cx| {
            let outcome = signing_out.await;
            let _ = this.update(cx, |this, cx| {
                this.signing_out = None;
                match outcome {
                    Ok(SignOut::Done) => {
                        this.notice = Some((
                            id.clone(),
                            format!(
                                "Signed out. {name} asks you to sign in the next time it starts."
                            ),
                        ));
                        cx.emit(SettingsEvent::SignedOut(id));
                    }
                    Ok(SignOut::Unsupported) => {
                        cx.global_mut::<AppState>().note_sign_out(&id, false);
                        this.problem = Some((id, format!("{name} can't sign out from Helm.")));
                    }
                    Err(error) => {
                        this.problem = Some((id, format!("Couldn't sign out: {error}")));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn save_key(&mut self, harness: String, variable: String, key: String, cx: &mut Context<Self>) {
        let save = app_state::save_api_key(&harness, &variable, key, cx);
        cx.spawn(async move |this, cx| {
            let saved = save.await;
            let _ = this.update(cx, |this, cx| {
                match saved {
                    Ok(()) => {
                        this.problem = None;
                        cx.emit(SettingsEvent::KeySaved(harness));
                    }
                    Err(error) => this.problem = Some((harness, error)),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn render_registry_entry(&self, entry: &RegistryEntry, listed: bool) -> AnyElement {
        let id = entry.id.clone();
        let action: AnyElement = if listed {
            chip("Added", palette::success()).into_any_element()
        } else if entry.unverified {
            div()
                .text_xs()
                .text_color(palette::subtle())
                .child("No checksum")
                .into_any_element()
        } else if !entry.runs_here() {
            div()
                .text_xs()
                .text_color(palette::subtle())
                .child("Not for this platform")
                .into_any_element()
        } else {
            Button::new(SharedString::from(format!("add-{id}")))
                .label("Add")
                .icon(Icon::new(IconName::Plus))
                .outline()
                .small()
                .on_click(move |_, _, cx| {
                    cx.global_mut::<AppState>().add(&id);
                    cx.refresh_windows();
                })
                .into_any_element()
        };
        let kinds = entry.kinds().join(" · ");
        h_flex()
            .gap_3()
            .items_start()
            .px_3()
            .py_2()
            .rounded_lg()
            .hover(|style| style.bg(palette::hover()))
            .child(
                div()
                    .pt(px(2.))
                    .child(icon(IconName::Package).text_color(palette::subtle())),
            )
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap_0p5()
                    .child(
                        h_flex()
                            .gap_2()
                            .child(
                                div()
                                    .text_sm()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(palette::text())
                                    .child(entry.name.clone()),
                            )
                            .child(div().text_xs().text_color(palette::subtle()).child(format!(
                                "{} · {}",
                                entry.version,
                                if kinds.is_empty() {
                                    "binary".into()
                                } else {
                                    kinds
                                }
                            ))),
                    )
                    .when(!entry.description.is_empty(), |column| {
                        column.child(
                            div()
                                .text_xs()
                                .text_color(palette::muted())
                                .line_clamp(2)
                                .child(entry.description.clone()),
                        )
                    })
                    .when(entry.unverified, |column| {
                        column.child(div().text_xs().text_color(palette::subtle()).child(
                            "Published without a checksum, so Helm won't download it. Install it \
                             yourself and add it to harnesses.json.",
                        ))
                    }),
            )
            .child(div().flex_shrink_0().child(action))
            .into_any_element()
    }

    /// The agents in the pickers, the ones taken out, Xcode's tools,
    /// notifications and custom agents.
    fn render_yours(&self, cx: &mut Context<Self>) -> AnyElement {
        let state = AppState::global(cx);
        let listed = state.listed();
        let hidden: Vec<(String, String)> = state
            .prefs()
            .hidden
            .iter()
            .filter_map(|id| state.catalog().get(id))
            .map(|harness| (harness.id.clone(), harness.name.clone()))
            .collect();
        let overrides_error = state.overrides_error.clone();
        let (xcode_tools, xcode_bridge) = (state.xcode_tools(), helm_sim::xcode::tools_known());
        let arch_tools = state.arch_tools();
        let notifications = state.notifications();
        let listed_cards: Vec<AnyElement> = listed
            .iter()
            .map(|harness| self.render_listed(harness, cx))
            .collect();
        v_flex()
                .gap_5()
                    .child(
                        v_flex()
                            .gap_2()
                            .child(
                                div().text_xs().text_color(palette::subtle()).child(
                                    "Helm tries your own install first, then a verified download, \
                                     then npx or uvx. New threads start with the default.",
                                ),
                            )
                            .children(listed_cards)
                            .when(!hidden.is_empty(), |list| {
                                list.child(
                                    h_flex()
                                        .flex_wrap()
                                        .gap_1p5()
                                        .text_xs()
                                        .text_color(palette::subtle())
                                        .child("Removed:")
                                        .children(hidden.into_iter().map(|(id, name)| {
                                            Button::new(SharedString::from(format!("show-{id}")))
                                                .label(name)
                                                .icon(Icon::new(IconName::Plus))
                                                .ghost()
                                                .xsmall()
                                                .tooltip("Put it back in the pickers")
                                                .on_click(move |_, _, cx| {
                                                    cx.global_mut::<AppState>().add(&id);
                                                    cx.refresh_windows();
                                                })
                                        })),
                                )
                            }),
                    )
                    .child(
                        v_flex()
                            .gap_2()
                            .child(section("Tools"))
                            .child(
                                Checkbox::new("arch-tools")
                                    .text_sm()
                                    .label("Let agents keep architecture maps")
                                    .checked(arch_tools)
                                    .on_click(|checked: &bool, _, cx| {
                                        cx.global_mut::<AppState>().set_arch_tools(*checked);
                                        cx.refresh_windows();
                                    }),
                            )
                            .child(div().pl_6().text_xs().text_color(palette::subtle()).child(
                                "In a repository with a map (start one from the Arch tab), agents \
                                 keep it and the decisions they make up to date in .helm/arch. \
                                 Applies to agents started from now on.",
                            )),
                    )
                    .when(cfg!(target_os = "macos"), |page| {
                        page.child(
                            v_flex()
                                .gap_2()
                                .child(
                                    Checkbox::new("xcode-tools")
                                        .text_sm()
                                        .label("Give agents Xcode's tools in Xcode projects")
                                        .checked(xcode_tools && xcode_bridge != Some(false))
                                        .disabled(xcode_bridge == Some(false))
                                        .on_click(|checked: &bool, _, cx| {
                                            cx.global_mut::<AppState>().set_xcode_tools(*checked);
                                            cx.refresh_windows();
                                        }),
                                )
                                .child(div().pl_6().text_xs().text_color(palette::subtle()).child(
                                    if xcode_bridge == Some(false) {
                                        "Needs Xcode 26.3 or later, selected with xcode-select."
                                    } else {
                                        "In a folder with an Xcode project, workspace or Swift \
                                         package, agents also get Xcode's own tools (building, \
                                         testing, build logs, SwiftUI previews and documentation) \
                                         through xcrun mcpbridge. Xcode asks you to allow each \
                                         agent the first time. Applies to agents started from now on."
                                    },
                                )),
                        )
                    })
                    .child(
                        v_flex()
                            .gap_2()
                            .child(section("Notifications"))
                            .child(
                                Checkbox::new("notifications")
                                    .text_sm()
                                    .label("Tell me when a thread needs me while Helm is in the background")
                                    .checked(notifications)
                                    .on_click(|checked: &bool, _, cx| {
                                        cx.global_mut::<AppState>().set_notifications(*checked);
                                        cx.refresh_windows();
                                    }),
                            )
                            .child(div().pl_6().text_xs().text_color(palette::subtle()).child(
                                "A notification when a thread finishes, fails or asks for \
                                 approval (for a swarm: its lead, and any agent's approvals), \
                                 and the number of threads waiting on an approval on Helm's \
                                 Dock icon. Clicking a notification opens its thread.",
                            )),
                    )
                    .child(
                        v_flex()
                            .gap_2()
                            .child(section("Custom agents"))
                            .child(div().text_xs().text_color(palette::subtle()).child(
                                "Any program that speaks ACP: add it to harnesses.json with an id, \
                                 a command and its args. An entry with a built-in's id replaces it; \
                                 one with only env adds environment variables (API keys) to it.",
                            ))
                            .when_some(overrides_error, |list, error| {
                                list.child(div().text_xs().text_color(palette::danger()).child(error))
                            })
                            .child(
                                h_flex()
                                    .gap_2()
                                    .child(
                                        Button::new("overrides-open")
                                            .label("Open harnesses.json")
                                            .icon(Icon::new(IconName::ExternalLink))
                                            .outline()
                                            .small()
                                            .on_click(|_, _, cx| open_overrides(cx)),
                                    )
                                    .child(
                                        Button::new("overrides-reload")
                                            .label("Reload")
                                            .icon(Icon::new(IconName::RefreshCw))
                                            .ghost()
                                            .small()
                                            .on_click(|_, _, cx| app_state::reload_overrides(cx)),
                                    ),
                            ),
                    )
                .into_any_element()
    }

    /// The ACP registry's agents, filtered by the search.
    fn render_registry(&self, registry_total: usize, cx: &mut Context<Self>) -> AnyElement {
        let state = AppState::global(cx);
        let checked = state.registry_checked.and_then(|at| at.elapsed().ok());
        let refreshing = state.registry_refreshing;
        let registry_error = state.registry_error.clone();
        let query = self.query.trim().to_lowercase();
        let registry_rows: Vec<AnyElement> = state
            .catalog()
            .registry()
            .iter()
            .filter(|entry| {
                query.is_empty()
                    || entry.name.to_lowercase().contains(&query)
                    || entry.id.contains(&query)
                    || entry.description.to_lowercase().contains(&query)
            })
            .map(|entry| {
                let added = state
                    .harnesses()
                    .iter()
                    .any(|harness| harness.id == entry.id);
                self.render_registry_entry(entry, added)
            })
            .collect();
        v_flex()
            .gap_5()
            .child(
                v_flex()
                    .gap_2()
                    .child(
                        h_flex()
                            .gap_2()
                            .child(section("ACP registry"))
                            .child(div().text_xs().text_color(palette::subtle()).child(
                                match (registry_total, checked) {
                                    (0, _) => "Not downloaded yet".to_string(),
                                    (total, Some(age)) => format!(
                                        "{total} agents · checked {} ago",
                                        items::relative_time(age)
                                    ),
                                    (total, None) => format!("{total} agents"),
                                },
                            ))
                            .child(div().flex_1())
                            .child(
                                Button::new("registry-refresh")
                                    .label(if refreshing {
                                        "Checking…"
                                    } else {
                                        "Check for updates"
                                    })
                                    .icon(Icon::new(IconName::RefreshCw))
                                    .ghost()
                                    .small()
                                    .on_click(|_, _, cx| app_state::refresh_registry(cx)),
                            ),
                    )
                    .when_some(registry_error, |list, error| {
                        list.child(div().text_xs().text_color(palette::danger()).child(error))
                    })
                    .child(
                        div()
                            .px_2()
                            .py_1()
                            .rounded_lg()
                            .border_1()
                            .border_color(palette::hairline())
                            .bg(palette::base())
                            .child(
                                Input::new(&self.search)
                                    .appearance(false)
                                    .prefix(icon(IconName::Search).text_color(palette::subtle())),
                            ),
                    )
                    .child(v_flex().gap_0p5().children(registry_rows)),
            )
            .into_any_element()
    }
}

fn chip(label: &'static str, color: Hsla) -> Div {
    div()
        .px_1p5()
        .rounded_md()
        .bg(color.opacity(0.12))
        .text_xs()
        .text_color(color)
        .child(label)
}

fn source_chip(source: &HarnessSource) -> AnyElement {
    let label: SharedString = match source {
        HarnessSource::BuiltIn => "Built in".into(),
        HarnessSource::Registry { version } => format!("Registry {version}").into(),
        HarnessSource::Custom => "Custom".into(),
    };
    div()
        .px_1p5()
        .rounded_md()
        .bg(palette::base())
        .text_xs()
        .text_color(palette::subtle())
        .child(label)
        .into_any_element()
}

/// `npx @scope/pkg@1.2`, or the program's file name and first argument.
pub fn section(title: &'static str) -> Div {
    div()
        .text_xs()
        .font_weight(FontWeight::MEDIUM)
        .text_color(palette::subtle())
        .child(title)
}

/// Opens `harnesses.json` in the user's editor, creating it from the
/// template first.
fn open_overrides(cx: &mut App) {
    let Some(dir) = data_dir() else {
        return;
    };
    let path = overrides_path(&dir);
    if let Err(error) = prepare_overrides_file(&path) {
        tracing::warn!(%error, "couldn't prepare harnesses.json");
    }
    cx.open_with_system(&path);
}

impl Render for HarnessSettings {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let registry_total = AppState::global(cx).catalog().registry().len();
        let (symbol, title, about) = match self.tab {
            SettingsTab::Yours | SettingsTab::Registry => (
                IconName::Blocks,
                "Agents",
                "The harnesses threads and swarms can run",
            ),
            SettingsTab::Remote => (
                IconName::Smartphone,
                "Remote access",
                "Pick up your threads on your iPhone",
            ),
        };
        let header = h_flex()
            .w_full()
            .h(px(48.))
            .flex_shrink_0()
            .px_4()
            .gap_2()
            .border_b_1()
            .border_color(palette::hairline())
            .child(icon(symbol).text_color(palette::accent()))
            .child(
                div()
                    .text_sm()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(palette::text())
                    .child(title),
            )
            .child(div().text_xs().text_color(palette::subtle()).child(about))
            .child(div().flex_1())
            .child(
                Button::new("settings-close")
                    .icon(Icon::new(IconName::Close))
                    .ghost()
                    .tooltip("Close (Esc)")
                    .on_click(
                        cx.listener(|_, _: &ClickEvent, _, cx| cx.emit(SettingsEvent::Close)),
                    ),
            );

        let tabs = self.render_tabs(registry_total, cx);
        // Only the tab that shows is built.
        let content = match self.tab {
            SettingsTab::Yours => self.render_yours(cx),
            SettingsTab::Registry => self.render_registry(registry_total, cx),
            SettingsTab::Remote => self.remote.clone().into_any_element(),
        };
        let body = v_flex()
            .id("agents-settings")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .child(
                v_flex()
                    .w_full()
                    .max_w(px(820.))
                    .mx_auto()
                    .px_6()
                    .py_5()
                    .gap_4()
                    .child(tabs)
                    .child(content),
            );

        v_flex()
            .size_full()
            .bg(palette::base())
            .child(header)
            .child(body)
    }
}

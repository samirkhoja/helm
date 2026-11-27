//! The Agents settings page: the harnesses Helm offers, their status, the
//! ACP registry to add more from, and custom agents in `harnesses.json`.

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::{Icon, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::*;
use helm_harness::{
    Availability, Harness, HarnessSource, RegistryEntry, overrides_path, prepare_overrides_file,
};

use crate::app_state::{self, AppState, data_dir};
use crate::items::{self, icon};
use crate::theme::palette;

pub enum SettingsEvent {
    Close,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SettingsTab {
    Yours,
    Registry,
}

pub struct HarnessSettings {
    pub tab: SettingsTab,
    search: Entity<InputState>,
    query: String,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<SettingsEvent> for HarnessSettings {}

impl HarnessSettings {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("Search the registry…"));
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
            search,
            query: String::new(),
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
            .into_any_element()
    }

    fn render_listed(&self, harness: &Harness, cx: &mut Context<Self>) -> AnyElement {
        let state = AppState::global(cx);
        let id = harness.id.clone();
        let is_default = state.is_default(&id);
        let installing = state.installing.contains(&id);
        let install_error = state.install_errors.get(&id).cloned();
        let availability = state.availability(&id).cloned();
        let runs = state.env().and_then(|env| {
            harness
                .launch(env, std::path::Path::new("."))
                .ok()
                .map(|launch| launch_label(&launch.program, &launch.args))
        });
        let older: Vec<String> = state
            .env()
            .map(|env| harness.installed_versions(env))
            .unwrap_or_default();

        let (status, color) = match (&availability, installing) {
            (_, true) => ("Installing…".to_string(), palette::running()),
            (None, _) => ("Checking…".to_string(), palette::subtle()),
            (Some(Availability::Ready), _) => (
                match &runs {
                    Some(runs) => format!("Ready · runs {runs}"),
                    None => "Ready".to_string(),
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
            .into_any_element()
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
fn launch_label(program: &std::path::Path, args: &[String]) -> String {
    let name = program
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let first = args
        .iter()
        .find(|arg| !arg.starts_with('-'))
        .cloned()
        .unwrap_or_default();
    if matches!(name.as_str(), "npx" | "uvx") {
        format!("{name} {first}")
    } else {
        name
    }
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
        let state = AppState::global(cx);
        let listed: Vec<Harness> = state.harnesses().to_vec();
        let hidden: Vec<Harness> = state
            .prefs()
            .hidden
            .iter()
            .filter_map(|id| state.catalog().get(id).cloned())
            .collect();
        let query = self.query.trim().to_lowercase();
        let registry: Vec<RegistryEntry> = state
            .catalog()
            .registry()
            .iter()
            .filter(|entry| {
                query.is_empty()
                    || entry.name.to_lowercase().contains(&query)
                    || entry.id.contains(&query)
                    || entry.description.to_lowercase().contains(&query)
            })
            .cloned()
            .collect();
        let registry_total = state.catalog().registry().len();
        let checked = state.registry_checked.and_then(|at| at.elapsed().ok());
        let refreshing = state.registry_refreshing;
        let registry_error = state.registry_error.clone();
        let overrides_error = state.overrides_error.clone();

        let listed_cards: Vec<AnyElement> = listed
            .iter()
            .map(|harness| self.render_listed(harness, cx))
            .collect();
        let registry_rows: Vec<AnyElement> = registry
            .iter()
            .map(|entry| {
                let added = listed.iter().any(|harness| harness.id == entry.id);
                self.render_registry_entry(entry, added)
            })
            .collect();
        let section = |title: &'static str| {
            div()
                .text_xs()
                .font_weight(FontWeight::MEDIUM)
                .text_color(palette::subtle())
                .child(title)
        };

        let header = h_flex()
            .w_full()
            .h(px(48.))
            .flex_shrink_0()
            .px_4()
            .gap_2()
            .border_b_1()
            .border_color(palette::hairline())
            .child(icon(IconName::Blocks).text_color(palette::accent()))
            .child(
                div()
                    .text_sm()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(palette::text())
                    .child("Agents"),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(palette::subtle())
                    .child("The harnesses threads and swarms can run"),
            )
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
        let content = match self.tab {
            SettingsTab::Yours => v_flex()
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
                                        .children(hidden.into_iter().map(|harness| {
                                            let id = harness.id.clone();
                                            Button::new(SharedString::from(format!("show-{id}")))
                                                .label(harness.name.clone())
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
                .into_any_element(),
            SettingsTab::Registry => v_flex()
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
                                            .label(if refreshing { "Checking…" } else { "Check for updates" })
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
                .into_any_element(),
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

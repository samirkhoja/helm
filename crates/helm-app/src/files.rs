//! The rail's Files tab (a lazy folder tree) and the read-only file preview.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

use gpui_kit::assets::IconName;
use gpui_kit::component::ActiveTheme as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::{Icon, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::*;
use helm_git::DirEntry;

use crate::items::icon;
use crate::theme::palette;

/// Largest file the preview opens.
const MAX_PREVIEW_BYTES: u64 = 2 * 1024 * 1024;

pub enum FilesEvent {
    Open(String),
}

pub struct FilesPanel {
    root: PathBuf,
    expanded: HashSet<String>,
    entries: HashMap<String, Result<Vec<DirEntry>, String>>,
}

impl EventEmitter<FilesEvent> for FilesPanel {}

impl FilesPanel {
    pub fn new(root: PathBuf) -> Self {
        let mut panel = Self {
            root,
            expanded: HashSet::new(),
            entries: HashMap::new(),
        };
        panel.load("");
        panel
    }

    fn load(&mut self, dir: &str) {
        let entries = helm_git::list_dir(&self.root, dir).map_err(|error| error.to_string());
        self.entries.insert(dir.to_string(), entries);
    }

    fn toggle(&mut self, dir: String, cx: &mut Context<Self>) {
        if !self.expanded.remove(&dir) {
            self.load(&dir);
            self.expanded.insert(dir);
        }
        cx.notify();
    }

    fn rows(&self, dir: &str, depth: usize, out: &mut Vec<AnyElement>, cx: &mut Context<Self>) {
        let Some(entries) = self.entries.get(dir) else {
            return;
        };
        let entries = match entries {
            Ok(entries) => entries.clone(),
            Err(error) => {
                out.push(
                    div()
                        .pl(px(8. + depth as f32 * 14.))
                        .text_xs()
                        .text_color(palette::danger())
                        .child(error.clone())
                        .into_any_element(),
                );
                return;
            }
        };
        for entry in entries {
            let expanded = entry.is_dir && self.expanded.contains(&entry.path);
            let path = entry.path.clone();
            let row = h_flex()
                .id(SharedString::from(format!("tree-{}", entry.path)))
                .group("tree-row")
                .w_full()
                .h(px(28.))
                .pl(px(6. + depth as f32 * 14.))
                .pr_1()
                .gap_1p5()
                .rounded_md()
                .text_sm()
                .text_color(if entry.is_dir {
                    palette::muted()
                } else {
                    palette::text()
                })
                .hover(|style| style.bg(palette::hover()))
                .cursor_pointer()
                .on_click(cx.listener({
                    let path = path.clone();
                    let is_dir = entry.is_dir;
                    move |this, _: &ClickEvent, _, cx| {
                        if is_dir {
                            this.toggle(path.clone(), cx);
                        } else {
                            cx.emit(FilesEvent::Open(path.clone()));
                        }
                    }
                }))
                .child(if entry.is_dir {
                    icon(if expanded {
                        IconName::ChevronDown
                    } else {
                        IconName::ChevronRight
                    })
                    .text_color(palette::subtle())
                    .into_any_element()
                } else {
                    div().w(px(16.)).into_any_element()
                })
                .child(
                    icon(if entry.is_dir {
                        if expanded {
                            IconName::FolderOpen
                        } else {
                            IconName::Folder
                        }
                    } else {
                        IconName::FileText
                    })
                    .text_color(palette::subtle()),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .child(entry.name.clone()),
                )
                .child(
                    div()
                        .invisible()
                        .group_hover("tree-row", |style| style.visible())
                        .child(
                            Button::new(SharedString::from(format!("copy-{}", entry.path)))
                                .icon(Icon::new(IconName::Copy))
                                .ghost()
                                .xsmall()
                                .tooltip("Copy relative path")
                                .on_click({
                                    let path = path.clone();
                                    move |_, _, cx| {
                                        cx.stop_propagation();
                                        cx.write_to_clipboard(ClipboardItem::new_string(
                                            path.clone(),
                                        ));
                                    }
                                }),
                        ),
                );
            out.push(row.into_any_element());
            if expanded {
                self.rows(&entry.path, depth + 1, out, cx);
            }
        }
    }
}

impl Render for FilesPanel {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mut rows = Vec::new();
        self.rows("", 0, &mut rows, cx);
        v_flex().w_full().gap_0p5().children(rows)
    }
}

pub enum PreviewEvent {
    Close,
}

/// A read-only view of one file, shown in place of the thread.
pub struct FilePreview {
    root: PathBuf,
    path: String,
    lines: Result<Vec<SharedString>, String>,
    /// The 1-based line to show and highlight, from a search hit.
    line: Option<u32>,
    scroll: UniformListScrollHandle,
}

impl EventEmitter<PreviewEvent> for FilePreview {}

impl FilePreview {
    pub fn new(root: PathBuf, path: String, line: Option<u32>) -> Self {
        let lines = helm_git::read_text_file(&root, &path, MAX_PREVIEW_BYTES)
            .map(|text| {
                text.lines()
                    .map(|line| SharedString::from(line.to_string()))
                    .collect()
            })
            .map_err(|error| error.to_string());
        let scroll = UniformListScrollHandle::new();
        if let Some(line) = line.filter(|line| *line > 0) {
            scroll.scroll_to_item(line as usize - 1, ScrollStrategy::Center);
        }
        Self {
            root,
            path,
            lines,
            line,
            scroll,
        }
    }

    fn absolute(&self) -> PathBuf {
        helm_git::resolve_within(&self.root, &self.path).unwrap_or_else(|_| self.root.clone())
    }
}

impl Render for FilePreview {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mono = cx.theme().mono_font_family.clone();
        let (dir, name) = match self.path.rsplit_once('/') {
            Some((dir, name)) => (format!("{dir}/"), name.to_string()),
            None => (String::new(), self.path.clone()),
        };
        let absolute = self.absolute();
        let relative = self.path.clone();

        let header = h_flex()
            .w_full()
            .h(px(48.))
            .flex_shrink_0()
            .px_4()
            .gap_2()
            .border_b_1()
            .border_color(palette::hairline())
            .child(icon(IconName::FileText).text_color(palette::muted()))
            .child(
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .text_sm()
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_color(palette::text())
                            .child(name),
                    )
                    .child(
                        div()
                            .ml_2()
                            .truncate()
                            .text_color(palette::subtle())
                            .child(dir),
                    ),
            )
            .child(
                Button::new("preview-copy")
                    .icon(Icon::new(IconName::Copy))
                    .ghost()
                    .tooltip("Copy relative path")
                    .on_click(move |_, _, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string(relative.clone()))
                    }),
            )
            .child(
                Button::new("preview-open")
                    .label("Open in editor")
                    .icon(Icon::new(IconName::ExternalLink))
                    .ghost()
                    .small()
                    .on_click({
                        let absolute = absolute.clone();
                        move |_, _, cx| cx.open_with_system(&absolute)
                    }),
            )
            .child(
                Button::new("preview-reveal")
                    .icon(Icon::new(IconName::FolderOpen))
                    .ghost()
                    .tooltip("Reveal in Finder")
                    .on_click(move |_, _, cx| cx.reveal_path(&absolute)),
            )
            .child(
                Button::new("preview-close")
                    .icon(Icon::new(IconName::Close))
                    .ghost()
                    .tooltip("Close (Esc)")
                    .on_click(cx.listener(|_, _: &ClickEvent, _, cx| cx.emit(PreviewEvent::Close))),
            );

        let body = match &self.lines {
            Err(error) => div()
                .p_4()
                .text_sm()
                .text_color(palette::muted())
                .child(error.clone())
                .into_any_element(),
            Ok(lines) => {
                let lines = lines.clone();
                let gutter = px(8. * (lines.len().max(1).to_string().len() as f32 + 2.));
                let target = self.line.map(|line| line as usize);
                uniform_list("preview-lines", lines.len(), move |range, _, _| {
                    range
                        .map(|index| {
                            h_flex()
                                .w_full()
                                .px_3()
                                .when(target == Some(index + 1), |row| {
                                    row.bg(palette::accent_soft())
                                })
                                .child(
                                    div()
                                        .w(gutter)
                                        .flex_shrink_0()
                                        .text_color(palette::subtle())
                                        .child((index + 1).to_string()),
                                )
                                .child(
                                    div()
                                        .whitespace_nowrap()
                                        .text_color(palette::text())
                                        .child(lines[index].clone()),
                                )
                        })
                        .collect()
                })
                .track_scroll(&self.scroll)
                .flex_1()
                .py_2()
                .font_family(mono)
                .text_xs()
                .into_any_element()
            }
        };

        v_flex()
            .size_full()
            .bg(palette::base())
            .child(header)
            .child(body)
    }
}

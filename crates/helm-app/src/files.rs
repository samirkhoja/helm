//! The rail's Files tab (a lazy folder tree) and the read-only file preview.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use gpui_kit::assets::IconName;
use gpui_kit::component::ActiveTheme as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::text::{TextView, TextViewState};
use gpui_kit::component::{Icon, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::*;
use helm_git::DirEntry;

use crate::items::{self, icon};
use crate::theme::palette;

/// Largest file the preview opens.
pub const MAX_PREVIEW_BYTES: u64 = 2 * 1024 * 1024;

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

impl FilesPanel {
    fn render_panel(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mut rows = Vec::new();
        self.rows("", 0, &mut rows, cx);
        v_flex().w_full().gap_0p5().children(rows)
    }
}

impl Render for FilesPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // The panel scrolls itself, so the rail can reuse it while the rest of
        // the window redraws.
        items::rail_scroll("files-scroll", self.render_panel(window, cx))
    }
}

/// A read-only view of one file, in a rail tab.
pub struct FilePreview {
    path: String,
    /// Where the file is on disk, worked out once (for Reveal and Open).
    absolute: PathBuf,
    /// When the file was last changed as of what's shown.
    changed: Option<SystemTime>,
    lines: Result<Vec<SharedString>, String>,
    /// A Markdown file, rendered; `None` for any other file.
    markdown: Option<Entity<TextViewState>>,
    /// Shows a Markdown file's source instead.
    show_source: bool,
    /// The 1-based line to show and highlight, from a search hit.
    line: Option<u32>,
    scroll: UniformListScrollHandle,
}

impl FilePreview {
    /// The file `path` of the project in `root`.
    pub fn new(root: PathBuf, path: String, line: Option<u32>, cx: &mut Context<Self>) -> Self {
        let within = path.clone();
        Self::read(root, &within, path, line, cx)
    }

    /// A file that isn't in the project, by its whole path.
    pub fn outside(path: PathBuf, line: Option<u32>, cx: &mut Context<Self>) -> Self {
        // Where a link leads: only that is in the folder it's in.
        let real = path.canonicalize().unwrap_or_else(|_| path.clone());
        let name = real.file_name().unwrap_or_default().to_string_lossy();
        let folder = real.parent().unwrap_or(&real).to_path_buf();
        Self::read(folder, &name, path.display().to_string(), line, cx)
    }

    /// The file `within` the folder `root`, shown as `path`.
    fn read(
        root: PathBuf,
        within: &str,
        path: String,
        line: Option<u32>,
        cx: &mut Context<Self>,
    ) -> Self {
        let absolute = helm_git::resolve_within(&root, within).unwrap_or_else(|_| root.clone());
        let changed = changed_at(&absolute);
        let text = helm_git::read_text_file(&root, within, MAX_PREVIEW_BYTES)
            .map_err(|error| error.to_string());
        let lines = text.as_ref().map_err(Clone::clone).map(|text| {
            text.lines()
                .map(|line| SharedString::from(line.to_string()))
                .collect()
        });
        // Only the part in view is drawn, so long documents scroll smoothly.
        let markdown = text.ok().filter(|_| is_markdown(&path)).map(|text| {
            cx.new(|cx| {
                TextViewState::markdown(&text, cx)
                    .scrollable(true)
                    .selectable(true)
            })
        });
        let scroll = UniformListScrollHandle::new();
        if let Some(line) = line.filter(|line| *line > 0) {
            scroll.scroll_to_item(line as usize - 1, ScrollStrategy::Center);
        }
        Self {
            path,
            absolute,
            changed,
            lines,
            markdown,
            // A search hit opens on its line, in the source.
            show_source: line.is_some(),
            line,
            scroll,
        }
    }

    /// Whether the file is still as it's shown.
    pub fn is_current(&self) -> bool {
        self.changed == changed_at(&self.absolute)
    }
}

fn changed_at(path: &Path) -> Option<SystemTime> {
    path.metadata().ok()?.modified().ok()
}

fn is_markdown(path: &str) -> bool {
    let path = path.to_ascii_lowercase();
    path.ends_with(".md") || path.ends_with(".markdown")
}

impl Render for FilePreview {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mono = cx.theme().mono_font_family.clone();
        let (dir, name) = match self.path.rsplit_once('/') {
            Some((dir, name)) => (format!("{dir}/"), name.to_string()),
            None => (String::new(), self.path.clone()),
        };
        let absolute = self.absolute.clone();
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
            .when(self.markdown.is_some(), |header| {
                header.child(
                    Button::new("preview-markdown")
                        .label(if self.show_source {
                            "Preview"
                        } else {
                            "Source"
                        })
                        .ghost()
                        .small()
                        .tooltip(if self.show_source {
                            "Show it rendered"
                        } else {
                            "Show the Markdown source"
                        })
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                            this.show_source = !this.show_source;
                            cx.notify();
                        })),
                )
            })
            .child(
                Button::new("preview-copy")
                    .icon(Icon::new(IconName::Copy))
                    .ghost()
                    .tooltip("Copy path")
                    .on_click(move |_, _, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string(relative.clone()))
                    }),
            )
            .child(
                Button::new("preview-open")
                    .icon(Icon::new(IconName::ExternalLink))
                    .ghost()
                    .tooltip("Open in your editor")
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
            );

        let rendered = self.markdown.as_ref().filter(|_| !self.show_source);
        let body = match &self.lines {
            Ok(_) if rendered.is_some() => div()
                .flex_1()
                .min_h_0()
                .px_5()
                .pt_3()
                .text_sm()
                .text_color(palette::text())
                .children(rendered.map(|state| TextView::new(state).size_full()))
                .into_any_element(),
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

#[cfg(test)]
mod tests {
    use super::FilePreview;
    use gpui_kit::{AppContext as _, TestAppContext};

    #[gpui_kit::test]
    fn a_file_outside_the_project_is_shown(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("out.log");
        std::fs::write(&file, "built\nsigned\n").unwrap();
        let open = |path: std::path::PathBuf, cx: &mut TestAppContext| {
            let view = cx.new(|cx| FilePreview::outside(path, Some(2), cx));
            view.read_with(cx, |view, _| (view.path.clone(), view.lines.clone()))
        };
        let (path, lines) = open(file.clone(), cx);
        assert_eq!(path, file.display().to_string());
        assert_eq!(lines.unwrap(), ["built", "signed"]);
        #[cfg(unix)]
        {
            let link = dir.path().join("last.log");
            let other = tempfile::tempdir().unwrap();
            let real = other.path().join("real.log");
            std::fs::write(&real, "there").unwrap();
            std::os::unix::fs::symlink(&real, &link).unwrap();
            assert_eq!(open(link, cx).1.unwrap(), ["there"]);
        }
        assert!(open(dir.path().join("gone.log"), cx).1.is_err());
    }
}

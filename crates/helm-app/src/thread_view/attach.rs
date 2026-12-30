//! Photos and files in the message box, and in the messages they went with.

use gpui_kit::component::attachment::{
    Attachment as Card, AttachmentContent, AttachmentDescription, AttachmentMedia,
    AttachmentStatus, AttachmentTitle,
};

use super::*;
use crate::attachments::{self, MOST, Pasted};
use helm_core::{AttachedImage, Attachment};

/// The tallest a picture shows in a message: alone, and beside others.
const ALONE: f32 = 220.;
const BESIDE_OTHERS: f32 = 120.;

/// Something in the message box, attached to the message being written.
pub(super) struct Attached {
    id: usize,
    name: String,
    /// The file it's from; `None` when it was pasted.
    source: Option<PathBuf>,
    state: State,
}

enum State {
    /// Helm is still reading it.
    Reading(#[allow(dead_code, reason = "dropping it stops the work")] Task<()>),
    Ready(Attachment),
    /// It can't be sent: it's gone, say.
    Failed(Attachment, String),
}

impl Attached {
    fn attachment(&self) -> Option<&Attachment> {
        match &self.state {
            State::Reading(_) => None,
            State::Ready(attachment) | State::Failed(attachment, _) => Some(attachment),
        }
    }
}

/// The message box's attachments.
#[derive(Default)]
pub(super) struct Attachments {
    items: Vec<Attached>,
    next_id: usize,
    /// Why something couldn't be attached or sent, until it's dismissed or
    /// something else is.
    problems: Vec<String>,
    /// The human pressed Enter while a file was still being read: the
    /// message goes once it has been.
    pub send_when_ready: bool,
    /// It goes into the turn under way then, rather than behind it.
    pub now: bool,
}

impl Attachments {
    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// Attaches again what was attached to a message that's being changed.
    pub fn put_back(&mut self, attachments: Vec<Attachment>) {
        for attachment in attachments {
            // A picture that was pasted has only Helm's copy.
            let pasted = |image: &AttachedImage| image.path == attachment.path;
            let source =
                (!attachment.image.as_ref().is_some_and(pasted)).then(|| attachment.path.clone());
            self.items.push(Attached {
                id: self.next_id,
                name: attachment.name.clone(),
                source,
                state: State::Ready(attachment),
            });
            self.next_id += 1;
        }
    }
}

impl ThreadView {
    /// Attaches the files at `paths` to the message being written.
    pub fn attach_files(
        &mut self,
        paths: Vec<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.attached.problems.clear();
        let mut left_out = 0;
        for path in paths {
            let already = self
                .attached
                .items
                .iter()
                .any(|item| item.source.as_ref() == Some(&path));
            if already {
                continue;
            }
            if self.attached.items.len() >= MOST {
                left_out += 1;
                continue;
            }
            let name = attachments::file_name(&path);
            let source = Some(path.clone());
            let read = move |dir: &Path| attachments::from_file(&path, dir);
            self.attach(name, source, read, window, cx);
        }
        if left_out > 0 {
            self.too_many(left_out);
        }
        // So Enter sends it, wherever the files came from.
        self.focus_composer(window, cx);
        cx.notify();
    }

    fn attach_pasted(&mut self, picture: Vec<u8>, window: &mut Window, cx: &mut Context<Self>) {
        self.attached.problems.clear();
        if self.attached.items.len() >= MOST {
            self.too_many(1);
        } else {
            let read = move |dir: &Path| attachments::from_clipboard(&picture, dir);
            self.attach(attachments::PASTED.into(), None, read, window, cx);
        }
        cx.notify();
    }

    fn too_many(&mut self, left_out: usize) {
        self.attached.problems.push(format!(
            "A message can have up to {MOST} attachments, so {left_out} {} left out.",
            if left_out == 1 { "was" } else { "were" }
        ));
    }

    /// Reads something to attach in the background.
    fn attach(
        &mut self,
        name: String,
        source: Option<PathBuf>,
        read: impl FnOnce(&Path) -> Result<Attachment, String> + Send + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let id = self.attached.next_id;
        self.attached.next_id += 1;
        let thread = self.thread.read(cx).id;
        let dir = match AppState::global(cx).store() {
            Some(store) => store.attachments_dir(thread),
            // Threads aren't saved either, then.
            None => std::env::temp_dir().join(format!("helm-attachments-{thread}")),
        };
        let read = cx.background_spawn(async move { read(&dir) });
        let task = cx.spawn_in(window, async move |this, cx| {
            let read = read.await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.finish_reading(id, read, window, cx)
            });
        });
        self.attached.items.push(Attached {
            id,
            name,
            source,
            state: State::Reading(task),
        });
    }

    fn finish_reading(
        &mut self,
        id: usize,
        read: Result<Attachment, String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(at) = self.attached.items.iter().position(|item| item.id == id) else {
            // It was removed meanwhile.
            if let Ok(attachment) = read {
                attachments::discard(&attachment);
            }
            return;
        };
        match read {
            Ok(attachment) => self.attached.items[at].state = State::Ready(attachment),
            Err(why) => {
                self.attached.items.remove(at);
                self.attached.problems.push(why);
                // The human should see that before the rest goes.
                self.attached.send_when_ready = false;
            }
        }
        cx.notify();
        let reading = |item: &Attached| matches!(item.state, State::Reading(_));
        if self.attached.send_when_ready && !self.attached.items.iter().any(reading) {
            self.send_draft(self.attached.now, window, cx);
        }
    }

    /// Opens the system's file picker.
    fn pick_files(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: Some("Attach".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            if let Ok(Ok(Some(paths))) = paths.await {
                let _ = this.update_in(cx, |this, window, cx| this.attach_files(paths, window, cx));
            }
        })
        .detach();
    }

    /// Attaches what's on the clipboard, if it's a picture or files. False
    /// leaves the paste to the text box.
    pub(super) fn paste(
        &mut self,
        item: &ClipboardItem,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        match attachments::pasted(item) {
            Some(Pasted::Files(paths)) => self.attach_files(paths, window, cx),
            Some(Pasted::Picture(picture)) => self.attach_pasted(picture, window, cx),
            None => return false,
        }
        true
    }

    fn remove_attached(&mut self, id: usize, cx: &mut Context<Self>) {
        let Some(at) = self.attached.items.iter().position(|item| item.id == id) else {
            return;
        };
        if let Some(attachment) = self.attached.items.remove(at).attachment() {
            attachments::discard(attachment);
        }
        // They may have been about it.
        self.attached.problems.clear();
        self.attached.send_when_ready &= !self.attached.is_empty();
        cx.notify();
    }

    /// Takes what's attached, to send it. `None` when the message has to
    /// wait: something is still being read, or can't be sent anymore.
    pub(super) fn take_attached(&mut self, cx: &mut Context<Self>) -> Option<Vec<Attachment>> {
        self.attached.problems.clear();
        cx.notify();
        let mut wait = false;
        for item in &mut self.attached.items {
            let Some(attachment) = item.attachment().cloned() else {
                wait = true;
                continue;
            };
            item.state = match attachments::problem(&attachment) {
                Some(why) => {
                    let problem = format!("{why} Remove it to send the message.");
                    self.attached.problems.push(problem);
                    State::Failed(attachment, why)
                }
                None => State::Ready(attachment),
            };
        }
        self.attached.send_when_ready = wait && self.attached.problems.is_empty();
        if wait || !self.attached.problems.is_empty() {
            return None;
        }
        let items = std::mem::take(&mut self.attached.items);
        Some(
            items
                .into_iter()
                .filter_map(|item| item.attachment().cloned())
                .collect(),
        )
    }

    pub(super) fn render_attach_button(&self, cx: &mut Context<Self>) -> AnyElement {
        Button::new("attach")
            .icon(Icon::new(IconName::Paperclip))
            .ghost()
            .small()
            .tooltip("Attach photos and files")
            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.pick_files(window, cx)))
            .into_any_element()
    }

    /// What's attached, over the text, and what there is to say about it.
    pub(super) fn render_attached(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let attached = &self.attached;
        if attached.is_empty() && attached.problems.is_empty() {
            return None;
        }
        let cards = attached.items.iter().map(|item| {
            let id = item.id;
            let remove = cx.listener(move |this, _: &ClickEvent, _, cx| {
                this.remove_attached(id, cx);
            });
            let card = match &item.state {
                State::Reading(_) => {
                    file_card(&item.name, "Reading…".into()).status(AttachmentStatus::Processing)
                }
                State::Ready(attachment) => draft_card(attachment),
                State::Failed(attachment, why) => draft_card(attachment)
                    .status(AttachmentStatus::Failed)
                    .tooltip(why.clone()),
            };
            card.id(("attached", id)).on_remove(remove)
        });

        // Said before sending, when Helm knows.
        let thread = self.thread.read(cx);
        let images = attached
            .items
            .iter()
            .filter_map(Attached::attachment)
            .filter(|attachment| attachment.image.is_some())
            .count();
        let no_images = (images > 0
            && AppState::global(cx).takes_images(&thread.harness.id) == Some(false))
        .then(|| {
            format!(
                "{} doesn't take images. It'll get a link to {} instead, to open if it can.",
                thread.harness.name,
                if images == 1 {
                    "the image"
                } else {
                    "each image"
                },
            )
        });
        let note = |text: String, color: Hsla, icon_name: IconName| {
            h_flex()
                .items_start()
                .gap_1p5()
                .text_xs()
                .text_color(palette::muted())
                .child(
                    div()
                        .pt(px(1.))
                        .child(icon(icon_name).with_size(px(13.)).text_color(color)),
                )
                .child(div().flex_1().min_w_0().child(text))
        };
        let problems = attached
            .problems
            .iter()
            .map(|why| note(why.clone(), palette::danger(), IconName::CircleX));
        let dismiss = (!attached.problems.is_empty()).then(|| {
            Button::new("attach-problems-dismiss")
                .icon(Icon::new(IconName::Close))
                .ghost()
                .xsmall()
                .tooltip("Dismiss")
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                    this.attached.problems.clear();
                    cx.notify();
                }))
        });

        Some(
            v_flex()
                .w_full()
                .gap_2()
                // The cards have room over them for their remove buttons.
                .pt(px(if attached.is_empty() { 12. } else { 6. }))
                .px(px(12.))
                .when(!attached.is_empty(), |el| {
                    el.child(
                        h_flex()
                            .id("attached")
                            .w_full()
                            .flex_wrap()
                            .gap_1()
                            // Three rows, then it scrolls.
                            .max_h(px(200.))
                            .overflow_y_scroll()
                            .children(cards),
                    )
                })
                .children(
                    no_images.map(|text| note(text, palette::attention(), IconName::TriangleAlert)),
                )
                .when(!attached.problems.is_empty(), |el| {
                    el.child(
                        h_flex()
                            .items_start()
                            .gap_2()
                            .child(v_flex().flex_1().min_w_0().gap_1().children(problems))
                            .children(dismiss),
                    )
                })
                .into_any_element(),
        )
    }

    /// Lets files be dropped on `view`, all of the thread, and says so while
    /// they're over it.
    pub(super) fn with_file_drop(&self, view: Div, cx: &mut Context<Self>) -> Div {
        view.relative()
            .on_drop(cx.listener(|this, paths: &ExternalPaths, window, cx| {
                this.attach_files(paths.paths().to_vec(), window, cx);
            }))
            .child(
                div()
                    .absolute()
                    .inset_2()
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(14.))
                    .border_2()
                    .border_dashed()
                    .border_color(palette::accent().opacity(0.6))
                    .bg(palette::panel_raised().opacity(0.95))
                    .invisible()
                    .drag_over::<ExternalPaths>(|style, _, _, _| style.visible())
                    .child(
                        h_flex()
                            .gap_2()
                            .text_color(palette::text())
                            .child(icon(IconName::Paperclip).text_color(palette::accent()))
                            .child("Drop to attach"),
                    ),
            )
    }
}

/// What was sent with a message, beside or instead of its text.
pub(super) fn render_sent(index: usize, attachments: &[Attachment]) -> Option<AnyElement> {
    if attachments.is_empty() {
        return None;
    }
    let tallest = match attachments {
        [_] => ALONE,
        _ => BESIDE_OTHERS,
    };
    let items = attachments.iter().enumerate().map(|(at, attachment)| {
        let id: ElementId = (SharedString::from(format!("sent-{index}")), at).into();
        let place = attachments::place;
        let opened = attachment.clone();
        match &attachment.image {
            Some(image) => {
                let (width, height) = shown_size(image.width, image.height, tallest);
                let name = attachment.name.clone();
                div()
                    .id(id)
                    .flex_shrink_0()
                    .w(px(width))
                    .h(px(height))
                    .rounded(px(10.))
                    .border_1()
                    .border_color(palette::hairline())
                    .bg(palette::panel_raised())
                    .cursor_pointer()
                    .tooltip(move |window, cx| Tooltip::new(name.clone()).build(window, cx))
                    .on_click(move |_, _, cx| cx.open_with_system(place(&opened)))
                    .child(
                        img(image.thumbnail.clone())
                            .size_full()
                            .rounded(px(9.))
                            .object_fit(ObjectFit::Cover)
                            .with_fallback(|| {
                                div()
                                    .size_full()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .child(icon(IconName::File).text_color(palette::subtle()))
                                    .into_any_element()
                            }),
                    )
                    .into_any_element()
            }
            None => file_card(&attachment.name, file_label(attachment))
                .id(id)
                .tooltip(attachment.path.display().to_string())
                .on_click(move |_, _, cx| cx.reveal_path(place(&opened)))
                .into_any_element(),
        }
    });
    Some(
        h_flex()
            .max_w(px(620.))
            .flex_wrap()
            .items_end()
            .justify_end()
            .gap_2()
            .children(items)
            .into_any_element(),
    )
}

/// How large a picture shows: whole, unless it's very long or very tall.
fn shown_size(width: u32, height: u32, tallest: f32) -> (f32, f32) {
    let (width, height) = (width.max(1) as f32, height.max(1) as f32);
    let widest = tallest * 1.6;
    // Never larger than it is.
    let scale = (tallest / height).min(widest / width).min(1.);
    let least = 44.;
    (
        (width * scale).clamp(least, widest),
        (height * scale).clamp(least, tallest),
    )
}

/// A picture in the message box is a small tile; a file has its name.
fn draft_card(attachment: &Attachment) -> Card {
    match &attachment.image {
        Some(image) => Card::new()
            .axis(Axis::Vertical)
            .media(AttachmentMedia::new().src(image.thumbnail.clone()))
            .tooltip(attachment.name.clone()),
        None => file_card(&attachment.name, file_label(attachment))
            .tooltip(attachment.path.display().to_string()),
    }
}

fn file_card(name: &str, about: SharedString) -> Card {
    Card::new()
        .media(AttachmentMedia::new().child(Icon::new(IconName::FileText)))
        .content(
            AttachmentContent::new()
                .title(AttachmentTitle::new(name.to_string()))
                .description(AttachmentDescription::new(about)),
        )
}

/// What kind of file it is and how large, such as "PDF · 1.2 MB".
fn file_label(attachment: &Attachment) -> SharedString {
    let size = attachments::size_label(attachment.size);
    let extension = Path::new(&attachment.name)
        .extension()
        .and_then(|extension| extension.to_str())
        .filter(|extension| extension.len() <= 5);
    match extension {
        Some(extension) => format!("{} · {size}", extension.to_uppercase()).into(),
        None => size.into(),
    }
}

#[cfg(test)]
pub(super) mod tests {
    use gpui_kit::component::Root;
    use gpui_kit::{AppContext as _, ClipboardEntry, ClipboardItem, Entity, TestAppContext};
    use gpui_kit::{ExternalPaths, Image, ImageFormat, VisualTestContext};
    use helm_core::{Item, ProjectId};
    use helm_harness::Harness;

    use super::{State, ThreadView, shown_size};
    use crate::thread::ThreadModel;

    /// A new thread's view in a window, with the keyboard in the message box.
    pub fn open(cx: &mut TestAppContext) -> (Entity<ThreadView>, &mut VisualTestContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::init(cx);
            crate::app_state::init_for_tests(cx);
        });
        let mut view = None;
        let (_, cx) = cx.add_window_view(|window, cx| {
            let root = std::env::temp_dir();
            let harness = Harness::unknown("fake");
            let thread =
                cx.new(|_| ThreadModel::new(ProjectId::new(), "demo".into(), root, harness));
            let thread_view = cx.new(|cx| ThreadView::new(thread, window, cx));
            view = Some(thread_view.clone());
            Root::new(thread_view, window, cx)
        });
        let view = view.unwrap();
        view.update_in(cx, |view, window, cx| view.focus_composer(window, cx));
        cx.run_until_parked();
        (view, cx)
    }

    fn paste(entries: Vec<ClipboardEntry>, cx: &mut VisualTestContext) {
        cx.write_to_clipboard(ClipboardItem { entries });
        cx.simulate_keystrokes("cmd-v");
        cx.run_until_parked();
    }

    fn picture() -> ClipboardEntry {
        let mut png = std::io::Cursor::new(Vec::new());
        image::DynamicImage::new_rgb8(6, 4)
            .write_to(&mut png, image::ImageFormat::Png)
            .unwrap();
        ClipboardEntry::Image(Image::from_bytes(ImageFormat::Png, png.into_inner()))
    }

    fn draft(view: &Entity<ThreadView>, cx: &mut VisualTestContext) -> (String, Vec<String>) {
        view.read_with(cx, |view, cx| {
            let ready = |state: &State| matches!(state, State::Ready(_));
            assert!(view.attached.items.iter().all(|item| ready(&item.state)));
            (
                view.composer.read(cx).value().to_string(),
                view.attached
                    .items
                    .iter()
                    .map(|item| item.name.clone())
                    .collect(),
            )
        })
    }

    /// The messages in the thread: their text and what's attached.
    fn sent(view: &Entity<ThreadView>, cx: &mut VisualTestContext) -> Vec<(String, Vec<String>)> {
        view.read_with(cx, |view, cx| {
            let transcript = &view.thread.read(cx).transcript;
            transcript
                .items()
                .iter()
                .filter_map(|item| match item {
                    Item::User {
                        text, attachments, ..
                    } => Some((
                        text.clone(),
                        attachments.iter().map(|file| file.name.clone()).collect(),
                    )),
                    _ => None,
                })
                .collect()
        })
    }

    #[gpui_kit::test]
    fn pasting_attaches_pictures_and_files_and_types_text(cx: &mut TestAppContext) {
        let place = tempfile::tempdir().unwrap();
        let notes = place.path().join("notes.md");
        std::fs::write(&notes, "x").unwrap();
        let (view, cx) = open(cx);

        paste(ClipboardItem::new_string("Look at ".into()).entries, cx);
        assert_eq!(draft(&view, cx), ("Look at ".into(), vec![]));
        paste(vec![picture()], cx);
        // The Finder puts a copied file's name there as text.
        let files = || {
            vec![
                ClipboardEntry::ExternalPaths(ExternalPaths([notes.clone()].into_iter().collect())),
                ClipboardItem::new_string("notes.md".into())
                    .entries
                    .remove(0),
            ]
        };
        paste(files(), cx);
        // Once is enough.
        paste(files(), cx);
        let both = vec!["Pasted image".to_string(), "notes.md".into()];
        assert_eq!(draft(&view, cx), ("Look at ".into(), both.clone()));
        paste(ClipboardItem::new_string("this".into()).entries, cx);

        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert_eq!(sent(&view, cx), [("Look at this".to_string(), both)]);
        view.read_with(cx, |view, cx| {
            assert!(view.attached.is_empty());
            assert_eq!(view.composer.read(cx).value().trim(), "");
        });
    }

    #[gpui_kit::test]
    fn a_message_can_be_only_an_attachment(cx: &mut TestAppContext) {
        let (view, cx) = open(cx);
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert_eq!(sent(&view, cx), []);

        paste(vec![picture()], cx);
        paste(vec![picture()], cx);
        let first = view.read_with(cx, |view, _| view.attached.items[0].id);
        let copy = view.read_with(cx, |view, _| {
            let attachment = view.attached.items[0].attachment().unwrap();
            attachment.path.clone()
        });
        assert!(copy.is_file());
        view.update(cx, |view, cx| view.remove_attached(first, cx));
        assert!(!copy.exists(), "it isn't kept once it's removed");

        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        let only = vec!["Pasted image".to_string()];
        assert_eq!(sent(&view, cx), [(String::new(), only)]);
        view.read_with(cx, |view, cx| {
            assert_eq!(view.thread.read(cx).display_title(), "Pasted image");
        });
    }

    #[gpui_kit::test]
    fn a_message_waits_for_what_is_still_being_read(cx: &mut TestAppContext) {
        let place = tempfile::tempdir().unwrap();
        let notes = place.path().join("notes.md");
        std::fs::write(&notes, "x").unwrap();
        let (view, cx) = open(cx);
        // Enter comes before the file has been read.
        view.update_in(cx, |view, window, cx| {
            view.attach_files(vec![notes.clone()], window, cx);
            view.submit(window, cx);
            assert!(view.attached.send_when_ready);
        });
        cx.run_until_parked();
        assert_eq!(sent(&view, cx), [(String::new(), vec!["notes.md".into()])]);

        // One that can't be read stops it, and says so.
        view.update_in(cx, |view, window, cx| {
            let gone = place.path().join("gone.md");
            view.attach_files(vec![notes.clone(), gone], window, cx);
            view.submit(window, cx);
        });
        cx.run_until_parked();
        assert_eq!(sent(&view, cx).len(), 1);
        view.read_with(cx, |view, _| {
            assert_eq!(view.attached.problems, ["“gone.md” isn't there anymore."]);
            assert_eq!(view.attached.items.len(), 1);
        });

        // So does one that goes before it's sent.
        std::fs::remove_file(&notes).unwrap();
        view.update_in(cx, |view, window, cx| view.submit(window, cx));
        view.read_with(cx, |view, _| {
            assert!(matches!(view.attached.items[0].state, State::Failed(..)));
            assert_eq!(
                view.attached.problems,
                ["“notes.md” isn't there anymore. Remove it to send the message."]
            );
        });
    }

    #[gpui_kit::test]
    fn a_message_has_a_most_it_can_hold(cx: &mut TestAppContext) {
        let place = tempfile::tempdir().unwrap();
        let files: Vec<_> = (0..23)
            .map(|n| {
                let path = place.path().join(format!("{n}.txt"));
                std::fs::write(&path, "x").unwrap();
                path
            })
            .collect();
        let (view, cx) = open(cx);
        view.update_in(cx, |view, window, cx| view.attach_files(files, window, cx));
        cx.run_until_parked();
        view.read_with(cx, |view, _| {
            assert_eq!(view.attached.items.len(), 20);
            assert_eq!(
                view.attached.problems,
                ["A message can have up to 20 attachments, so 3 were left out."]
            );
        });
    }

    #[test]
    fn pictures_show_whole_and_no_larger_than_they_are() {
        assert_eq!(shown_size(2000, 1000, 220.), (352., 176.));
        assert_eq!(shown_size(1000, 2000, 220.), (110., 220.));
        assert_eq!(shown_size(100, 80, 220.), (100., 80.));
        // There's always something to see and click.
        assert_eq!(shown_size(2000, 10, 120.), (192., 44.));
        assert_eq!(shown_size(1, 1, 120.), (44., 44.));
        assert_eq!(shown_size(0, 0, 120.), (44., 44.));
    }
}

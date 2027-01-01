//! What the CTO knows: the list, and the one that's selected with the part
//! of the graph around it.

use gpui_kit::component::tooltip::Tooltip;

use super::*;

const PICTURE_HEIGHT: f32 = 250.;
/// Boxes side by side, at least: smaller ones, but more of them in view.
const MIN_COLUMNS: usize = 3;
/// How much of its evidence a record shows.
const MAX_EVIDENCE: usize = 8;

impl CtoView {
    pub(super) fn start_editing(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(record) = self
            .selected
            .and_then(|id| self.cto.read(cx).known().get(id).cloned())
        else {
            return;
        };
        self.title
            .update(cx, |input, cx| input.set_value(record.title, window, cx));
        self.choice
            .update(cx, |input, cx| input.set_value(record.choice, window, cx));
        self.why
            .update(cx, |input, cx| input.set_value(record.why, window, cx));
        self.editing = true;
        self.problem = None;
        cx.notify();
    }

    fn save_edit(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.selected else {
            return;
        };
        let title = self.title.read(cx).value().to_string();
        let choice = self.choice.read(cx).value().to_string();
        let why = self.why.read(cx).value().to_string();
        let saved = self
            .cto
            .update(cx, |cto, cx| cto.edit(id, &title, &choice, &why, cx));
        self.problem = saved.err();
        self.editing = self.problem.is_some();
        cx.notify();
    }

    pub(super) fn render_records(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let side = self
            .selected
            .and_then(|id| self.cto.read(cx).known().get(id).cloned())
            .map(|record| self.render_side(&record, cx));
        let cto = self.cto.read(cx);
        let known = cto.known();
        let to_settle = known.conflicts().len();
        let empty = if known.is_empty() {
            match cto.stage() {
                Stage::Ready => "Nothing worth keeping was found.",
                _ => "What's learned shows here as it goes.",
            }
        } else {
            "Nothing matches."
        };
        let listed: Vec<Record> = self
            .listed
            .iter()
            .filter_map(|id| known.get(*id).cloned())
            .collect();
        let rows: Vec<AnyElement> = listed
            .iter()
            .map(|record| self.render_row(record, cx))
            .collect();
        let filter = |show: Show, label: String, cx: &mut Context<Self>| {
            let on = self.show == show;
            Button::new(SharedString::from(format!("cto-show-{show:?}")))
                .label(label)
                .ghost()
                .xsmall()
                .when(on, |button| button.bg(palette::selected()))
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    this.show = show;
                    this.refresh(cx);
                }))
        };
        let list = v_flex()
            .flex_1()
            .min_w(px(280.))
            .h_full()
            .child(
                v_flex()
                    .flex_shrink_0()
                    .gap_2()
                    .px_4()
                    .py_3()
                    .child(framed(Input::new(&self.search).appearance(false)))
                    .child(
                        h_flex()
                            .gap_1()
                            .child(filter(Show::All, "All".into(), cx))
                            .child(filter(Show::Principles, "Principles".into(), cx))
                            .child(filter(Show::Decisions, "Decisions".into(), cx))
                            .when(to_settle > 0 || self.show == Show::Conflicts, |row| {
                                row.child(filter(
                                    Show::Conflicts,
                                    format!("To settle · {to_settle}"),
                                    cx,
                                ))
                            }),
                    ),
            )
            .child(
                v_flex()
                    .id("cto-records")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .px_4()
                    .pb_4()
                    .gap_1p5()
                    .when(rows.is_empty(), |list| list.child(small(empty)))
                    .children(rows),
            );
        h_flex()
            .flex_1()
            .min_h_0()
            .items_start()
            .child(list)
            .children(side)
            .into_any_element()
    }

    fn render_row(&self, record: &Record, cx: &mut Context<Self>) -> AnyElement {
        let known = self.cto.read(cx).known();
        let id = record.id;
        let active = known.is_active(id);
        let conflicts = known.conflicts().iter().any(|(a, b)| *a == id || *b == id);
        let mut about = vec![match &record.project {
            Some(project) => name_of(project),
            None => "Principle".into(),
        }];
        about.push(weight(record));
        about.push(ago(record.at));
        if !active {
            about.push("replaced".into());
        }
        let selected = self.selected == Some(id);
        v_flex()
            .id(("cto-record", id as usize))
            .flex_shrink_0()
            .gap_0p5()
            .px_3()
            .py_2()
            .rounded_lg()
            .border_1()
            .border_color(if selected {
                palette::accent().opacity(0.6)
            } else {
                palette::hairline()
            })
            .bg(palette::panel())
            .when(!active, |row| row.opacity(0.55))
            .hover(|style| style.bg(palette::hover()))
            .cursor_pointer()
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.select(id, cx)))
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        icon(kind_icon(record.kind))
                            .with_size(px(13.))
                            .text_color(kind_color(record.kind)),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_sm()
                            .text_color(palette::text())
                            .child(record.title.clone()),
                    )
                    .when(conflicts, |row| {
                        row.child(
                            div()
                                .flex_shrink_0()
                                .size(px(7.))
                                .rounded_full()
                                .bg(palette::attention()),
                        )
                    }),
            )
            .child(
                div()
                    .truncate()
                    .text_xs()
                    .text_color(palette::muted())
                    .child(record.choice.clone()),
            )
            .child(
                div()
                    .truncate()
                    .text_xs()
                    .text_color(palette::subtle())
                    .child(about.join(" · ")),
            )
            .into_any_element()
    }

    fn render_side(&mut self, record: &Record, cx: &mut Context<Self>) -> AnyElement {
        let picture = self.render_picture(record.id, cx);
        let body = if self.editing {
            self.render_form(cx)
        } else {
            self.render_detail(record, cx)
        };
        v_flex()
            .debug_selector(|| "cto-side".into())
            .flex_shrink_0()
            .w(px(SIDE_WIDTH))
            .h_full()
            .border_l_1()
            .border_color(palette::hairline())
            .bg(palette::panel())
            .child(
                h_flex()
                    .flex_shrink_0()
                    .gap_2()
                    .pl_4()
                    .pr_2()
                    .py_2()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_sm()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(palette::text())
                            .child(record.title.clone()),
                    )
                    .child(
                        Button::new("cto-side-close")
                            .icon(Icon::new(IconName::Close))
                            .ghost()
                            .small()
                            .tooltip("Close (Esc)")
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                this.editing = false;
                                this.selected = None;
                                cx.notify();
                            })),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_shrink_0()
                    .h(px(PICTURE_HEIGHT))
                    .mx_4()
                    .rounded_lg()
                    .border_1()
                    .border_color(palette::hairline())
                    .bg(palette::base())
                    .overflow_hidden()
                    .child(picture),
            )
            .child(
                div()
                    .id("cto-side-body")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .px_4()
                    .py_4()
                    .child(body),
            )
            .into_any_element()
    }

    fn render_detail(&self, record: &Record, cx: &mut Context<Self>) -> AnyElement {
        let cto = self.cto.read(cx);
        let known = cto.known();
        let id = record.id;
        let part = |name: &'static str, text: String| {
            v_flex()
                .gap_1()
                .child(heading(name))
                .child(div().text_sm().text_color(palette::text()).child(text))
        };
        let conflicts: Vec<(u32, String)> = known
            .conflicts()
            .into_iter()
            .filter_map(|(a, b)| match id {
                _ if id == a => Some(b),
                _ if id == b => Some(a),
                _ => None,
            })
            .filter_map(|other| Some((other, known.get(other)?.choice.clone())))
            .collect();
        let replaced = known
            .replaced_by(id)
            .and_then(|by| Some((by, known.get(by)?.title.clone())));
        let evidence: Vec<&Moment> = record
            .evidence
            .iter()
            .filter_map(|id| cto.moment(id))
            .collect();
        let more = evidence.len().saturating_sub(MAX_EVIDENCE);
        let holds = match (&record.project, record.kind) {
            (Some(project), _) => format!("In {}", name_of(project)),
            (None, _) => "In every project".into(),
        };
        v_flex()
            .gap_4()
            .children(conflicts.into_iter().map(|(other, choice)| {
                v_flex()
                    .gap_2()
                    .p_3()
                    .rounded_lg()
                    .bg(palette::attention().opacity(0.08))
                    .child(
                        div()
                            .text_xs()
                            .text_color(palette::attention())
                            .child("This doesn't go with something else you chose. Which holds?"),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(palette::text())
                            .child(format!("The other: {choice}")),
                    )
                    .child(
                        h_flex()
                            .gap_2()
                            .child(
                                Button::new(("cto-keep-this", other as usize))
                                    .label("This one")
                                    .outline()
                                    .xsmall()
                                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                        this.cto.update(cx, |cto, cx| cto.settle(id, other, cx))
                                    })),
                            )
                            .child(
                                Button::new(("cto-keep-other", other as usize))
                                    .label("The other")
                                    .outline()
                                    .xsmall()
                                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                        this.cto.update(cx, |cto, cx| cto.settle(other, id, cx));
                                        this.select(other, cx);
                                    })),
                            )
                            .child(
                                Button::new(("cto-keep-both", other as usize))
                                    .label("Both")
                                    .outline()
                                    .xsmall()
                                    .tooltip("Each holds in its own case")
                                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                        this.cto.update(cx, |cto, cx| cto.both_hold(id, other, cx))
                                    })),
                            )
                            .child(
                                Button::new(("cto-look-other", other as usize))
                                    .label("Look at it")
                                    .ghost()
                                    .xsmall()
                                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                        this.select(other, cx)
                                    })),
                            ),
                    )
            }))
            .children(replaced.map(|(by, title)| {
                h_flex()
                    .gap_2()
                    .text_xs()
                    .text_color(palette::subtle())
                    .child("You changed your mind since:")
                    .child(
                        Button::new("cto-replaced-by")
                            .label(arch_canvas::clip(&title, 40))
                            .outline()
                            .xsmall()
                            .on_click(
                                cx.listener(move |this, _: &ClickEvent, _, cx| this.select(by, cx)),
                            ),
                    )
            }))
            .child(part(
                match record.kind {
                    Kind::Decision => "What you chose",
                    Kind::Principle => "How you like it",
                },
                record.choice.clone(),
            ))
            .when(!record.why.is_empty(), |list| {
                list.child(part("Why", record.why.clone()))
            })
            .child(part("Where it holds", holds))
            .child(
                v_flex()
                    .gap_1p5()
                    .child(heading(if record.by_human && evidence.is_empty() {
                        "You wrote this".to_string()
                    } else {
                        format!("From {}", count(record.evidence.len(), "moment"))
                    }))
                    .children(evidence.into_iter().take(MAX_EVIDENCE).map(|moment| {
                        v_flex()
                            .gap_0p5()
                            .pl_2p5()
                            .border_l_2()
                            .border_color(palette::hairline())
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(palette::muted())
                                    .child(moment.in_a_line()),
                            )
                            .child(small(format!(
                                "{} · {} · {}",
                                moment.from.label(),
                                name_of(&moment.project),
                                ago(moment.at)
                            )))
                    }))
                    .when(more > 0, |list| {
                        list.child(small(format!("and {more} more")))
                    }),
            )
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        Button::new("cto-edit")
                            .label("Edit")
                            .icon(Icon::new(IconName::Pencil))
                            .outline()
                            .small()
                            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                this.start_editing(window, cx)
                            })),
                    )
                    .child(
                        Button::new("cto-remove")
                            .label("Remove")
                            .icon(Icon::new(IconName::Trash))
                            .ghost()
                            .small()
                            .tooltip("It won't be learned from the same moments again")
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                this.cto.update(cx, |cto, cx| cto.remove(id, cx))
                            })),
                    ),
            )
            .into_any_element()
    }

    fn render_form(&self, cx: &mut Context<Self>) -> AnyElement {
        let field = |name: &'static str, field: AnyElement| {
            v_flex().gap_1p5().child(heading(name)).child(framed(field))
        };
        v_flex()
            .gap_4()
            .child(field(
                "Title",
                Input::new(&self.title).appearance(false).into_any_element(),
            ))
            .child(field(
                "What holds",
                Textarea::new(&self.choice)
                    .appearance(false)
                    .into_any_element(),
            ))
            .child(field(
                "Why",
                Textarea::new(&self.why)
                    .appearance(false)
                    .into_any_element(),
            ))
            .children(self.problem.as_ref().map(|problem| {
                div()
                    .text_xs()
                    .text_color(palette::danger())
                    .child(problem.clone())
            }))
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        Button::new("cto-save")
                            .label("Save")
                            .primary()
                            .small()
                            .on_click(
                                cx.listener(|this, _: &ClickEvent, _, cx| this.save_edit(cx)),
                            ),
                    )
                    .child(
                        Button::new("cto-cancel")
                            .label("Cancel")
                            .ghost()
                            .small()
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                this.editing = false;
                                this.problem = None;
                                cx.notify();
                            })),
                    ),
            )
            .child(small(
                "Your own wording counts most: nothing learned later replaces it.",
            ))
            .into_any_element()
    }

    /// The selected record with what it's linked to and about.
    fn render_picture(&mut self, id: u32, cx: &mut Context<Self>) -> AnyElement {
        let columns = self.stage.columns().max(MIN_COLUMNS);
        let known = self.cto.read(cx).known();
        let fresh = self
            .picture
            .as_ref()
            .is_some_and(|picture| picture.record == id && picture.columns == columns);
        if !fresh {
            let Some(around) = known.around(id) else {
                return div().into_any_element();
            };
            let layout = arch::layout(&around.view, columns);
            self.stage.show(&layout, None);
            self.picture = Some(Picture {
                record: id,
                columns,
                around,
                layout,
            });
        }
        let Some(picture) = &self.picture else {
            return div().into_any_element();
        };
        let camera = self.stage.camera();
        let z = camera.zoom;
        let arrows = picture
            .around
            .view
            .edges
            .iter()
            .zip(&picture.layout.edges)
            .map(|(edge, route)| Arrow {
                points: route.points.clone(),
                color: if edge.labels.is_empty() {
                    palette::subtle().opacity(0.35)
                } else {
                    palette::accent().opacity(0.8)
                },
                width: if edge.labels.is_empty() { 1. } else { 1.5 },
                // What something is about, not how it relates.
                dashed: edge.labels.is_empty(),
            })
            .collect();
        let captions = picture
            .around
            .view
            .edges
            .iter()
            .zip(&picture.layout.edges)
            .filter_map(|(edge, route)| {
                let caption = edge.caption();
                let rect = route.label.filter(|_| !caption.is_empty())?;
                Some(
                    arch_canvas::placed(rect, camera)
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded_sm()
                        .bg(palette::base())
                        .text_size(px(10. * z))
                        .text_color(palette::subtle())
                        .whitespace_nowrap()
                        .child(caption)
                        .into_any_element(),
                )
            });
        let known = self.cto.read(cx).known();
        let boxes: Vec<AnyElement> = picture
            .around
            .nodes
            .iter()
            .zip(&picture.layout.nodes)
            .enumerate()
            .map(|(at, (near, rect))| {
                let (name, about, mark, color, target) = match near {
                    Near::Record(other) => {
                        let record = known.get(*other);
                        let kind = record.map_or(Kind::Decision, |record| record.kind);
                        let about = match (record.and_then(|r| r.project.as_ref()), kind) {
                            _ if !known.is_active(*other) => "Replaced".to_string(),
                            (Some(project), _) => name_of(project),
                            (None, _) => "Principle".into(),
                        };
                        (
                            record.map_or(String::new(), |record| record.title.clone()),
                            about,
                            kind_icon(kind),
                            kind_color(kind),
                            Some(*other).filter(|other| *other != id),
                        )
                    }
                    Near::Topic(topic) => (
                        topic.clone(),
                        "Topic".into(),
                        IconName::Circle,
                        palette::subtle(),
                        None,
                    ),
                };
                let itself = *near == Near::Record(id);
                let is_record = matches!(near, Near::Record(_));
                let full_name = SharedString::from(name.clone());
                arch_canvas::placed(*rect, camera)
                    .id(("cto-near", at))
                    .flex()
                    .flex_col()
                    .justify_center()
                    .px(px(8. * z))
                    .rounded(px(7. * z))
                    .border_1()
                    .border_color(if itself {
                        palette::accent()
                    } else {
                        palette::subtle().opacity(0.3)
                    })
                    .bg(if is_record {
                        palette::panel_raised()
                    } else {
                        palette::panel()
                    })
                    .child(
                        h_flex()
                            .gap(px(5. * z))
                            .text_size(px(12. * z))
                            .line_height(px(16. * z))
                            .text_color(palette::text())
                            .child(
                                Icon::new(mark)
                                    .size(px(12. * z))
                                    .flex_shrink_0()
                                    .text_color(color),
                            )
                            .child(div().flex_1().min_w_0().truncate().child(name)),
                    )
                    .child(
                        div()
                            .truncate()
                            .text_size(px(10. * z))
                            .line_height(px(14. * z))
                            .text_color(palette::subtle())
                            .child(about),
                    )
                    .when_some(target, |node, target| {
                        node.tooltip(move |window, cx| {
                            Tooltip::new(full_name.clone()).build(window, cx)
                        })
                        .cursor_pointer()
                        .hover(|style| style.bg(palette::selected()))
                        .on_click(cx.listener(
                            move |this, _: &ClickEvent, _, cx| {
                                cx.stop_propagation();
                                if !this.stage.was_dragged() {
                                    this.select(target, cx);
                                }
                            },
                        ))
                    })
                    .into_any_element()
            })
            .collect();
        let on_top = captions.chain(boxes).collect();
        arch_canvas::stage(
            "cto-graph",
            |view: &mut Self| &mut view.stage,
            &self.stage,
            arrows,
            on_top,
            cx,
        )
        .into_any_element()
    }
}

fn kind_icon(kind: Kind) -> IconName {
    match kind {
        Kind::Principle => IconName::Compass,
        Kind::Decision => IconName::CircleCheck,
    }
}

fn kind_color(kind: Kind) -> Hsla {
    match kind {
        Kind::Principle => palette::accent(),
        Kind::Decision => palette::running(),
    }
}

fn weight(record: &Record) -> String {
    match (record.by_human, record.evidence.len()) {
        (true, _) => "your words".into(),
        (false, 1) => "shown once".into(),
        (false, times) => format!("shown {times} times"),
    }
}

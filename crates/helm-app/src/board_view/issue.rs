//! One issue beside the columns: what it asks for, what it needs from the
//! human, and its changes once it's finished.

use gpui_kit::component::text::TextView;
use helm_core::board::Question;

use crate::boards::listed;

use super::*;

impl BoardView {
    /// Reads the selected issue's changes once it's finished, and forgets
    /// them when it isn't any more, as they'll be others next time.
    pub(super) fn follow(&mut self, cx: &mut Context<Self>) {
        let selected = match self.side {
            Some(Side::Issue(number)) => Some(number),
            _ => None,
        };
        let finished = selected.filter(|number| {
            self.board(cx).and_then(|board| board.stage(*number)) == Some(Stage::Review)
        });
        let Some(number) = finished else {
            // While it's merged, what was looked at stays in view.
            let merging = selected.is_some_and(|number| {
                self.board(cx).and_then(|board| board.stage(number)) == Some(Stage::Merging)
            });
            if !merging {
                self.changes = None;
                self.reading = None;
            }
            return;
        };
        if self.reading.is_some()
            || self
                .changes
                .as_ref()
                .is_some_and(|changes| changes.issue == number)
        {
            return;
        }
        self.changes = None;
        let Some(place) = self
            .board(cx)
            .and_then(|board| board.issue(number)?.1.place.clone())
        else {
            return;
        };
        let root = self.root.clone();
        self.reading = Some(cx.spawn(async move |this, cx| {
            let state = cx
                .background_executor()
                .spawn(async move {
                    let repo = helm_git::Repo::discover(&root)
                        .ok_or("The project's folder isn't a git repository any more.")?;
                    let worktree = helm_git::Repo::discover(&place.worktree);
                    let read = || {
                        let incoming = repo.incoming(&place.branch, worktree.as_ref())?;
                        let files = repo.incoming_files(&incoming)?;
                        Ok::<_, helm_git::Error>((incoming, files))
                    };
                    let (incoming, files) = read().map_err(|error| error.to_string())?;
                    Ok(ReadChanges {
                        snapshot: WorkSnapshot {
                            base: incoming.base,
                            tree: incoming.tree,
                        },
                        files,
                        open: HashMap::new(),
                    })
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.reading = None;
                this.changes = Some(Changes {
                    issue: number,
                    state,
                });
                // Another may have been picked meanwhile.
                this.follow(cx);
                cx.notify();
            });
        }));
    }

    fn toggle_file(&mut self, file: FileChange, cx: &mut Context<Self>) {
        let Some(Changes {
            state: Ok(changes), ..
        }) = &mut self.changes
        else {
            return;
        };
        let path = file.path.clone();
        if changes.open.remove(&path).is_some() {
            cx.notify();
            return;
        }
        changes.open.insert(path.clone(), None);
        let incoming = helm_git::Incoming {
            base: changes.snapshot.base.clone(),
            tree: changes.snapshot.tree.clone(),
        };
        let (root, tree) = (self.root.clone(), incoming.tree.clone());
        let task = cx.spawn(async move |this, cx| {
            let diff = cx
                .background_executor()
                .spawn(async move {
                    helm_git::Repo::discover(&root)
                        .ok_or_else(|| "The repository is gone.".to_string())
                        .and_then(|repo| {
                            repo.incoming_diff(&incoming, &file)
                                .map_err(|error| error.to_string())
                        })
                        .unwrap_or_else(|error| error)
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if let Some(Changes {
                    state: Ok(changes), ..
                }) = &mut this.changes
                    && changes.snapshot.tree == tree
                    && let Some(open) = changes.open.get_mut(&path)
                {
                    *open = Some(diff);
                    cx.notify();
                }
            });
        });
        self._tasks.push(task);
        cx.notify();
    }

    /// Changes the selected issue, then clears what was typed about it.
    fn act<T>(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        act: impl FnOnce(&mut Board, &str) -> Result<(T, Vec<BoardEffect>), String>,
    ) {
        let said = self.say.read(cx).value().to_string();
        let project = self.project;
        let done = self.boards.update(cx, |boards, cx| {
            boards.change(project, cx, |board| match act(board, &said) {
                Ok((_, effects)) => (Ok(()), effects),
                Err(error) => (Err(error), Vec::new()),
            })
        });
        match done {
            Some(Ok(())) => {
                self.problem = None;
                self.say.update(cx, |say, cx| say.set_value("", window, cx));
            }
            Some(Err(problem)) => self.problem = Some(problem),
            None => {}
        }
        cx.notify();
    }

    pub(super) fn render_issue(
        &self,
        board: &Board,
        number: u32,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let (Some((issue, work)), Some(stage)) = (board.issue(number), board.stage(number)) else {
            return self.side_frame(format!("T{number}"), small("It's gone."), cx);
        };
        let mut body = v_flex().gap_4().child(
            div()
                .text_base()
                .font_weight(FontWeight::MEDIUM)
                .text_color(palette::text())
                .child(issue.title.clone()),
        );
        // What it needs comes first.
        for question in work.questions.iter().filter(|question| question.is_open()) {
            body = body.child(self.render_question(number, question, cx));
        }
        if let Some(thread) = self.boards.read(cx).thread(self.project, number) {
            for (request, _) in thread.read(cx).pending_requests() {
                body = body.child(render_approval(&thread, &request, cx));
            }
        }
        if stage == Stage::Stuck {
            body = body.child(self.render_stuck(number, work, cx));
        }
        if matches!(stage, Stage::Review | Stage::Merging) {
            body = body.child(self.render_review(issue, work, &stage, cx));
        }
        body = body
            .children(self.render_problem())
            .child(self.render_actions(board, issue, work, &stage, cx));
        if let Some(pick) = &work.agent {
            body = body.child(
                v_flex().gap_1p5().child(heading("Runs on")).child(
                    div()
                        .text_sm()
                        .text_color(palette::muted())
                        .child(boards::runs_on(pick, cx)),
                ),
            );
        }
        if !issue.detail.is_empty() {
            body =
                body.child(
                    v_flex()
                        .gap_1p5()
                        .child(heading(match &work.source {
                            Source::GitHub { author, .. } => format!("From GitHub, by {author}"),
                            _ => "Detail".into(),
                        }))
                        .child(div().text_sm().text_color(palette::muted()).child(
                            TextView::markdown(
                                SharedString::from(format!("issue-detail-{number}")),
                                issue.detail.clone(),
                            ),
                        )),
                );
        }
        if stage == Stage::Done
            && let Some(summary) = &issue.summary
        {
            body = body.child(self.render_summary(number, summary, work));
        }
        if let Some(rulings) = &self.rulings
            && !rulings.read(cx).is_empty(cx)
        {
            body = body.child(
                v_flex()
                    .gap_1p5()
                    .child(heading("Decided for you"))
                    .child(rulings.clone()),
            );
        }
        body = body.children(render_history(issue, work));
        self.side_frame(boards::stands(work, &stage, cx), body, cx)
    }

    fn render_question(
        &self,
        number: u32,
        question: &Question,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let id = question.id;
        let answer = move |this: &mut Self,
                           choice: Option<usize>,
                           window: &mut Window,
                           cx: &mut Context<Self>| {
            let said = this.say.read(cx).value().to_string();
            let project = this.project;
            let answered = this.boards.update(cx, |boards, cx| {
                boards.answer(project, number, id, choice, &said, cx)
            });
            this.problem = answered.err();
            if this.problem.is_none() {
                this.say.update(cx, |say, cx| say.set_value("", window, cx));
            }
            cx.notify();
        };
        let consult = question.consult.clone();
        let with_cto = question.is_with_cto();
        // Otherwise it was the human's from the start.
        let delegates = self.board(cx).is_some_and(|board| self.has_cto(board, cx));
        let lean = consult.as_ref().and_then(|consult| consult.lean);
        let options = question.options.iter().enumerate().map(|(at, option)| {
            v_flex()
                .id(("answer", id as usize * 8 + at))
                .debug_selector(move || format!("answer-{at}"))
                .w_full()
                .gap_0p5()
                .px_3()
                .py_2()
                .rounded_md()
                .border_1()
                .border_color(palette::hairline())
                .bg(palette::panel_raised())
                .cursor_pointer()
                .hover(|option| option.border_color(palette::accent().opacity(0.5)))
                .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                    answer(this, Some(at), window, cx)
                }))
                .child(
                    h_flex()
                        .gap_2()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_sm()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(palette::text())
                                .child(option.label.clone()),
                        )
                        .when(lean == Some(at), |row| {
                            row.child(
                                h_flex()
                                    .flex_shrink_0()
                                    .gap_1()
                                    .text_xs()
                                    .text_color(palette::accent())
                                    .child(icon(IconName::Compass).with_size(px(12.)))
                                    .child("What you'd likely pick"),
                            )
                        }),
                )
                .when(!option.detail.is_empty(), |el| {
                    el.child(small(option.detail.clone()))
                })
        });
        let typed = !self.say.read(cx).value().trim().is_empty();
        // Said once is enough when its agent says so, too.
        let left = consult.filter(|consult| {
            let same = question.hard_to_undo && consult.why == helm_core::cto::HARD_TO_UNDO;
            !consult.why.is_empty() && !same
        });
        let card = if with_cto { quiet() } else { needs_you() };
        card.child(
            div()
                .text_sm()
                .text_color(palette::text())
                .child(question.text.clone()),
        )
        .when(with_cto, |card| {
            card.child(small(
                "Checking what you'd decide. You can answer it yourself, too.",
            ))
        })
        .children(left.map(|consult| {
            small(if delegates {
                format!("Left to you: {}", consult.why)
            } else {
                consult.why
            })
        }))
        .when(question.hard_to_undo, |card| {
            card.child(small("Its agent says this would be hard to undo."))
        })
        .children(options)
        .child(framed(Textarea::new(&self.say).appearance(false)))
        .child(
            h_flex()
                .gap_2()
                .child(
                    Button::new(("answer-typed", id as usize))
                        .label("Answer with this")
                        .outline()
                        .small()
                        .disabled(!typed)
                        .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                            answer(this, None, window, cx)
                        })),
                )
                .child(hint("Or type first, and it goes with your pick.")),
        )
        .into_any_element()
    }

    fn render_stuck(&self, number: u32, work: &Work, cx: &mut Context<Self>) -> AnyElement {
        needs_you()
            .child(
                div()
                    .text_sm()
                    .text_color(palette::text())
                    .child(work.stuck.clone().unwrap_or_default()),
            )
            .child(framed(Textarea::new(&self.say).appearance(false)))
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        Button::new("issue-unstick")
                            .label("Let it go on")
                            .primary()
                            .small()
                            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                                this.act(window, cx, |board, said| {
                                    Ok(((), board.unstick(number, said)))
                                })
                            })),
                    )
                    .child(hint("Say what to do, if that helps.")),
            )
            .into_any_element()
    }

    fn render_summary(&self, number: u32, summary: &str, work: &Work) -> Div {
        v_flex()
            .gap_1p5()
            .child(heading("What it did"))
            .child(
                div()
                    .text_sm()
                    .text_color(palette::text())
                    .child(TextView::markdown(
                        SharedString::from(format!("issue-summary-{number}")),
                        summary.to_string(),
                    )),
            )
            .when_some(work.tested.clone(), |el, tested| {
                el.child(heading("How it was checked")).child(
                    div()
                        .text_sm()
                        .text_color(palette::muted())
                        .child(TextView::markdown(
                            SharedString::from(format!("issue-tested-{number}")),
                            tested,
                        )),
                )
            })
    }

    fn render_review(
        &self,
        issue: &Issue,
        work: &Work,
        stage: &Stage,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let number = issue.number;
        let merging = *stage == Stage::Merging;
        let changes = self
            .changes
            .as_ref()
            .filter(|changes| changes.issue == number);
        let files = match changes.map(|changes| &changes.state) {
            None => small("Reading its changes…").into_any_element(),
            Some(Err(error)) => div()
                .text_xs()
                .text_color(palette::danger())
                .child(error.clone())
                .into_any_element(),
            Some(Ok(read)) if read.files.is_empty() => {
                small("It changed no files.").into_any_element()
            }
            Some(Ok(read)) => v_flex()
                .gap_1()
                .children(read.files.iter().enumerate().map(|(at, file)| {
                    let open = read.open.get(&file.path);
                    let (path, letter) = (file.path.clone(), letter(file));
                    let clicked = file.clone();
                    v_flex()
                        .gap_1()
                        .child(
                            h_flex()
                                .id(("changed", at))
                                .gap_2()
                                .px_1()
                                .py_0p5()
                                .rounded_sm()
                                .text_xs()
                                .cursor_pointer()
                                .hover(|row| row.bg(palette::hover()))
                                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                    this.toggle_file(clicked.clone(), cx)
                                }))
                                .child(
                                    icon(if open.is_some() {
                                        IconName::ChevronDown
                                    } else {
                                        IconName::ChevronRight
                                    })
                                    .with_size(px(12.))
                                    .text_color(palette::subtle()),
                                )
                                .child(div().text_color(letter.1).child(letter.0))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .text_color(palette::text())
                                        .child(path),
                                )
                                .when_some(file.staged_lines, |row, (added, removed)| {
                                    row.child(
                                        div()
                                            .text_color(palette::success())
                                            .child(format!("+{added}")),
                                    )
                                    .child(
                                        div()
                                            .text_color(palette::danger())
                                            .child(format!("−{removed}")),
                                    )
                                }),
                        )
                        .children(open.map(|diff| match diff {
                            Some(diff) => items::patch_block(diff, cx).into_any_element(),
                            None => small("Reading…").into_any_element(),
                        }))
                }))
                .into_any_element(),
        };
        let reviewed =
            changes.and_then(|changes| Some(changes.state.as_ref().ok()?.snapshot.clone()));
        let base = work
            .place
            .as_ref()
            .and_then(|place| place.base.clone())
            .unwrap_or_else(|| "your branch".into());
        // Two merges into one checkout would get in each other's way.
        let other = self.board(cx).is_some_and(|board| {
            let mut numbers = board.work.keys();
            numbers.any(|other| board.stage(*other) == Some(Stage::Merging))
        });
        let typed = !self.say.read(cx).value().trim().is_empty();
        let root = self.root.clone();
        v_flex()
            .gap_4()
            .children(work.looked.as_ref().map(|looked| {
                let (name, color, says) = if looked.good {
                    (
                        IconName::CircleCheck,
                        palette::success(),
                        "Reviewed for you: it looks good.",
                    )
                } else {
                    (IconName::Info, palette::attention(), "Left to you.")
                };
                h_flex()
                    .items_start()
                    .gap_2()
                    .child(
                        div()
                            .pt(px(3.))
                            .child(icon(name).with_size(px(14.)).text_color(color)),
                    )
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap_0p5()
                            .child(div().text_sm().text_color(palette::text()).child(says))
                            .when(!looked.why.is_empty(), |el| {
                                el.child(
                                    div()
                                        .text_sm()
                                        .text_color(palette::muted())
                                        .child(looked.why.clone()),
                                )
                            }),
                    )
            }))
            .when_some(work.merge_error.clone(), |el, error| {
                el.child(needs_you().child(div().text_sm().child(error)))
            })
            .children(
                issue
                    .summary
                    .as_ref()
                    .map(|summary| self.render_summary(number, summary, work)),
            )
            .child(v_flex().gap_1p5().child(heading("Changes")).child(files))
            .child(
                h_flex().child(
                    Button::new("issue-merge")
                        .label(if merging {
                            "Merging…".to_string()
                        } else {
                            format!("Merge into {base}")
                        })
                        .icon(Icon::new(IconName::GitMerge))
                        .primary()
                        .small()
                        .disabled(other || reviewed.is_none())
                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                            let Some(reviewed) = reviewed.clone() else {
                                return;
                            };
                            let (project, root) = (this.project, root.clone());
                            this.boards.update(cx, |boards, cx| {
                                boards.merge(project, number, root, reviewed, cx)
                            });
                        })),
                ),
            )
            .when(!merging, |el| {
                el.child(
                    v_flex()
                        .gap_1p5()
                        .child(heading("Or have it changed"))
                        .child(framed(Textarea::new(&self.say).appearance(false)))
                        .child(
                            h_flex().child(
                                Button::new("issue-send-back")
                                    .label("Send back")
                                    .outline()
                                    .small()
                                    .disabled(!typed)
                                    .on_click(cx.listener(
                                        move |this, _: &ClickEvent, window, cx| {
                                            let said = this.say.read(cx).value().to_string();
                                            let project = this.project;
                                            let sent = this.boards.update(cx, |boards, cx| {
                                                boards.send_back(project, number, &said, cx)
                                            });
                                            this.problem = sent.err();
                                            if this.problem.is_none() {
                                                this.say.update(cx, |say, cx| {
                                                    say.set_value("", window, cx)
                                                });
                                            }
                                            cx.notify();
                                        },
                                    )),
                            ),
                        ),
                )
            })
            .into_any_element()
    }

    fn render_actions(
        &self,
        board: &Board,
        issue: &Issue,
        work: &Work,
        stage: &Stage,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let number = issue.number;
        let mut buttons: Vec<Button> = Vec::new();
        let button =
            |id: &'static str, label: &'static str| Button::new(id).label(label).outline().small();
        if let Some(thread) = work.thread
            && self.boards.read(cx).thread(self.project, number).is_some()
        {
            buttons.push(button("issue-open", "Open thread").on_click(cx.listener(
                move |_, _: &ClickEvent, _, cx| cx.emit(BoardViewEvent::OpenThread(thread)),
            )));
        }
        let unstarted = issue.status == TaskStatus::Todo && work.thread.is_none();
        if unstarted {
            buttons.push(button("issue-edit", "Edit").on_click(cx.listener(
                move |this, _: &ClickEvent, window, cx| {
                    this.show(Some(Side::Write(Some(number))), window, cx)
                },
            )));
        }
        match stage {
            Stage::Later => buttons.push(button("issue-ready", "Put in line").on_click(
                cx.listener(move |this, _: &ClickEvent, window, cx| {
                    this.act(window, cx, |board, _| {
                        Ok(((), board.set_later(number, false)))
                    })
                }),
            )),
            Stage::Ready | Stage::Blocked(_) => {
                if board.column(Column::ToDo).first() != Some(&number) {
                    buttons.push(button("issue-top", "Do it next").on_click(cx.listener(
                        move |this, _: &ClickEvent, window, cx| {
                            this.act(window, cx, |board, _| {
                                board.move_to_top(number);
                                Ok(((), Vec::new()))
                            })
                        },
                    )));
                }
                buttons.push(button("issue-later", "Set aside").on_click(cx.listener(
                    move |this, _: &ClickEvent, window, cx| {
                        this.act(window, cx, |board, _| {
                            Ok(((), board.set_later(number, true)))
                        })
                    },
                )));
            }
            Stage::Working
            | Stage::Resuming
            | Stage::Asking
            | Stage::Updating
            | Stage::Checking => {
                buttons.push(
                    button("issue-stop", "Stop")
                        .tooltip("Stops its agent and sets it aside. What it did so far stays.")
                        .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                            this.act(window, cx, |board, _| {
                                Ok(((), board.stop(number, now_ms())))
                            })
                        })),
                );
            }
            _ => {}
        }
        if !matches!(stage, Stage::Done | Stage::Cancelled | Stage::Merging) {
            let waiting = board.waiting_for(number);
            let tip = match waiting.as_slice() {
                [] => "Takes it off the board. Its branch stays.".to_string(),
                waiting => format!(
                    "Takes it off the board. Its branch stays. {} won't wait for it anymore.",
                    listed(waiting)
                ),
            };
            buttons.push(
                Button::new("issue-cancel")
                    .label("Cancel issue")
                    .ghost()
                    .small()
                    .tooltip(tip)
                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                        this.act(window, cx, |board, _| {
                            Ok(((), board.cancel(number, now_ms())))
                        });
                        this.show(None, window, cx);
                    })),
            );
        }
        h_flex()
            .gap_1p5()
            .flex_wrap()
            .children(buttons)
            .into_any_element()
    }
}

/// A few words beside a button.
fn hint(text: &'static str) -> Div {
    small(text).flex_1().min_w_0()
}

/// Something its agent asks to do, to be allowed or not right here.
fn render_approval(
    thread: &Entity<ThreadModel>,
    request: &PermissionRequest,
    cx: &App,
) -> AnyElement {
    let id = request.request_id;
    let asked = thread
        .read(cx)
        .ask_note(id)
        .map(|(note, rules)| (note.to_string(), rules.to_vec()));
    let (note, rules) = asked.map_or((None, Vec::new()), |(note, rules)| (Some(note), rules));
    let answers = request
        .options
        .iter()
        // What's always allowed is up to the board's own list.
        .filter(|option| option.kind != PermissionKind::AllowAlways)
        .map(|option| {
            let (thread, chosen) = (thread.clone(), option.id.clone());
            let button = Button::new(SharedString::from(format!("approve-{id}-{}", option.id)))
                .label(option.name.clone())
                .small();
            let button = match option.kind {
                PermissionKind::AllowOnce => button.primary(),
                _ => button.ghost(),
            };
            button.on_click(move |_, _, cx| {
                let chosen = chosen.clone();
                thread.update(cx, |thread, cx| {
                    thread.respond_permission(id, Some(chosen), cx)
                });
            })
        })
        .collect::<Vec<_>>();
    needs_you()
        .child(
            div()
                .text_sm()
                .text_color(palette::text())
                .child(request.title.clone()),
        )
        .children(note.map(small))
        .child(
            h_flex()
                .gap_1p5()
                .flex_wrap()
                .children(answers)
                .children(allow_rule_button(thread, request, rules, cx)),
        )
        .into_any_element()
}

/// Notes and what was asked, oldest first.
fn render_history(issue: &Issue, work: &Work) -> Option<Div> {
    let lines = boards::history(issue, work);
    if lines.is_empty() {
        return None;
    }
    Some(
        v_flex()
            .gap_2()
            .child(heading("So far"))
            .children(lines.into_iter().map(|(at, by, text)| {
                v_flex()
                    .gap_0p5()
                    .child(small(format!("{by} · {}", ago(at))))
                    .child(div().text_sm().text_color(palette::muted()).child(text))
            })),
    )
}

/// A card for what moves along without the human.
fn quiet() -> Div {
    v_flex()
        .w_full()
        .gap_2()
        .p_3()
        .rounded_lg()
        .border_1()
        .border_color(palette::hairline())
}

/// A card for what only the human can move along.
fn needs_you() -> Div {
    v_flex()
        .w_full()
        .gap_2()
        .p_3()
        .rounded_lg()
        .border_1()
        .border_color(palette::attention().opacity(0.35))
        .bg(palette::attention().opacity(0.05))
}

fn letter(file: &FileChange) -> (String, Hsla) {
    let change = file.index.or(file.worktree);
    let letter = change.map_or('?', |change| change.letter());
    let color = match letter {
        'A' | '?' => palette::success(),
        'D' => palette::danger(),
        _ => palette::attention(),
    };
    (letter.to_string(), color)
}

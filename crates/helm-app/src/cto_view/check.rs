//! How the CTO did on questions the human had answered already.

use super::*;

impl CtoView {
    pub(super) fn render_check(&self, cx: &mut Context<Self>) -> AnyElement {
        let cto = self.cto.read(cx);
        let Some(score) = cto.score() else {
            let why = if cto.settings.checked {
                "There were too few answered questions for a check."
            } else {
                "Once what came before is learned, your latest questions are asked again. How the picks compare with yours shows here."
            };
            return page("cto-check", small(why));
        };
        let total = score.total();
        let tile = |label: &'static str, number: usize, color: Hsla| {
            v_flex()
                .flex_1()
                .gap_0p5()
                .px_3()
                .py_2p5()
                .rounded_lg()
                .border_1()
                .border_color(palette::hairline())
                .child(
                    div()
                        .text_xl()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(palette::text())
                        .child(number.to_string()),
                )
                .child(
                    h_flex()
                        .gap_1p5()
                        .text_xs()
                        .text_color(palette::muted())
                        .child(div().size(px(7.)).rounded_full().bg(color))
                        .child(label),
                )
        };
        let answered = match score.answered() {
            0 => "None of them were answered without you.".to_string(),
            answered => format!(
                "{answered} were answered without you, and {} of those match your pick.",
                score.agreed
            ),
        };
        let leaned = match (score.leaned, score.leaned_right) {
            (0, _) => String::new(),
            (leaned, right) => format!(
                " Of those left to you, {leaned} came with a likely pick, and {right} of these match."
            ),
        };
        let before = cto.settings.before.map(|[agreed, asked, wrong]| {
            format!(
                "The time before: {agreed} matched, {asked} were left to you, {wrong} didn't match."
            )
        });
        let over = cto.settings.checked;
        let mut tried: Vec<(Trial, Moment)> = cto
            .trials()
            .iter()
            .filter_map(|trial| Some((trial.clone(), cto.moment(&trial.moment)?.clone())))
            .collect();
        // What went wrong is what's worth looking at.
        tried.sort_by_key(|(trial, _)| match trial.outcome {
            Outcome::Wrong => 0,
            Outcome::Asked => 1,
            Outcome::Agreed => 2,
        });
        let cards: Vec<AnyElement> = tried
            .iter()
            .enumerate()
            .map(|(at, (trial, moment))| self.render_trial(at, trial, moment, cx))
            .collect();
        let body = v_flex()
            .gap_6()
            .child(
                v_flex()
                    .gap_3()
                    .child(
                        h_flex()
                            .gap_3()
                            .child(tile(
                                "Matched your pick",
                                score.agreed,
                                palette::success(),
                            ))
                            .child(tile("Left to you", score.asked, palette::subtle()))
                            .child(tile("Didn't match", score.wrong, palette::danger())),
                    )
                    .child(div().text_sm().text_color(palette::muted()).child(format!(
                        "{answered}{leaned} For comparison, always taking the first option an \
                         agent gives would match {} of {total}.",
                        score.first_option
                    )))
                    .children(before.map(small))
                    .when(over, |list| {
                        list.child(
                            h_flex()
                                .gap_3()
                                .child(
                                    Button::new("cto-check-again")
                                        .label("Check again")
                                        .icon(Icon::new(IconName::RefreshCw))
                                        .outline()
                                        .small()
                                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                            this.cto.update(cx, |cto, cx| cto.check_again(cx))
                                        })),
                                )
                                .child(div().flex_1().min_w_0().child(small(
                                    "Asks the same questions again, using only what was known before them. Worth it after choosing another model or updating Helm.",
                                ))),
                        )
                    }),
            )
            .child(self.render_at_work(cx))
            .child(v_flex().gap_2().children(cards));
        page("cto-check", body)
    }

    fn render_trial(
        &self,
        at: usize,
        trial: &Trial,
        moment: &Moment,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let What::Picked {
            question,
            options,
            said,
            ..
        } = &moment.what
        else {
            return div().into_any_element();
        };
        let mut yours = moment.picked().join(", ");
        if !said.is_empty() {
            if !yours.is_empty() {
                yours.push_str(". ");
            }
            yours.push_str(said);
        }
        let label = |option: Option<usize>| {
            option
                .and_then(|option| options.get(option))
                .map(|option| option.label.clone())
        };
        let its = label(trial.option).unwrap_or_else(|| match label(trial.lean) {
            Some(lean) => format!("Left to you, likely: {lean}"),
            None => "Left to you".into(),
        });
        let (color, name) = match trial.outcome {
            Outcome::Agreed => (palette::success(), "Same"),
            Outcome::Asked => (palette::subtle(), "Left to you"),
            Outcome::Wrong => (palette::danger(), "Different"),
        };
        let line = |who: &'static str, what: String| {
            h_flex()
                .items_start()
                .gap_2()
                .text_xs()
                .child(
                    div()
                        .flex_shrink_0()
                        .w(px(56.))
                        .text_color(palette::subtle())
                        .child(who),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_color(palette::text())
                        .child(what),
                )
        };
        // Those that are still there: a record can be removed since.
        let known = self.cto.read(cx).known();
        let records: Vec<(u32, String)> = trial
            .records
            .iter()
            .filter_map(|id| Some((*id, known.get(*id)?.title.clone())))
            .collect();
        v_flex()
            .gap_1p5()
            .px_3()
            .py_2p5()
            .rounded_lg()
            .border_1()
            .border_color(palette::hairline())
            .child(
                h_flex()
                    .gap_1p5()
                    .text_xs()
                    .text_color(palette::subtle())
                    .child(div().size(px(7.)).rounded_full().bg(color))
                    .child(name)
                    .child(format!(
                        "· {} · {}",
                        name_of(&moment.project),
                        ago(moment.at)
                    )),
            )
            .child(
                div()
                    .text_sm()
                    .text_color(palette::text())
                    .child(question.clone()),
            )
            .child(line("You", yours))
            .child(line("Delegate", its))
            .child(small(trial.why.clone()))
            .when(!records.is_empty(), |card| {
                card.child(
                    h_flex()
                        .gap_1()
                        .flex_wrap()
                        .children(records.into_iter().map(|(id, title)| {
                            Button::new(SharedString::from(format!("trial-{at}-{id}")))
                                .label(arch_canvas::clip(&title, 48))
                                .icon(Icon::new(IconName::Compass))
                                .outline()
                                .xsmall()
                                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                    this.select(id, cx)
                                }))
                        })),
                )
            })
            .into_any_element()
    }
}

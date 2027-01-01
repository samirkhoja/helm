//! Bringing in issues from GitHub, with its command line. Helm only reads
//! there.

use std::process::Command;

use helm_core::swarm::{MAX_DETAIL, MAX_TITLE};
use serde::Deserialize;

use super::*;

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct GitHubIssue {
    pub number: u64,
    pub title: String,
    #[serde(default)]
    pub body: String,
    pub url: String,
    pub author: Author,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct Author {
    #[serde(default)]
    pub login: String,
}

impl GitHubIssue {
    /// What the board keeps of it: a very long one is cut, with where the
    /// rest is.
    fn for_board(&self) -> (String, String, Source) {
        let title: String = self.title.chars().take(MAX_TITLE).collect();
        let mut detail = self.body.replace("\r\n", "\n").trim().to_string();
        if detail.len() > MAX_DETAIL {
            let rest = format!("\n\n(Cut here. The rest is at {}.)", self.url);
            let mut end = MAX_DETAIL - rest.len();
            while !detail.is_char_boundary(end) {
                end -= 1;
            }
            detail.truncate(end);
            detail.push_str(&rest);
        }
        let source = Source::GitHub {
            number: self.number,
            url: self.url.clone(),
            author: self.author.login.clone(),
        };
        (title, detail, source)
    }
}

/// The open issues of the repository at `root`.
fn open_issues(
    root: &std::path::Path,
    env: Vec<(String, String)>,
) -> Result<Vec<GitHubIssue>, String> {
    let output = Command::new(program("gh", &env))
        .args([
            "issue",
            "list",
            "--state",
            "open",
            "--limit",
            "100",
            "--json",
            "number,title,body,url,author",
        ])
        .current_dir(root)
        .env_clear()
        .envs(env)
        .env("GH_PROMPT_DISABLED", "1")
        .output()
        .map_err(|_| {
            "This uses GitHub's command line, gh, which isn't installed. Install it and sign in \
             with gh auth login."
                .to_string()
        })?;
    if !output.status.success() {
        let error = String::from_utf8_lossy(&output.stderr).trim().to_string();
        return Err(match error.is_empty() {
            true => "GitHub's command line, gh, didn't say why it failed.".into(),
            false => format!("GitHub's command line, gh, says: {error}"),
        });
    }
    serde_json::from_slice(&output.stdout)
        .map_err(|error| format!("Helm couldn't read what gh said: {error}"))
}

/// Where a program is on the environment's own path.
fn program(name: &str, env: &[(String, String)]) -> PathBuf {
    let path = env.iter().find(|(key, _)| key == "PATH");
    path.and_then(|(_, path)| {
        std::env::split_paths(path)
            .map(|folder| folder.join(name))
            .find(|file| file.is_file())
    })
    .unwrap_or_else(|| name.into())
}

impl BoardView {
    pub(super) fn load_import(&mut self, cx: &mut Context<Self>) {
        self.import = Import::Loading;
        self.picked.clear();
        let root = self.root.clone();
        let task = cx.spawn(async move |this, cx| {
            let env = app_state::environment(cx).await.vars;
            let loaded = cx
                .background_executor()
                .spawn(async move { open_issues(&root, env) })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.import = match loaded {
                    Ok(issues) => Import::Loaded(issues),
                    Err(error) => Import::Failed(error),
                };
                cx.notify();
            });
        });
        self._tasks.push(task);
    }

    fn import_picked(&mut self, later: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Import::Loaded(issues) = &self.import else {
            return;
        };
        let mut picked: Vec<GitHubIssue> = issues
            .iter()
            .filter(|issue| self.picked.contains(&issue.number))
            .cloned()
            .collect();
        // Oldest first, as they'd have been written.
        picked.sort_by_key(|issue| issue.number);
        let project = self.project;
        for issue in picked {
            let (title, detail, source) = issue.for_board();
            let added = self.boards.update(cx, |boards, cx| {
                boards.add(project, &title, &detail, source, &[], later, None, cx)
            });
            if let Err(error) = added {
                self.problem = Some(format!("#{}: {error}", issue.number));
                cx.notify();
                return;
            }
        }
        self.show(None, window, cx);
    }

    pub(super) fn render_import(&self, board: &Board, cx: &mut Context<Self>) -> AnyElement {
        let there: HashSet<u64> = board
            .work
            .values()
            .filter_map(|work| match &work.source {
                Source::GitHub { number, .. } => Some(*number),
                _ => None,
            })
            .collect();
        let count = self.picked.len();
        let body = match &self.import {
            Import::Loading => h_flex()
                .gap_2()
                .child(Spinner::new().with_size(px(14.)).color(palette::subtle()))
                .child(small("Reading this repository's open issues…"))
                .into_any_element(),
            Import::Failed(error) => v_flex()
                .gap_3()
                .child(
                    div()
                        .text_sm()
                        .text_color(palette::muted())
                        .child(error.clone()),
                )
                .child(
                    h_flex().child(
                        Button::new("import-again")
                            .label("Try again")
                            .outline()
                            .small()
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                this.load_import(cx);
                                cx.notify();
                            })),
                    ),
                )
                .into_any_element(),
            Import::Loaded(issues) if issues.is_empty() => {
                small("This repository has no open issues.").into_any_element()
            }
            Import::Loaded(issues) => v_flex()
                .gap_4()
                .child(small(
                    "Helm only reads from GitHub: it won't comment on or close these. Agents are \
                     told that others wrote them.",
                ))
                .child(v_flex().gap_2().children(issues.iter().map(|issue| {
                    let number = issue.number;
                    let here = there.contains(&number);
                    h_flex()
                        .items_start()
                        .gap_2()
                        .child(
                            Checkbox::new(("import", number as usize))
                                .checked(here || self.picked.contains(&number))
                                .disabled(here)
                                .on_click(cx.listener(move |this, on: &bool, _, cx| {
                                    if *on {
                                        this.picked.insert(number);
                                    } else {
                                        this.picked.remove(&number);
                                    }
                                    cx.notify();
                                })),
                        )
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .child(
                                    div()
                                        .text_sm()
                                        .text_color(if here {
                                            palette::subtle()
                                        } else {
                                            palette::text()
                                        })
                                        .child(issue.title.clone()),
                                )
                                .child(small(if here {
                                    format!("#{number} · on the board")
                                } else {
                                    format!("#{number} · {}", issue.author.login)
                                })),
                        )
                })))
                .children(self.render_problem())
                .child(
                    h_flex()
                        .gap_2()
                        .child(
                            Button::new("import-add")
                                .label(match count {
                                    0 | 1 => "Add to the board".to_string(),
                                    count => format!("Add {count} to the board"),
                                })
                                .primary()
                                .small()
                                .disabled(count == 0)
                                .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                    this.import_picked(false, window, cx)
                                })),
                        )
                        .child(
                            Button::new("import-later")
                                .label("Add, set aside")
                                .ghost()
                                .small()
                                .disabled(count == 0)
                                .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                    this.import_picked(true, window, cx)
                                })),
                        ),
                )
                .into_any_element(),
        };
        self.side_frame("Import from GitHub", body, cx)
    }
}

#[cfg(test)]
mod tests {
    use super::{GitHubIssue, MAX_DETAIL, MAX_TITLE};
    use helm_core::board::{Board, Source};

    #[test]
    fn reads_what_gh_prints() {
        let printed = r#"[{"author":{"id":"x","is_bot":false,"login":"octo","name":"O"},
            "body":"One\r\ntwo\r\n","number":7,"title":"Crash","url":"https://github.com/a/b/issues/7"}]"#;
        let issues: Vec<GitHubIssue> = serde_json::from_str(printed).unwrap();
        let (title, detail, source) = issues[0].for_board();
        assert_eq!((title.as_str(), detail.as_str()), ("Crash", "One\ntwo"));
        assert!(matches!(source, Source::GitHub { number: 7, author, .. } if author == "octo"));
    }

    #[test]
    fn a_very_long_issue_still_fits_the_board() {
        let issue = GitHubIssue {
            number: 1,
            title: "é".repeat(MAX_TITLE + 50),
            body: "é".repeat(MAX_DETAIL),
            url: "https://github.com/a/b/issues/1".into(),
            author: super::Author { login: "o".into() },
        };
        let (title, detail, source) = issue.for_board();
        assert!(detail.ends_with("The rest is at https://github.com/a/b/issues/1.)"));
        let mut board = Board::new(helm_core::ProjectId::new());
        assert!(board.add(&title, &detail, source, &[], false, 0).is_ok());
    }
}

//! What a paired phone sees of the workspace, and what it can do here.
//!
//! A phone gets the same lists and the same choices as this window: whoever
//! answers a request first wins, and the other side sees it answered. What it
//! can't do from there stays that way here: there are no paths, commands or
//! keys in these calls, only ids of things Helm already has.

use helm_core::PermissionKind;
use helm_core::swarm::{HUMAN, MergePolicy, Recipient, WorkSnapshot};
use helm_harness::{Availability, Harness};
use helm_remote::host::Call;
use helm_remote::sync::call_digest;
use helm_remote_proto as proto;
use helm_remote_proto::{
    Action, DiffSide, ErrorCode, GitFile, GitRoot, GitStatus, HarnessInfo, ModelInfo, Overview,
    PermissionInfo, ProjectInfo, RemoteError, Request, Response, Review, SwarmAgentInfo, SwarmInfo,
    SwarmSeat, ThreadInfo, ThreadState, WaitingItem, needs_signature,
};

use super::*;
use crate::app_state;
use crate::swarm_view::{AgentPick, MAX_AGENTS};
use crate::swarms::{MergePlace, is_work};

/// The longest message a phone can send an agent.
const MAX_PROMPT: usize = 256 * 1024;
/// Files listed in a folder's changes.
const MAX_FILES: usize = 1000;
/// The longest diff sent; a longer one is cut.
const MAX_DIFF: usize = 512 * 1024;

pub(super) type Reply = Result<Response, RemoteError>;

pub(super) fn done() -> Reply {
    Ok(Response::Done)
}

pub(super) fn invalid(message: &str) -> RemoteError {
    RemoteError::new(ErrorCode::Invalid, message)
}

pub(super) fn stale(message: &str) -> RemoteError {
    RemoteError::new(ErrorCode::Stale, message)
}

/// What a phone asks for, checked for size and content.
fn message_text(text: &str) -> Result<String, RemoteError> {
    let text = text.trim();
    if text.is_empty() {
        return Err(invalid("Write a message first."));
    }
    if text.len() > MAX_PROMPT {
        return Err(invalid("That message is too long."));
    }
    Ok(text.to_string())
}

fn thread_info(thread: &ThreadModel) -> ThreadInfo {
    ThreadInfo {
        id: thread.id,
        project: thread.project_id,
        title: thread.display_title().to_string(),
        harness: thread.harness.id.clone(),
        harness_name: thread.harness.name.clone(),
        status: thread.status,
        doing: doing(thread),
        turn_since: thread.turn_since(),
        unread: thread.unread,
        updated_at: now_ms() - thread.last_activity.elapsed().as_millis() as i64,
        swarm: thread.membership.as_ref().map(|membership| SwarmSeat {
            swarm: membership.swarm,
            handle: membership.handle.clone(),
            role: membership.role,
        }),
        issue: thread.issue.map(|seat| seat.number),
    }
}

/// What an agent that's running is doing, in a few words.
fn doing(thread: &ThreadModel) -> Option<String> {
    if thread.status != ThreadStatus::Running {
        return None;
    }
    step_text(thread.transcript.items().last()?)
}

fn step_text(item: &helm_core::Item) -> Option<String> {
    match item {
        helm_core::Item::Tool(call) => {
            let title = call.title.trim().trim_matches('`');
            let title: Vec<&str> = title.split_whitespace().collect();
            let title = proto::clip(&title.join(" "), 120);
            Some(match (call.kind, title.is_empty()) {
                (kind, true) => kind.label().to_string(),
                (helm_core::ToolKind::Execute, _) => format!("Running {title}"),
                _ => title,
            })
        }
        helm_core::Item::Thought { .. } => Some("Thinking".into()),
        helm_core::Item::Agent { .. } => Some("Writing".into()),
        _ => None,
    }
}

/// A thread's state for a phone that follows it.
pub fn thread_state(thread: &ThreadModel, cx: &App) -> ThreadState {
    ThreadState {
        info: thread_info(thread),
        permissions: thread.permission_infos(),
        config: if thread.transcript.config.is_empty() {
            thread.config(cx).to_vec()
        } else {
            Vec::new()
        },
        queued: thread.queued_count() as u32,
        installing: thread.installing().map(str::to_string),
    }
}

impl Workspace {
    /// The thread with this id, for the phones that follow it.
    pub fn remote_thread(&self, id: ThreadId, cx: &App) -> Option<Entity<ThreadModel>> {
        self.thread(id, cx)
    }

    /// Remote access was turned off: threads stop keeping events for it.
    pub fn drop_feeds(&self, cx: &mut Context<Self>) {
        for project in &self.projects {
            for thread in &project.threads {
                thread.update(cx, |thread, _| thread.drop_feed());
            }
        }
    }

    /// Everything a phone's lists show.
    pub fn remote_overview(&self, cx: &App) -> Overview {
        let swarms = self.swarms.read(cx);
        Overview {
            projects: self
                .projects
                .iter()
                .map(|project| ProjectInfo {
                    id: project.id,
                    name: project.name.to_string(),
                    path: items::home_path(&project.root),
                })
                .collect(),
            threads: self
                .projects
                .iter()
                .flat_map(|project| project.threads.iter())
                .map(|thread| thread.read(cx))
                .filter(|thread| !thread.is_new())
                .map(thread_info)
                .collect(),
            swarms: self
                .projects
                .iter()
                .flat_map(|project| swarms.in_project(project.id))
                .map(|swarm| {
                    let counts = swarm.board.counts();
                    SwarmInfo {
                        id: swarm.id,
                        project: swarm.project,
                        title: swarm.title.clone(),
                        kind: swarm.kind,
                        state: swarm.state,
                        done: counts.done as u32,
                        total: counts.total() as u32,
                        agents: swarm
                            .agents
                            .iter()
                            .map(|agent| SwarmAgentInfo {
                                handle: agent.handle.clone(),
                                role: agent.role,
                                thread: agent.thread,
                                phase: agent.phase,
                            })
                            .collect(),
                    }
                })
                .collect(),
            waiting: self
                .waiting(cx)
                .into_iter()
                .filter_map(|waiting| self.waiting_item(waiting, cx))
                .collect(),
            boards: self.remote_boards(cx),
            delegate: Some(self.remote_delegate(cx)),
        }
    }

    fn waiting_item(&self, waiting: Waiting, cx: &App) -> Option<WaitingItem> {
        let swarms = self.swarms.read(cx);
        Some(match waiting {
            Waiting::PausedSwarm {
                swarm,
                title,
                reason,
            } => WaitingItem::PausedSwarm {
                swarm,
                title,
                reason,
            },
            Waiting::SignIn(thread) => {
                let thread = thread.read(cx);
                WaitingItem::SignIn {
                    thread: thread.id,
                    title: thread.display_title().to_string(),
                    harness: thread.harness.name.clone(),
                }
            }
            Waiting::Ask(ask) => WaitingItem::Permission(Box::new(
                ask.thread
                    .read(cx)
                    .permission_infos()
                    .into_iter()
                    .find(|info| info.request.request_id == ask.request.request_id)?,
            )),
            Waiting::Merge(swarm, request) => {
                let found = swarms.get(swarm)?;
                WaitingItem::Merge {
                    swarm,
                    title: found.title.clone(),
                    task: request.task,
                    task_title: found
                        .board
                        .get(request.task)
                        .map(|task| task.title.clone())
                        .unwrap_or_default(),
                    into: found
                        .integration
                        .as_ref()
                        .map(|integration| integration.branch.clone())
                        .unwrap_or_default(),
                    thread: swarms
                        .thread(swarm, &request.handle)
                        .map(|thread| thread.read(cx).id),
                    merging: swarms.is_merging(swarm, &request.handle),
                    handle: request.handle,
                }
            }
            Waiting::Message(swarm, message) => WaitingItem::Message {
                swarm,
                title: swarms.get(swarm)?.title.clone(),
                seq: message.seq,
                from: message.from,
                text: message.body,
                at: message.at,
            },
            // Phones see it on the board: older ones don't know what it is.
            Waiting::Issue(_) => return None,
        })
    }

    /// Does what a paired phone asks for. `device` is its name.
    pub fn remote_call(
        &mut self,
        call: Call,
        device: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Task<Reply> {
        let result = match call {
            Call::Request(request) => self.remote_request(request, device, window, cx),
            Call::Action(action) => self.remote_action(action, window, cx),
        };
        cx.notify();
        result.unwrap_or_else(|error| Task::ready(Err(error)))
    }

    fn remote_request(
        &mut self,
        request: Request,
        device: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<Task<Reply>, RemoteError> {
        Ok(Task::ready(match request {
            Request::Harnesses { project } => Ok(Response::Harnesses {
                harnesses: self.remote_harnesses(project, cx)?,
            }),
            Request::ToolCall { thread, id } => {
                let thread = self.found_thread(thread, cx)?;
                let call = thread.read(cx).transcript.tool_call(&id).cloned();
                call.map(|call| Response::ToolCall {
                    digest: call_digest(&call),
                    call,
                })
                .ok_or_else(|| RemoteError::gone("That tool call"))
            }
            Request::SendPrompt { thread, text } => {
                let (thread, text) = (self.found_thread(thread, cx)?, message_text(&text)?);
                let origin = helm_core::TurnOrigin::Remote {
                    device: device.to_string(),
                };
                thread.update(cx, |thread, cx| thread.send_with_origin(text, origin, cx));
                done()
            }
            Request::Cancel { thread } => {
                let thread = self.found_thread(thread, cx)?;
                thread.update(cx, |thread, cx| thread.cancel(cx));
                done()
            }
            Request::MarkRead { thread } => {
                let thread = self.found_thread(thread, cx)?;
                thread.update(cx, |thread, cx| thread.mark_read(cx));
                done()
            }
            Request::RejectPermission {
                thread,
                generation,
                request_id,
                option_id,
            } => {
                let thread = self.found_thread(thread, cx)?;
                thread
                    .update(cx, |thread, cx| {
                        thread.reject_permission(generation, request_id, option_id, cx)
                    })
                    .map(|()| Response::Done)
            }
            Request::SetConfig {
                thread,
                option_id,
                value,
            } => {
                self.remote_set_config(thread, option_id, value, false, cx)?;
                done()
            }
            Request::NewThread(new) => self.remote_new_thread(new, device, window, cx),
            Request::MergeReview { swarm, handle } => {
                let place = self.found_merge(swarm, &handle, None, cx)?;
                return Ok(cx.background_executor().spawn(async move {
                    let (repo, incoming) = place.incoming().map_err(git_error)?;
                    review(&repo, incoming)
                }));
            }
            Request::MergeDiff {
                swarm,
                handle,
                work,
                path,
            } => {
                let place = self.found_merge(swarm, &handle, None, cx)?;
                return Ok(cx.background_executor().spawn(async move {
                    // Only hashes this computer comes to itself reach git.
                    let (repo, incoming) = reviewed(&place, &work)?;
                    review_diff(&repo, &incoming, &path)
                }));
            }
            Request::DeclineMerge { swarm, handle } => {
                self.found_merge(swarm, &handle, None, cx)?;
                if self.swarms.read(cx).merge_started(swarm, &handle) {
                    return Err(stale("That merge has already started."));
                }
                self.swarms
                    .update(cx, |swarms, cx| swarms.decline_merge(swarm, &handle, cx));
                done()
            }
            Request::SwarmMessage { swarm, to, text } => {
                let text = message_text(&text)?;
                let to = match to {
                    None => Recipient::All,
                    Some(handle) => {
                        let swarms = self.swarms.read(cx);
                        let known = swarms
                            .get(swarm)
                            .is_some_and(|swarm| swarm.agent(&handle).is_some());
                        if !known || handle == HUMAN {
                            return Err(RemoteError::gone("That agent"));
                        }
                        Recipient::Agent(handle)
                    }
                };
                self.swarms
                    .update(cx, |swarms, cx| {
                        swarms.send_from_human(swarm, to, &text, cx)
                    })
                    .map(|()| Response::Done)
                    .map_err(RemoteError::failed)
            }
            Request::DismissMessage { swarm, seq } => {
                self.found_swarm(swarm, cx)?;
                self.swarms.update(cx, |swarms, cx| {
                    swarms.dismiss_human_message(swarm, seq, cx)
                });
                done()
            }
            Request::ResumeSwarm { swarm } => {
                self.found_swarm(swarm, cx)?;
                self.swarms
                    .update(cx, |swarms, cx| swarms.resume(swarm, cx));
                done()
            }
            Request::PauseSwarm { swarm } => {
                self.found_swarm(swarm, cx)?;
                self.swarms.update(cx, |swarms, cx| swarms.pause(swarm, cx));
                done()
            }
            Request::GitStatus { root } => {
                let root = self.git_folder(root, cx)?;
                return Ok(git_task(root, cx, |repo| {
                    Ok(Response::GitStatus {
                        status: git_status(repo)?,
                    })
                }));
            }
            Request::GitDiff { root, path, side } => {
                let root = self.git_folder(root, cx)?;
                return Ok(git_task(root, cx, move |repo| {
                    changed_paths(repo, std::slice::from_ref(&path))?;
                    let side = match side {
                        DiffSide::Staged => helm_git::DiffSide::Staged,
                        DiffSide::Unstaged => helm_git::DiffSide::Unstaged,
                        DiffSide::Untracked => helm_git::DiffSide::Untracked,
                    };
                    let patch = repo.file_diff(&path, side).map_err(git_error)?;
                    Ok(Response::Diff {
                        patch: short_patch(patch),
                    })
                }));
            }
            Request::FolderReview { root } => {
                let root = self.git_folder(root, cx)?;
                return Ok(git_task(root, cx, |repo| {
                    review(repo, repo.uncommitted().map_err(git_error)?)
                }));
            }
            Request::FolderDiff { root, work, path } => {
                let root = self.git_folder(root, cx)?;
                return Ok(git_task(root, cx, move |repo| {
                    // As above: the phone's hashes are only compared.
                    let now = repo.uncommitted().map_err(git_error)?;
                    if !is_work(&now, &work) {
                        return Err(stale(FILES_CHANGED));
                    }
                    review_diff(repo, &now, &path)
                }));
            }
            Request::Stage { root, paths } => {
                return self.git_change(root, cx, move |repo| {
                    changed_paths(repo, &paths)?;
                    repo.stage(&paths).map_err(git_error)?;
                    done()
                });
            }
            Request::Unstage { root, paths } => {
                return self.git_change(root, cx, move |repo| {
                    changed_paths(repo, &paths)?;
                    repo.unstage(&paths).map_err(git_error)?;
                    done()
                });
            }
            request @ (Request::OpenBoard { .. }
            | Request::Issue { .. }
            | Request::IssueReview { .. }
            | Request::IssueDiff { .. }
            | Request::AddIssue(_)
            | Request::EditIssue { .. }
            | Request::ChangeIssue { .. }
            | Request::AnswerQuestion { .. }
            | Request::StartBoard { .. }
            | Request::PauseBoard { .. }
            | Request::SetSeats { .. }
            | Request::RemoveCommand { .. }
            | Request::SwitchOff { .. }
            | Request::Rulings
            | Request::Overrule { .. }
            | Request::Records { .. }
            | Request::Record { .. }) => return self.remote_board_request(request, cx),
            // The connection's own business; see `crate::remote`.
            Request::Overview
            | Request::Subscribe { .. }
            | Request::Unsubscribe { .. }
            | Request::Signed(_) => Err(invalid("Helm can't do that here.")),
        }))
    }

    /// Does what the human signed on their phone, if it's still what they
    /// saw there.
    fn remote_action(
        &mut self,
        action: Action,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<Task<Reply>, RemoteError> {
        Ok(Task::ready(match action {
            Action::AllowPermission {
                thread,
                generation,
                request_id,
                option_id,
                title,
                call,
            } => {
                let thread = self.found_thread(thread, cx)?;
                let shown = (title.as_str(), call.as_deref());
                thread
                    .update(cx, |thread, cx| {
                        thread.allow_permission(generation, request_id, option_id, shown, cx)
                    })
                    .map(|()| Response::Done)
            }
            Action::SetConfig {
                thread,
                option_id,
                value,
            } => {
                self.remote_set_config(thread, option_id, value, true, cx)?;
                done()
            }
            Action::ApproveMerge {
                swarm,
                handle,
                task,
                work,
            } => {
                let place = self.found_merge(swarm, &handle, Some(task), cx)?;
                let reviewed_work = work.clone();
                // Checked here to tell the phone, and again when it merges.
                let check = cx
                    .background_executor()
                    .spawn(async move { reviewed(&place, &reviewed_work).map(drop) });
                return Ok(cx.spawn(async move |this, cx| {
                    check.await?;
                    this.update(cx, |this, cx| {
                        this.found_merge(swarm, &handle, Some(task), cx)?;
                        this.swarms.update(cx, |swarms, cx| {
                            swarms.approve_merge(swarm, &handle, Some(work), cx)
                        });
                        done()
                    })
                    .unwrap_or_else(|_| Err(RemoteError::failed("Helm's window is closed.")))
                }));
            }
            Action::Commit {
                root,
                message,
                tree,
            } => {
                let message = message_text(&message)?;
                return self.git_change(root, cx, move |repo| {
                    let hash = repo.commit_tree(&message, &tree).map_err(git_error)?;
                    Ok(Response::Message {
                        text: format!("Committed {hash}."),
                    })
                });
            }
            Action::CommitAll {
                root,
                message,
                work,
            } => {
                let message = message_text(&message)?;
                return self.git_change(root, cx, move |repo| {
                    let seen = helm_git::Incoming {
                        base: work.base,
                        tree: work.tree,
                    };
                    let hash = repo
                        .commit_uncommitted(&message, &seen)
                        .map_err(git_error)?;
                    Ok(Response::Message {
                        text: format!("Committed {hash}."),
                    })
                });
            }
            Action::Push { root, branch, head } => {
                return self.git_change(root, cx, move |repo| {
                    let text = repo.push_at(&branch, &head).map_err(git_error)?;
                    Ok(Response::Message { text })
                });
            }
            Action::StartSwarm { plan } => return self.remote_new_swarm(plan, window, cx),
            action @ (Action::MergeIssue { .. }
            | Action::SwitchOn { .. }
            | Action::AllowCommand { .. }
            | Action::AllowRefused { .. }
            | Action::EditRecord { .. }
            | Action::RemoveRecord { .. }
            | Action::SettleRecords { .. }) => return self.remote_board_action(action, cx),
        }))
    }

    fn found_thread(&self, id: ThreadId, cx: &App) -> Result<Entity<ThreadModel>, RemoteError> {
        self.thread(id, cx)
            .ok_or_else(|| RemoteError::gone("That thread"))
    }

    fn found_swarm(&self, id: SwarmId, cx: &App) -> Result<(), RemoteError> {
        match self.swarms.read(cx).get(id) {
            Some(_) => Ok(()),
            None => Err(RemoteError::gone("That swarm")),
        }
    }

    /// Where a merge is, if it still waits for the human.
    fn found_merge(
        &self,
        swarm: SwarmId,
        handle: &str,
        task: Option<u32>,
        cx: &App,
    ) -> Result<MergePlace, RemoteError> {
        let swarms = self.swarms.read(cx);
        let waits = swarms.merge_requests().iter().any(|(id, request)| {
            *id == swarm && request.handle == handle && task.is_none_or(|task| task == request.task)
        });
        waits
            .then(|| swarms.merge_place(swarm, handle))
            .flatten()
            .ok_or_else(|| stale("That merge was already answered."))
    }

    fn remote_set_config(
        &mut self,
        thread: ThreadId,
        option_id: String,
        value: String,
        signed: bool,
        cx: &mut Context<Self>,
    ) -> Result<(), RemoteError> {
        let thread = self.found_thread(thread, cx)?;
        let option = thread
            .read(cx)
            .config(cx)
            .iter()
            .find(|option| option.id == option_id)
            .cloned()
            .ok_or_else(|| stale("The agent doesn't have that setting now."))?;
        if needs_signature(&option) && !signed {
            return Err(RemoteError::new(
                ErrorCode::Signature,
                "Changing that setting needs Face ID.",
            ));
        }
        let offered = match &option.kind {
            ConfigKind::Select { .. } => option.offers(&value),
            ConfigKind::Boolean { .. } => value == "true" || value == "false",
        };
        if !offered {
            return Err(stale("The agent doesn't offer that choice now."));
        }
        thread.update(cx, |thread, cx| thread.choose_config(option_id, value, cx));
        Ok(())
    }

    /// The agents a phone can start in a project, with their models as far
    /// as Helm knows them.
    fn remote_harnesses(
        &self,
        project: ProjectId,
        cx: &mut Context<Self>,
    ) -> Result<Vec<HarnessInfo>, RemoteError> {
        let root = self
            .projects
            .iter()
            .find(|p| p.id == project)
            .map(|project| project.root.clone())
            .ok_or_else(|| RemoteError::gone("That project"))?;
        let default = AppState::global(cx).default_harness();
        app_state::learn_settings(&default, &root, cx);
        let state = AppState::global(cx);
        Ok(state
            .harnesses()
            .iter()
            .map(|harness| {
                let (ready, note) = match state.availability(&harness.id) {
                    Some(Availability::Ready) => (true, None),
                    Some(Availability::Installable { version }) => {
                        (true, Some(format!("Helm downloads {version} first")))
                    }
                    Some(Availability::Missing { what, .. }) => {
                        (false, Some(format!("Needs {what} on your computer")))
                    }
                    None => (false, Some("Still checking".into())),
                };
                let setting = state.model_setting(&harness.id);
                HarnessInfo {
                    id: harness.id.clone(),
                    name: harness.name.clone(),
                    default: harness.id == default.id,
                    ready,
                    note,
                    model: setting
                        .and_then(|setting| setting.current_value())
                        .map(str::to_string),
                    models: setting
                        .map(|setting| setting.choices())
                        .unwrap_or_default()
                        .iter()
                        .map(|model| ModelInfo {
                            value: model.value.clone(),
                            name: model.name.clone(),
                            description: model.description.clone(),
                            reasoning: state
                                .reasoning_for_model(&harness.id, Some(&model.value))
                                .map(|setting| {
                                    setting
                                        .choices()
                                        .iter()
                                        .map(|level| proto::Choice {
                                            value: level.value.clone(),
                                            name: level.name.clone(),
                                        })
                                        .collect()
                                })
                                .unwrap_or_default(),
                        })
                        .collect(),
                }
            })
            .collect())
    }

    /// One of the agents in Helm's pickers, ready to start.
    pub(super) fn found_harness(&self, id: &str, cx: &App) -> Result<Harness, RemoteError> {
        let state = AppState::global(cx);
        let harness = state
            .harnesses()
            .iter()
            .find(|harness| harness.id == id)
            .cloned()
            .ok_or_else(|| RemoteError::gone("That agent"))?;
        match state.availability(id) {
            Some(Availability::Missing { what, .. }) => Err(RemoteError::failed(format!(
                "{} needs {what} on your computer.",
                harness.name
            ))),
            _ => Ok(harness),
        }
    }

    /// Starts a thread in the background: the window stays where it is.
    fn remote_new_thread(
        &mut self,
        new: proto::NewThread,
        device: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Reply {
        let text = message_text(&new.text)?;
        let harness = self.found_harness(&new.harness, cx)?;
        let project = self
            .projects
            .iter_mut()
            .find(|p| p.id == new.project)
            .ok_or_else(|| RemoteError::gone("That project"))?;
        let (id, name, root) = (project.id, project.name.clone(), project.root.clone());
        let thread = cx.new(|_| ThreadModel::new(id, name, root, harness));
        project.threads.insert(0, thread.clone());
        self.track(&thread, window, cx);
        let origin = helm_core::TurnOrigin::Remote {
            device: device.to_string(),
        };
        thread.update(cx, |thread, cx| {
            thread.choose_model_and_reasoning(new.model.as_deref(), new.reasoning.as_deref(), cx);
            thread.send_with_origin(text, origin, cx);
        });
        Ok(Response::Thread {
            thread: thread.read(cx).id,
        })
    }

    fn remote_new_swarm(
        &mut self,
        new: proto::NewSwarm,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<Task<Reply>, RemoteError> {
        let goal = message_text(&new.goal)?;
        let root = self
            .projects
            .iter()
            .find(|p| p.id == new.project)
            .map(|project| project.root.clone())
            .ok_or_else(|| RemoteError::gone("That project"))?;
        if new.agents.is_empty() || new.agents.len() > MAX_AGENTS {
            return Err(invalid("A swarm starts with one to eight agents."));
        }
        let pick = |choice: proto::AgentChoice| {
            Ok(AgentPick {
                harness: self.found_harness(&choice.harness, cx)?,
                model: choice.model,
                reasoning: choice.reasoning,
            })
        };
        let led = new.kind == SwarmKind::Orchestrated;
        let mut agents = new
            .agents
            .into_iter()
            .map(pick)
            .collect::<Result<Vec<_>, RemoteError>>()?;
        if led {
            agents.truncate(1);
        }
        let workers = new.workers.filter(|_| led).map(pick).transpose()?;
        let mut plan = SwarmPlan {
            project: new.project,
            kind: new.kind,
            goal,
            agents,
            workers,
            worktrees: false,
            max_workers: new.max_workers.clamp(1, MAX_AGENTS as u32),
            merge_policy: if new.ask_before_merge {
                MergePolicy::AskHuman
            } else {
                MergePolicy::LeadMerges
            },
        };
        Ok(cx.spawn_in(window, async move |this, cx| {
            // As in the New swarm sheet: worktrees where there's a commit to
            // branch from.
            plan.worktrees = cx
                .background_executor()
                .spawn(async move {
                    helm_git::Repo::discover(&root).is_some_and(|repo| repo.has_commits())
                })
                .await;
            let started = this
                .update_in(cx, |this, window, cx| {
                    this.start_swarm(plan, false, window, cx)
                })
                .map_err(|_| RemoteError::failed("Helm's window is closed."))?;
            started
                .await
                .map(|thread| Response::Thread { thread })
                .ok_or_else(|| RemoteError::failed("Helm couldn't start the swarm."))
        }))
    }

    /// The folder a phone means: one Helm works in already.
    fn git_folder(&self, root: GitRoot, cx: &App) -> Result<PathBuf, RemoteError> {
        match root {
            GitRoot::Project { id } => self
                .projects
                .iter()
                .find(|project| project.id == id)
                .map(|project| project.root.clone())
                .ok_or_else(|| RemoteError::gone("That project")),
            GitRoot::Thread { id } => Ok(self.found_thread(id, cx)?.read(cx).root.clone()),
        }
    }

    /// Runs a git change from a phone, then refreshes that folder's Changes
    /// here.
    fn git_change(
        &mut self,
        root: GitRoot,
        cx: &mut Context<Self>,
        change: impl FnOnce(&helm_git::Repo) -> Reply + Send + 'static,
    ) -> Result<Task<Reply>, RemoteError> {
        let root = self.git_folder(root, cx)?;
        let task = git_task(root.clone(), cx, change);
        Ok(cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |this, cx| {
                let panel = this
                    .folders
                    .get(&root)
                    .and_then(|folder| folder.changes.as_ref());
                if let Some(panel) = panel {
                    panel.update(cx, |panel, cx| panel.refresh(cx));
                }
            });
            result
        }))
    }
}

/// Runs git off the UI thread.
fn git_task(
    root: PathBuf,
    cx: &App,
    work: impl FnOnce(&helm_git::Repo) -> Reply + Send + 'static,
) -> Task<Reply> {
    cx.background_executor().spawn(async move {
        let repo = helm_git::Repo::discover(&root)
            .ok_or_else(|| RemoteError::failed("This folder isn't a git repository."))?;
        work(&repo)
    })
}

pub(super) fn git_error(error: helm_git::Error) -> RemoteError {
    let code = match error {
        helm_git::Error::Invalid(_) => ErrorCode::Stale,
        _ => ErrorCode::Failed,
    };
    // git can print a lot; a phone shows the start of it.
    RemoteError::new(code, proto::clip(&error.to_string(), 2000))
}

pub(super) const WORK_CHANGED: &str = "The work changed since you looked. Review it again.";
const FILES_CHANGED: &str = "The files changed since you looked. Review them again.";

/// The files of a merge or a commit, and what an approval of it names.
pub(super) fn review(repo: &helm_git::Repo, incoming: helm_git::Incoming) -> Reply {
    let files = repo.incoming_files(&incoming).map_err(git_error)?;
    Ok(Response::Review {
        review: Review {
            work: WorkSnapshot {
                base: incoming.base,
                tree: incoming.tree,
            },
            omitted: files.len().saturating_sub(MAX_FILES) as u32,
            files: files.iter().take(MAX_FILES).map(git_file).collect(),
        },
    })
}

/// The change to one of those files.
pub(super) fn review_diff(
    repo: &helm_git::Repo,
    incoming: &helm_git::Incoming,
    path: &str,
) -> Reply {
    let files = repo.incoming_files(incoming).map_err(git_error)?;
    let file = files
        .iter()
        .find(|file| file.path == path)
        .ok_or_else(|| stale(WORK_CHANGED))?;
    let patch = repo.incoming_diff(incoming, file).map_err(git_error)?;
    Ok(Response::Diff {
        patch: short_patch(patch),
    })
}

/// A merge's repository and changes, if those are still the ones the phone
/// was shown.
fn reviewed(
    place: &MergePlace,
    work: &WorkSnapshot,
) -> Result<(helm_git::Repo, helm_git::Incoming), RemoteError> {
    let (repo, incoming) = place.incoming().map_err(git_error)?;
    if !is_work(&incoming, work) {
        return Err(stale(WORK_CHANGED));
    }
    Ok((repo, incoming))
}

fn short_patch(patch: String) -> String {
    if patch.len() <= MAX_DIFF {
        return patch;
    }
    proto::clip(&patch, MAX_DIFF) + helm_remote::sync::CUT_MARK
}

fn git_file(file: &helm_git::FileChange) -> GitFile {
    let letter =
        |change: Option<helm_git::Change>| change.map(|change| change.letter().to_string());
    GitFile {
        path: file.path.clone(),
        old_path: file.orig_path.clone(),
        staged: letter(file.index),
        unstaged: letter(file.worktree),
        untracked: file.untracked,
        conflicted: file.conflicted,
        staged_lines: file.staged_lines,
        unstaged_lines: file.unstaged_lines,
    }
}

fn git_status(repo: &helm_git::Repo) -> Result<GitStatus, RemoteError> {
    let status = repo.status().map_err(git_error)?;
    let staged = status.staged().next().is_some();
    Ok(GitStatus {
        // With conflicts there's nothing to commit yet.
        tree: staged.then(|| repo.index_tree().ok()).flatten(),
        head: repo.head(),
        omitted: status.files.len().saturating_sub(MAX_FILES) as u32,
        files: status.files.iter().take(MAX_FILES).map(git_file).collect(),
        branch: status.branch,
        upstream: status.upstream,
        ahead: status.ahead,
        behind: status.behind,
    })
}

/// Refuses paths git doesn't list as changed: a phone only ever names files
/// it was shown.
fn changed_paths(repo: &helm_git::Repo, paths: &[String]) -> Result<(), RemoteError> {
    let status = repo.status().map_err(git_error)?;
    let changed: HashSet<&str> = status.files.iter().map(|file| file.path.as_str()).collect();
    if paths.is_empty() || !paths.iter().all(|path| changed.contains(path.as_str())) {
        return Err(stale("Those files changed since you looked."));
    }
    Ok(())
}

impl ThreadModel {
    /// The human turned a request down on their phone.
    fn reject_permission(
        &mut self,
        generation: u64,
        request_id: u64,
        option_id: Option<String>,
        cx: &mut Context<Self>,
    ) -> Result<(), RemoteError> {
        let asked = self.asked(generation, request_id)?;
        if let Some(option) = &option_id
            && !matches!(
                option_kind(&asked.request, option)?,
                PermissionKind::RejectOnce | PermissionKind::RejectAlways
            )
        {
            return Err(RemoteError::new(
                ErrorCode::Signature,
                "Allowing that needs Face ID.",
            ));
        }
        self.respond_permission(request_id, option_id, cx);
        Ok(())
    }

    /// The human allowed a request on their phone, and signed that. `shown`
    /// is what the phone showed them: its title, and the digest of its call.
    fn allow_permission(
        &mut self,
        generation: u64,
        request_id: u64,
        option_id: String,
        shown: (&str, Option<&str>),
        cx: &mut Context<Self>,
    ) -> Result<(), RemoteError> {
        let asked = self.asked(generation, request_id)?;
        if (asked.request.title.as_str(), asked.digest.as_deref()) != shown {
            return Err(stale("The request changed since you looked."));
        }
        option_kind(&asked.request, &option_id)?;
        self.respond_permission(request_id, Some(option_id), cx);
        Ok(())
    }

    fn asked(&self, generation: u64, request_id: u64) -> Result<PermissionInfo, RemoteError> {
        self.permission_infos()
            .into_iter()
            .find(|info| info.generation == generation && info.request.request_id == request_id)
            .ok_or_else(|| stale("That was already answered."))
    }
}

fn option_kind(request: &PermissionRequest, option: &str) -> Result<PermissionKind, RemoteError> {
    request
        .options
        .iter()
        .find(|choice| choice.id == option)
        .map(|choice| choice.kind)
        .ok_or_else(|| invalid("That isn't one of the choices."))
}

#[cfg(test)]
mod tests {
    // By name: gpui's own `test` macro comes with a glob.
    use std::path::Path;

    use helm_remote_proto::ErrorCode;

    use super::{MAX_PROMPT, changed_paths, git_status, message_text, step_text};
    use crate::items::home_path;

    fn repo() -> (tempfile::TempDir, helm_git::Repo) {
        let dir = tempfile::tempdir().unwrap();
        let init = std::process::Command::new("git")
            .args(["init", "-q", "-b", "main"])
            .current_dir(dir.path())
            .status()
            .unwrap();
        assert!(init.success());
        let repo = helm_git::Repo::discover(dir.path()).unwrap();
        (dir, repo)
    }

    #[test]
    fn a_phone_names_only_files_it_was_shown() {
        let (dir, repo) = repo();
        std::fs::write(dir.path().join("new.txt"), "hi\n").unwrap();
        std::fs::create_dir(dir.path().join("kept")).unwrap();
        std::fs::write(dir.path().join(".gitignore"), "kept\n").unwrap();
        std::fs::write(dir.path().join("kept/secret"), "x").unwrap();
        assert!(changed_paths(&repo, &["new.txt".into()]).is_ok());
        for bad in ["kept/secret", "../outside", "/etc/hosts", ":(top)*", "."] {
            let error = changed_paths(&repo, &["new.txt".into(), bad.into()]).unwrap_err();
            assert_eq!(error.code, ErrorCode::Stale, "{bad}");
        }
        assert!(changed_paths(&repo, &[]).is_err());
    }

    #[test]
    fn a_status_names_the_tree_only_when_something_is_staged() {
        let (dir, repo) = repo();
        std::fs::write(dir.path().join("new.txt"), "hi\n").unwrap();
        let status = git_status(&repo).unwrap();
        assert_eq!((status.tree, status.head), (None, None));
        assert!(status.files[0].untracked);

        repo.stage(&["new.txt".into()]).unwrap();
        let status = git_status(&repo).unwrap();
        assert_eq!(status.tree, repo.index_tree().ok());
        assert_eq!(status.files[0].staged.as_deref(), Some("A"));
        assert_eq!(status.branch.as_deref(), Some("main"));
    }

    #[test]
    fn a_step_is_named_in_a_few_words() {
        let call = |title: &str, kind| {
            helm_core::Item::Tool(helm_core::ToolCall {
                title: title.into(),
                kind,
                ..Default::default()
            })
        };
        use helm_core::ToolKind::{Edit, Execute, Read};
        let text = |item| step_text(&item).unwrap();
        assert_eq!(text(call("Edit src/a.rs", Edit)), "Edit src/a.rs");
        assert_eq!(
            text(call("`cargo test\n  --all`", Execute)),
            "Running cargo test --all"
        );
        assert_eq!(text(call("", Read)), "Read");
        assert!(text(call(&"x".repeat(500), Read)).len() <= 124);
    }

    #[test]
    fn messages_from_a_phone_have_to_fit() {
        assert_eq!(message_text("  hi\n").unwrap(), "hi");
        assert!(message_text(" \n ").is_err());
        assert!(message_text(&"x".repeat(MAX_PROMPT + 1)).is_err());
    }

    #[test]
    fn folders_in_the_home_folder_are_short() {
        let home = dirs::home_dir().unwrap();
        assert_eq!(home_path(&home), "~");
        assert_eq!(home_path(&home.join("a/b")), "~/a/b");
        assert_eq!(home_path(Path::new("/opt/x")), "/opt/x");
    }
}

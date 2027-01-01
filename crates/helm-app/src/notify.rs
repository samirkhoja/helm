//! Telling the human when a thread needs them while Helm isn't the app in
//! front: a system notification when a thread's turn ends or it asks for an
//! approval, and the number of threads waiting on an approval on the Dock
//! icon.
//!
//! What to tell, and when, is decided here without the UI so it can be
//! tested: [`should_tell`] picks the moments, a [`Coalescer`] turns a burst
//! (a swarm's agents asking at once) into one notification and spaces them
//! out, and [`Delivered`] knows which notifications to take down once the
//! human has seen to what they were about. The workspace feeds them, and
//! posts through GPUI, which uses UserNotifications on macOS. That only
//! works in an app bundle: run with `cargo run`, posting does nothing (GPUI
//! logs why), while the Dock badge still shows.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use gpui_kit::{App, SystemNotification, Task, Window};
use helm_core::background::{BackgroundTask, TaskEnd, TaskKind};
use helm_core::swarm::SwarmRole;
use helm_core::{StopReason, ThreadId};

/// How long a burst may take to arrive before its notification goes out.
pub const SETTLE: Duration = Duration::from_millis(1500);
/// The least time between two notifications.
pub const MIN_GAP: Duration = Duration::from_secs(6);
/// The least time between two notifications about the same thread ending
/// a turn (a lead its workers keep waking); approvals don't wait for it.
pub const THREAD_GAP: Duration = Duration::from_secs(120);
/// From this many threads in one burst, one notification sums them up.
pub const SUMMARY_FROM: usize = 3;
/// The most of a reason or a request a notification shows.
const TEXT_MAX: usize = 120;
/// The most threads a summary names.
const SUMMARY_LINES: usize = 3;

const THREAD_TAG: &str = "thread:";
/// A summary that names approvals: clicking it opens "Waiting on you".
const WAITING_TAG: &str = "summary:waiting";
/// A summary of turns that ended: clicking it brings Helm forward.
const SUMMARY_TAG: &str = "summary:threads";

/// Something a thread did that the human may want to hear about.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Moment {
    /// Its turn ended normally.
    Finished,
    /// Its turn ended early (stopped, a limit, sign-in); says why.
    Stopped(String),
    /// The agent failed; says why, when it said.
    Failed(String),
    /// Something it left running ended by itself; says what and how.
    TaskEnded(String),
    /// It waits for the human to approve a tool call; names it.
    NeedsApproval(String),
    /// An issue on a board needs the human; says what for.
    Issue(String),
}

impl Moment {
    /// What a turn ending for `reason` means, with the agent's error if it
    /// gave one.
    pub fn turn_ended(reason: &StopReason, error: Option<&str>) -> Self {
        match reason {
            StopReason::EndTurn => Moment::Finished,
            StopReason::Error => Moment::Failed(error.unwrap_or_default().to_string()),
            other => Moment::Stopped(other.label().to_string()),
        }
    }

    /// What the end of a background task means. Of a turn the agent took by
    /// itself to read what came of one, it's the turn that's news.
    pub fn task_ended(task: &BackgroundTask) -> Self {
        let failed = task.end == Some(TaskEnd::Failed);
        match (task.kind, failed) {
            (TaskKind::Turn, false) => Moment::Finished,
            (TaskKind::Turn, true) => Moment::Failed(String::new()),
            (_, false) => Moment::TaskEnded(format!("Finished: {}", task.name)),
            (_, true) => Moment::TaskEnded(format!("Failed: {}", task.name)),
        }
    }

    pub fn is_approval(&self) -> bool {
        matches!(self, Moment::NeedsApproval(_))
    }

    /// The notification's text under the thread's title.
    pub fn body(&self) -> String {
        match self {
            Moment::Finished => "Finished".into(),
            Moment::Stopped(why) => clip(why),
            Moment::Failed(why) if clip(why).is_empty() => "Failed".into(),
            Moment::Failed(why) => format!("Failed: {}", clip(why)),
            Moment::NeedsApproval(what) => format!("Needs approval: {}", clip(what)),
            Moment::Issue(what) | Moment::TaskEnded(what) => clip(what),
        }
    }
}

/// The first line of `text` that says something, cut to fit a notification.
fn clip(text: &str) -> String {
    let line = text
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or_default();
    if line.chars().count() <= TEXT_MAX {
        return line.to_string();
    }
    let cut: String = line.chars().take(TEXT_MAX - 1).collect();
    format!("{}…", cut.trim_end())
}

/// Whether `moment`, in a thread with `role` in its swarm (`None` outside
/// one), is worth a notification. Only while notifications are `enabled`
/// and Helm isn't `in_front`. Approvals always are; other moments only for
/// the threads the human talks to (their own threads and swarm leads), not
/// for workers and peers, whose news reaches the human through the lead or
/// the swarm's view.
pub fn should_tell(
    enabled: bool,
    in_front: bool,
    role: Option<SwarmRole>,
    moment: &Moment,
) -> bool {
    enabled
        && !in_front
        && (moment.is_approval()
            || matches!(moment, Moment::Issue(_))
            || matches!(role, None | Some(SwarmRole::Lead)))
}

/// Whether a queued alert still says something true when it's due: the
/// thread hasn't started again since, or still waits for its approval.
pub fn still_true(moment: &Moment, busy: bool, awaiting_approval: bool) -> bool {
    match moment {
        Moment::NeedsApproval(_) => awaiting_approval,
        // Its agent may work on while it waits for an answer.
        Moment::Issue(_) => true,
        _ => !busy,
    }
}

/// The Dock badge for `waiting` threads waiting on an approval: none for 0.
pub fn badge(waiting: usize) -> Option<String> {
    (waiting > 0).then(|| waiting.to_string())
}

/// What a thread has to tell, waiting to go out.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Alert {
    pub thread: ThreadId,
    /// The thread's title.
    pub title: String,
    pub moment: Moment,
}

/// A notification ready to post.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Notice {
    /// Identifies it to the system: a newer one with the same tag replaces
    /// it, and a click hands the tag back (see [`target`]).
    pub tag: String,
    pub title: String,
    pub body: String,
    /// The threads it is about, and whether each was waiting on an approval.
    pub about: Vec<(ThreadId, bool)>,
}

/// What clicking a notification opens.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target {
    Thread(ThreadId),
    /// The "Waiting on you" list.
    Waiting,
    /// Helm, as it was.
    App,
}

pub fn thread_tag(thread: ThreadId) -> String {
    format!("{THREAD_TAG}{thread}")
}

/// What the notification tagged `tag` opens.
pub fn target(tag: &str) -> Target {
    if let Some(thread) = tag.strip_prefix(THREAD_TAG).and_then(|id| id.parse().ok()) {
        Target::Thread(thread)
    } else if tag == WAITING_TAG {
        Target::Waiting
    } else {
        Target::App
    }
}

/// Holds alerts back so a burst goes out as one notification, and spaces
/// notifications out: at least [`MIN_GAP`] apart, and [`THREAD_GAP`] for
/// the same thread ending another turn. An alert replaces the one queued
/// for the same thread.
#[derive(Debug, Default)]
pub struct Coalescer {
    /// One alert per thread, with when the thread first had one queued.
    pending: Vec<(Alert, Instant)>,
    /// When the last notification went out.
    last_post: Option<Instant>,
    /// When each thread last had a notification about a turn ending.
    told: HashMap<ThreadId, Instant>,
}

impl Coalescer {
    pub fn push(&mut self, alert: Alert, now: Instant) {
        let arrived = match self
            .pending
            .iter()
            .position(|(queued, _)| queued.thread == alert.thread)
        {
            // Newer news from the same thread keeps its place in line.
            Some(index) => self.pending.remove(index).1,
            None => now,
        };
        self.pending.push((alert, arrived));
    }

    /// Forgets what's queued for `thread`: the human has seen it.
    pub fn withdraw(&mut self, thread: ThreadId) {
        self.pending.retain(|(alert, _)| alert.thread != thread);
    }

    /// The human is back in Helm: nothing queued needs telling any more, and
    /// the next time they're away starts afresh.
    pub fn back(&mut self) {
        self.pending.clear();
        self.told.clear();
        self.last_post = None;
    }

    /// When the next notification is due, if anything is queued.
    pub fn due(&self) -> Option<Instant> {
        let earliest = self
            .pending
            .iter()
            .map(|(alert, arrived)| {
                let settled = *arrived + SETTLE;
                self.held_until(alert)
                    .map_or(settled, |held| settled.max(held))
            })
            .min()?;
        Some(match self.last_post {
            Some(last) => earliest.max(last + MIN_GAP),
            None => earliest,
        })
    }

    /// The notifications due at `now`: every queued alert its thread's last
    /// notification doesn't hold back and that `still_true` keeps, summed up
    /// when there are [`SUMMARY_FROM`] or more. Held alerts stay queued.
    pub fn flush(&mut self, now: Instant, still_true: impl Fn(&Alert) -> bool) -> Vec<Notice> {
        if self.due().is_none_or(|due| due > now) {
            return Vec::new();
        }
        let (held, due): (Vec<_>, Vec<_>) = std::mem::take(&mut self.pending)
            .into_iter()
            .partition(|(alert, _)| self.held_until(alert).is_some_and(|held| held > now));
        self.pending = held;
        let alerts: Vec<Alert> = due
            .into_iter()
            .map(|(alert, _)| alert)
            .filter(|alert| still_true(alert))
            .collect();
        if alerts.is_empty() {
            return Vec::new();
        }
        self.last_post = Some(now);
        for alert in &alerts {
            if !alert.moment.is_approval() {
                self.told.insert(alert.thread, now);
            }
        }
        notices(alerts)
    }

    /// Until when `alert` waits because its thread was told about lately.
    fn held_until(&self, alert: &Alert) -> Option<Instant> {
        if alert.moment.is_approval() {
            return None;
        }
        self.told.get(&alert.thread).map(|told| *told + THREAD_GAP)
    }
}

/// One notification per alert, or one for them all when there are many.
fn notices(mut alerts: Vec<Alert>) -> Vec<Notice> {
    if alerts.len() < SUMMARY_FROM {
        return alerts
            .into_iter()
            .map(|alert| Notice {
                tag: thread_tag(alert.thread),
                body: alert.moment.body(),
                about: vec![(alert.thread, alert.moment.is_approval())],
                title: alert.title,
            })
            .collect();
    }
    // Approvals first: they're what the human must act on.
    alerts.sort_by_key(|alert| !alert.moment.is_approval());
    let count = alerts.len();
    let approvals = alerts
        .iter()
        .filter(|alert| alert.moment.is_approval())
        .count();
    let title = if approvals == count {
        format!("{count} threads need approval")
    } else if alerts.iter().all(|alert| alert.moment == Moment::Finished) {
        format!("{count} threads finished")
    } else {
        format!("{count} threads need you")
    };
    let mut lines: Vec<String> = alerts
        .iter()
        .take(SUMMARY_LINES)
        .map(|alert| format!("{}: {}", alert.title, alert.moment.body()))
        .collect();
    if count > SUMMARY_LINES {
        lines.push(format!("and {} more", count - SUMMARY_LINES));
    }
    vec![Notice {
        tag: if approvals > 0 {
            WAITING_TAG
        } else {
            SUMMARY_TAG
        }
        .to_string(),
        title,
        body: lines.join("\n"),
        about: alerts
            .iter()
            .map(|alert| (alert.thread, alert.moment.is_approval()))
            .collect(),
    }]
}

/// The notifications Helm has posted, by tag, with the threads each is
/// about, so each comes down once the human has seen to all of them.
#[derive(Debug, Default)]
pub struct Delivered {
    notices: HashMap<String, Vec<(ThreadId, bool)>>,
}

impl Delivered {
    pub fn record(&mut self, notice: &Notice) {
        self.notices
            .insert(notice.tag.clone(), notice.about.clone());
    }

    /// `thread` was opened: the tags of notifications with nothing left to
    /// tell.
    pub fn opened(&mut self, thread: ThreadId) -> Vec<String> {
        self.settle(|(id, _)| *id == thread)
    }

    /// `thread` has no approvals waiting any more: the tags of notifications
    /// with nothing left to tell.
    pub fn answered(&mut self, thread: ThreadId) -> Vec<String> {
        self.settle(|(id, approval)| *id == thread && *approval)
    }

    fn settle(&mut self, seen: impl Fn(&(ThreadId, bool)) -> bool) -> Vec<String> {
        let mut done = Vec::new();
        self.notices.retain(|tag, about| {
            about.retain(|entry| !seen(entry));
            if about.is_empty() {
                done.push(tag.clone());
            }
            !about.is_empty()
        });
        done.sort();
        done
    }
}

/// What the workspace keeps for telling the human about its threads.
#[derive(Default)]
pub struct Notifier {
    pub coalescer: Coalescer,
    delivered: Delivered,
    /// The Dock badge as last set.
    badge: Option<String>,
    /// Permission to post was asked for in this run.
    asked: bool,
    /// Posts what's queued once it's due, and when that is.
    pub flush: Option<(Instant, Task<()>)>,
}

impl Notifier {
    pub fn post(&mut self, notices: Vec<Notice>, cx: &App) {
        for notice in notices {
            tracing::debug!(tag = %notice.tag, "notifying: {}: {}", notice.title, notice.body);
            self.delivered.record(&notice);
            cx.show_system_notification(SystemNotification {
                tag: notice.tag.into(),
                title: notice.title.into(),
                body: notice.body.into(),
                actions: Vec::new(),
            });
        }
    }

    /// The human opened `thread`: nothing about it needs telling.
    pub fn opened(&mut self, thread: ThreadId, cx: &App) {
        self.coalescer.withdraw(thread);
        let done = self.delivered.opened(thread);
        take_down(done, cx);
    }

    /// `thread` has no approvals waiting.
    pub fn answered(&mut self, thread: ThreadId, cx: &App) {
        let done = self.delivered.answered(thread);
        take_down(done, cx);
    }

    /// Shows `waiting` on the Dock icon, when it changed.
    pub fn show_waiting(&mut self, waiting: usize) {
        let label = badge(waiting);
        if label != self.badge {
            platform::set_badge(label.as_deref());
            self.badge = label;
        }
    }

    /// Asks the system for leave to post, once per run, so the human answers
    /// before the first notification rather than losing it.
    pub fn ask_permission(&mut self) {
        if !self.asked {
            self.asked = true;
            platform::ask_permission();
        }
    }
}

fn take_down(tags: Vec<String>, cx: &App) {
    for tag in tags {
        cx.dismiss_system_notification(&tag).detach();
    }
}

/// Whether Helm is the app in front (elsewhere than macOS: its window is
/// active).
pub fn in_front(window: &Window) -> bool {
    platform::app_active().unwrap_or_else(|| window.is_window_active())
}

#[cfg(target_os = "macos")]
mod platform {
    use block2::RcBlock;
    use objc2::MainThreadMarker;
    use objc2::rc::autoreleasepool;
    use objc2::runtime::Bool;
    use objc2_app_kit::NSApplication;
    use objc2_foundation::{NSBundle, NSError, NSString};
    use objc2_user_notifications::{UNAuthorizationOptions, UNUserNotificationCenter};

    pub fn app_active() -> Option<bool> {
        let main = MainThreadMarker::new()?;
        Some(NSApplication::sharedApplication(main).isActive())
    }

    pub fn set_badge(label: Option<&str>) {
        let Some(main) = MainThreadMarker::new() else {
            return;
        };
        let label = label.map(NSString::from_str);
        let tile = NSApplication::sharedApplication(main).dockTile();
        tile.setBadgeLabel(label.as_deref());
        tracing::debug!("Dock badge: {:?}", tile.badgeLabel());
    }

    /// Asks for what GPUI asks for when it first posts (alerts and sounds),
    /// in the background: the notification center can wait on its service.
    /// UserNotifications aborts outside an app bundle, so a `cargo run`
    /// build doesn't ask.
    pub fn ask_permission() {
        if NSBundle::mainBundle().bundleIdentifier().is_none() {
            return;
        }
        let asked = std::thread::Builder::new()
            .name("notification-permission".into())
            .spawn(|| {
                autoreleasepool(|_| {
                    let answered = RcBlock::new(|granted: Bool, error: *mut NSError| {
                        // SAFETY: when non-null, `error` is a valid `NSError`
                        // for the duration of the callback.
                        if let Some(error) = unsafe { error.as_ref() } {
                            tracing::warn!(
                                "couldn't ask to post notifications: {}",
                                error.localizedDescription()
                            );
                        } else if !granted.as_bool() {
                            tracing::info!("notifications are turned off for Helm");
                        }
                    });
                    UNUserNotificationCenter::currentNotificationCenter()
                        .requestAuthorizationWithOptions_completionHandler(
                            UNAuthorizationOptions::Alert | UNAuthorizationOptions::Sound,
                            &answered,
                        );
                });
            });
        if let Err(error) = asked {
            tracing::warn!("couldn't ask to post notifications: {error}");
        }
    }
}

#[cfg(not(target_os = "macos"))]
mod platform {
    pub fn app_active() -> Option<bool> {
        None
    }

    pub fn set_badge(_label: Option<&str>) {}

    pub fn ask_permission() {}
}

#[cfg(test)]
mod tests {
    use super::*;

    fn alert(thread: ThreadId, title: &str, moment: Moment) -> Alert {
        Alert {
            thread,
            title: title.into(),
            moment,
        }
    }

    fn approval(what: &str) -> Moment {
        Moment::NeedsApproval(what.into())
    }

    #[test]
    fn approvals_are_told_for_every_thread_and_turn_ends_only_for_solo_threads_and_leads() {
        let finished = Moment::Finished;
        let ask = approval("Edit foo.rs");
        for role in [None, Some(SwarmRole::Lead)] {
            assert!(should_tell(true, false, role, &finished));
            assert!(should_tell(
                true,
                false,
                role,
                &Moment::Failed("crashed".into())
            ));
        }
        for role in [Some(SwarmRole::Worker), Some(SwarmRole::Peer)] {
            assert!(!should_tell(true, false, role, &finished));
            assert!(!should_tell(
                true,
                false,
                role,
                &Moment::Failed("crashed".into())
            ));
            assert!(should_tell(true, false, role, &ask));
        }
    }

    #[test]
    fn nothing_is_told_while_helm_is_in_front_or_notifications_are_off() {
        let ask = approval("Edit foo.rs");
        assert!(!should_tell(true, true, None, &ask));
        assert!(!should_tell(false, false, None, &ask));
        assert!(!should_tell(false, false, None, &Moment::Finished));
    }

    #[test]
    fn a_moment_reads_as_a_short_status() {
        assert_eq!(
            Moment::turn_ended(&StopReason::EndTurn, None).body(),
            "Finished"
        );
        assert_eq!(
            Moment::turn_ended(&StopReason::Cancelled, None).body(),
            "Stopped"
        );
        assert_eq!(
            Moment::turn_ended(&StopReason::MaxTokens, None).body(),
            "Stopped: token limit"
        );
        assert_eq!(
            Moment::turn_ended(&StopReason::Error, Some("Rate limited\n\nretry later")).body(),
            "Failed: Rate limited"
        );
        assert_eq!(
            Moment::turn_ended(&StopReason::Error, None).body(),
            "Failed"
        );
        assert_eq!(
            approval("Edit foo.rs").body(),
            "Needs approval: Edit foo.rs"
        );
        let long = approval(&"x".repeat(500)).body();
        assert!(long.ends_with('…'));
        assert!(long.chars().count() <= "Needs approval: ".len() + TEXT_MAX);
    }

    #[test]
    fn a_turn_end_is_news_only_while_the_thread_stays_idle() {
        assert!(still_true(&Moment::Finished, false, false));
        assert!(!still_true(&Moment::Finished, true, false));
        assert!(still_true(&approval("Run tests"), true, true));
        assert!(!still_true(&approval("Run tests"), true, false));
    }

    #[test]
    fn the_badge_counts_threads_waiting_and_clears_at_zero() {
        assert_eq!(badge(0), None);
        assert_eq!(badge(3).as_deref(), Some("3"));
    }

    #[test]
    fn a_tag_leads_back_to_its_thread() {
        let thread = ThreadId::new();
        assert_eq!(target(&thread_tag(thread)), Target::Thread(thread));
        assert_eq!(target(WAITING_TAG), Target::Waiting);
        assert_eq!(target(SUMMARY_TAG), Target::App);
        assert_eq!(target("thread:nonsense"), Target::App);
    }

    #[test]
    fn one_alert_goes_out_once_it_has_settled() {
        let start = Instant::now();
        let thread = ThreadId::new();
        let mut queue = Coalescer::default();
        queue.push(alert(thread, "Fix login", Moment::Finished), start);
        assert_eq!(queue.due(), Some(start + SETTLE));
        assert!(queue.flush(start + SETTLE / 2, |_| true).is_empty());
        let notices = queue.flush(start + SETTLE, |_| true);
        assert_eq!(
            notices,
            vec![Notice {
                tag: thread_tag(thread),
                title: "Fix login".into(),
                body: "Finished".into(),
                about: vec![(thread, false)],
            }]
        );
        assert_eq!(queue.due(), None);
    }

    #[test]
    fn newer_news_from_a_thread_replaces_what_it_had_queued() {
        let start = Instant::now();
        let thread = ThreadId::new();
        let mut queue = Coalescer::default();
        queue.push(alert(thread, "Fix login", approval("Edit a.rs")), start);
        queue.push(
            alert(thread, "Fix login", Moment::Finished),
            start + Duration::from_secs(1),
        );
        // It keeps its place: the burst still settles from the first.
        assert_eq!(queue.due(), Some(start + SETTLE));
        let notices = queue.flush(start + SETTLE, |_| true);
        assert_eq!(notices.len(), 1);
        assert_eq!(notices[0].body, "Finished");
    }

    #[test]
    fn a_burst_from_many_threads_goes_out_as_one_summary_with_approvals_first() {
        let start = Instant::now();
        let threads: Vec<ThreadId> = (0..5).map(|_| ThreadId::new()).collect();
        let mut queue = Coalescer::default();
        queue.push(alert(threads[0], "Lead", Moment::Finished), start);
        for (index, thread) in threads[1..].iter().enumerate() {
            queue.push(
                alert(*thread, &format!("Worker {index}"), approval("Edit")),
                start + Duration::from_millis(200),
            );
        }
        let notices = queue.flush(start + SETTLE, |_| true);
        assert_eq!(notices.len(), 1);
        let summary = &notices[0];
        assert_eq!(summary.tag, WAITING_TAG);
        assert_eq!(summary.title, "5 threads need you");
        assert_eq!(
            summary.body,
            "Worker 0: Needs approval: Edit\nWorker 1: Needs approval: Edit\n\
             Worker 2: Needs approval: Edit\nand 2 more"
        );
        assert_eq!(summary.about.len(), 5);
        assert_eq!(target(&summary.tag), Target::Waiting);
    }

    #[test]
    fn a_summary_of_turns_ending_brings_helm_forward() {
        let start = Instant::now();
        let mut queue = Coalescer::default();
        for title in ["One", "Two", "Three"] {
            queue.push(alert(ThreadId::new(), title, Moment::Finished), start);
        }
        let notices = queue.flush(start + SETTLE, |_| true);
        assert_eq!(notices.len(), 1);
        assert_eq!(notices[0].title, "3 threads finished");
        assert_eq!(target(&notices[0].tag), Target::App);
    }

    #[test]
    fn two_threads_still_get_a_notification_each() {
        let start = Instant::now();
        let mut queue = Coalescer::default();
        queue.push(alert(ThreadId::new(), "One", Moment::Finished), start);
        queue.push(alert(ThreadId::new(), "Two", approval("Run")), start);
        let notices = queue.flush(start + SETTLE, |_| true);
        assert_eq!(notices.len(), 2);
        assert!(
            notices
                .iter()
                .all(|notice| notice.tag.starts_with(THREAD_TAG))
        );
    }

    #[test]
    fn notifications_are_spaced_out() {
        let start = Instant::now();
        let mut queue = Coalescer::default();
        queue.push(alert(ThreadId::new(), "One", Moment::Finished), start);
        assert_eq!(queue.flush(start + SETTLE, |_| true).len(), 1);
        let later = start + SETTLE + Duration::from_secs(1);
        queue.push(alert(ThreadId::new(), "Two", approval("Run")), later);
        assert_eq!(queue.due(), Some(start + SETTLE + MIN_GAP));
        assert!(queue.flush(later + SETTLE, |_| true).is_empty());
        assert_eq!(queue.flush(start + SETTLE + MIN_GAP, |_| true).len(), 1);
    }

    #[test]
    fn a_thread_that_keeps_ending_turns_is_told_about_at_most_once_a_while() {
        let start = Instant::now();
        let lead = ThreadId::new();
        let mut queue = Coalescer::default();
        queue.push(alert(lead, "Lead", Moment::Finished), start);
        let first = start + SETTLE;
        assert_eq!(queue.flush(first, |_| true).len(), 1);

        // Woken again and done again: held back until the thread's gap ends.
        let again = first + Duration::from_secs(20);
        queue.push(alert(lead, "Lead", Moment::Finished), again);
        assert_eq!(queue.due(), Some(first + THREAD_GAP));
        // Others aren't held back by it.
        let other = ThreadId::new();
        queue.push(alert(other, "Other", Moment::Finished), again);
        let notices = queue.flush(again + SETTLE, |_| true);
        assert_eq!(notices.len(), 1);
        assert_eq!(notices[0].about, vec![(other, false)]);
        assert_eq!(queue.flush(first + THREAD_GAP, |_| true).len(), 1);

        // An approval from the lead never waits for that.
        queue.push(alert(lead, "Lead", approval("Merge")), first + THREAD_GAP);
        let asked = first + THREAD_GAP + MIN_GAP;
        assert_eq!(queue.due(), Some(asked));
        assert_eq!(queue.flush(asked, |_| true).len(), 1);
    }

    #[test]
    fn news_that_stopped_being_true_is_dropped() {
        let start = Instant::now();
        let (busy, idle) = (ThreadId::new(), ThreadId::new());
        let mut queue = Coalescer::default();
        queue.push(alert(busy, "Busy again", Moment::Finished), start);
        queue.push(alert(idle, "Idle", Moment::Finished), start);
        let notices = queue.flush(start + SETTLE, |alert| alert.thread != busy);
        assert_eq!(notices.len(), 1);
        assert_eq!(notices[0].about, vec![(idle, false)]);
        // Nor is it kept for later.
        assert!(queue.flush(start + SETTLE + MIN_GAP, |_| true).is_empty());
    }

    #[test]
    fn coming_back_drops_what_was_queued_and_starts_afresh() {
        let start = Instant::now();
        let thread = ThreadId::new();
        let mut queue = Coalescer::default();
        queue.push(alert(thread, "One", Moment::Finished), start);
        assert_eq!(queue.flush(start + SETTLE, |_| true).len(), 1);
        queue.push(alert(thread, "One", Moment::Finished), start + SETTLE);
        queue.back();
        assert_eq!(queue.due(), None);
        let away = start + Duration::from_secs(10);
        queue.push(alert(thread, "One", Moment::Finished), away);
        assert_eq!(queue.due(), Some(away + SETTLE));
    }

    #[test]
    fn opening_a_thread_withdraws_what_it_had_queued() {
        let start = Instant::now();
        let (opened, other) = (ThreadId::new(), ThreadId::new());
        let mut queue = Coalescer::default();
        queue.push(alert(opened, "Opened", Moment::Finished), start);
        queue.push(alert(other, "Other", Moment::Finished), start);
        queue.withdraw(opened);
        let notices = queue.flush(start + SETTLE, |_| true);
        assert_eq!(notices.len(), 1);
        assert_eq!(notices[0].about, vec![(other, false)]);
    }

    #[test]
    fn a_notification_comes_down_once_everything_it_was_about_is_seen_to() {
        let (one, two) = (ThreadId::new(), ThreadId::new());
        let mut delivered = Delivered::default();
        delivered.record(&Notice {
            tag: thread_tag(one),
            title: "One".into(),
            body: "Finished".into(),
            about: vec![(one, false)],
        });
        delivered.record(&Notice {
            tag: WAITING_TAG.into(),
            title: "3 threads need you".into(),
            body: String::new(),
            about: vec![(one, true), (two, true)],
        });
        // An answered approval doesn't take down news of a finished turn.
        assert_eq!(delivered.answered(one), Vec::<String>::new());
        assert_eq!(delivered.opened(one), vec![thread_tag(one)]);
        assert_eq!(delivered.answered(two), vec![WAITING_TAG.to_string()]);
        assert!(delivered.opened(two).is_empty());
    }
}

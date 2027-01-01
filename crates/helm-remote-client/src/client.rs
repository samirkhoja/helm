//! The connection to one computer, kept up while the app is in front.
//!
//! A loop connects, asks for the lists and for the threads that are open
//! (with where the phone got to, so only what's new is sent), and starts
//! over when the connection goes. Requests wait for a connection for a
//! while; what changes something carries a mark that makes the computer do
//! it once, however often it's sent.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use helm_core::{ProjectId, SwarmId, ThreadId};
use helm_remote::crypto::{Secret, random};
use helm_remote::device::{self, DeviceError, PairedHost, Session};
use helm_remote::net;
use helm_remote::sync::{Applied, Replica};
use helm_remote_proto as proto;
use helm_remote_proto::{
    Action, Bytes, ErrorCode, GitRoot, Overview, Push, Request, Response, Signed, ThreadState,
};
use iroh::Endpoint;
use tokio::sync::watch;
use tokio::task::JoinHandle;
use tokio::time::{Instant, sleep, timeout_at};

use crate::diff::{DiffLine, patch_lines};
use crate::pairing::{ClientError, Computer, RUNTIME, read_identity};
use crate::view::{
    Changes, Entry, Harness, Lists, Review, Side, ThreadView, WholeTool, Work, changes, entries,
    harness, lists, review, thread_view, tool,
};

/// How long a request waits for a connection before it gives up.
const PATIENCE: Duration = Duration::from_secs(20);
/// How often it's checked whether traffic goes directly.
const PATH_CHECK: Duration = Duration::from_secs(2);
/// Waits between tries to connect.
const RETRY: [u64; 5] = [1, 2, 4, 8, 15];
/// Entries of a thread asked for at first, and by "show earlier".
const PAGE: u32 = 200;

/// Signs with the phone's Secure Enclave, behind Face ID.
#[uniffi::export(with_foreign)]
pub trait Signer: Send + Sync {
    /// Both signatures of `message`. `reason` says what for, in the Face ID
    /// prompt. Called off the main thread, and may take as long as it needs.
    fn sign(&self, message: Vec<u8>, reason: String) -> Result<Signatures, SignerError>;
}

#[derive(Clone, Debug, uniffi::Record)]
pub struct Signatures {
    /// P-256 over SHA-256, as DER.
    pub p256: Vec<u8>,
    /// ML-DSA-65.
    pub mldsa: Vec<u8>,
}

#[derive(Clone, Debug, thiserror::Error, uniffi::Error)]
pub enum SignerError {
    #[error("Cancelled")]
    Cancelled,
    #[error("{message}")]
    Failed { message: String },
}

impl From<uniffi::UnexpectedUniFFICallbackError> for SignerError {
    fn from(error: uniffi::UnexpectedUniFFICallbackError) -> Self {
        Self::Failed {
            message: error.reason,
        }
    }
}

/// Hears what changed, to read it again. Called off the main thread.
#[uniffi::export(with_foreign)]
pub trait ClientListener: Send + Sync {
    fn changed(&self, what: Changed);
}

#[derive(Clone, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum Changed {
    Link,
    Lists,
    /// Something about a thread besides its entries.
    Thread {
        thread: String,
    },
    /// A thread's entries from this index on.
    Entries {
        thread: String,
        from: u32,
    },
    /// The computer's record: put the new one in the Keychain.
    Computer,
}

#[derive(Clone, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum Link {
    /// Not trying: the app isn't in front.
    Stopped,
    Connecting,
    Online {
        relayed: bool,
    },
    /// It keeps trying.
    Offline {
        message: String,
    },
    /// Trying again won't help, such as when the phone was removed.
    Refused {
        message: String,
    },
}

/// What an agent in a new thread or swarm runs on.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct AgentPick {
    pub harness: String,
    pub model: Option<String>,
    pub reasoning: Option<String>,
}

impl From<proto::AgentChoice> for AgentPick {
    fn from(choice: proto::AgentChoice) -> Self {
        Self {
            harness: choice.harness,
            model: choice.model,
            reasoning: choice.reasoning,
        }
    }
}

impl From<AgentPick> for proto::AgentChoice {
    fn from(pick: AgentPick) -> Self {
        Self {
            harness: pick.harness,
            model: pick.model,
            reasoning: pick.reasoning,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct SwarmForm {
    pub project: String,
    pub goal: String,
    /// A lead plans and merges; otherwise peers share the work.
    pub led: bool,
    pub agents: Vec<AgentPick>,
    pub workers: Option<AgentPick>,
    pub max_workers: u32,
    pub ask_before_merge: bool,
}

/// Whose folder: a project's, or the one a thread works in.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum Folder {
    Project { id: String },
    Thread { id: String },
}

/// An open thread.
#[derive(Default)]
struct Open {
    replica: Replica,
    state: Option<ThreadState>,
    limit: u32,
    /// It missed something and asked again; what comes until then doesn't
    /// fit either, and asking once is enough.
    asked_again: bool,
}

struct State {
    link: Link,
    host: PairedHost,
    overview: Overview,
    open: HashMap<ThreadId, Open>,
}

struct Inner {
    identity: Secret,
    signer: Arc<dyn Signer>,
    listener: Arc<dyn ClientListener>,
    state: Mutex<State>,
    /// The connection, while there is one.
    session: watch::Sender<Option<Arc<Session>>>,
    /// Goes up to try again now.
    nudges: watch::Sender<u64>,
}

/// One computer, as this phone sees it.
#[derive(uniffi::Object)]
pub struct HelmClient {
    inner: Arc<Inner>,
    running: Mutex<Running>,
}

/// The loop that keeps the connection up.
#[derive(Default)]
struct Running {
    stop: Option<watch::Sender<bool>>,
    /// The latest one, which ends soon after it's stopped.
    task: Option<JoinHandle<()>>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

pub(crate) fn id<T: std::str::FromStr>(text: &str) -> Result<T, ClientError> {
    text.parse()
        .map_err(|_| ClientError::failed("That isn't there anymore."))
}

impl Folder {
    fn root(&self) -> Result<GitRoot, ClientError> {
        Ok(match self {
            Folder::Project { id: project } => GitRoot::Project { id: id(project)? },
            Folder::Thread { id: thread } => GitRoot::Thread { id: id(thread)? },
        })
    }
}

#[uniffi::export]
impl HelmClient {
    /// `identity` and `computer` come from the Keychain.
    #[uniffi::constructor]
    pub fn new(
        identity: Vec<u8>,
        computer: Vec<u8>,
        signer: Arc<dyn Signer>,
        listener: Arc<dyn ClientListener>,
    ) -> Result<Arc<Self>, ClientError> {
        let host = Computer::host(&computer).ok_or_else(|| {
            ClientError::failed("What this phone kept of the computer is damaged. Pair again.")
        })?;
        Ok(Arc::new(Self {
            inner: Arc::new(Inner {
                identity: read_identity(&identity)?,
                signer,
                listener,
                state: Mutex::new(State {
                    link: Link::Stopped,
                    host,
                    overview: Overview::default(),
                    open: HashMap::new(),
                }),
                session: watch::Sender::new(None),
                nudges: watch::Sender::new(0),
            }),
            running: Mutex::default(),
        }))
    }

    /// Connects, and stays connected: the app came to the front.
    pub fn start(&self) {
        let mut running = lock(&self.running);
        if running.stop.is_some() {
            self.inner.nudges.send_modify(|count| *count += 1);
            return;
        }
        let (stop, stopped) = watch::channel(false);
        running.stop = Some(stop);
        let (before, inner) = (running.task.take(), self.inner.clone());
        running.task = Some(RUNTIME.spawn(async move {
            // The one before must not take down this one's connection.
            if let Some(before) = before {
                let _ = before.await;
            }
            inner.run(stopped).await;
        }));
    }

    /// Disconnects: iOS is about to stop the app. What the phone has stays,
    /// and [`Self::start`] gets only what it missed.
    pub fn stop(&self) {
        if let Some(stop) = lock(&self.running).stop.take() {
            let _ = stop.send(true);
        }
    }

    pub fn link(&self) -> Link {
        lock(&self.inner.state).link.clone()
    }

    /// For the Keychain, after [`Changed::Computer`].
    pub fn computer(&self) -> Computer {
        Computer::from_host(&lock(&self.inner.state).host)
    }

    pub fn lists(&self) -> Lists {
        lists(&lock(&self.inner.state).overview)
    }

    // An open thread

    /// Starts following a thread. Its entries come with
    /// [`Changed::Entries`].
    pub fn open_thread(&self, thread: String) {
        let Ok(thread) = thread.parse::<ThreadId>() else {
            return;
        };
        let mut state = lock(&self.inner.state);
        state.open.entry(thread).or_insert_with(|| Open {
            limit: PAGE,
            ..Open::default()
        });
        // Looked at while the lock is held: see `Inner::online`.
        let session = self.inner.session.borrow().clone();
        drop(state);
        if let Some(session) = session {
            self.inner.subscribe_on(session, thread, false);
        }
    }

    pub fn close_thread(&self, thread: String) {
        let Ok(thread) = thread.parse::<ThreadId>() else {
            return;
        };
        lock(&self.inner.state).open.remove(&thread);
        self.inner.tell(Request::Unsubscribe { thread });
    }

    /// Asks for more of an open thread's earlier entries.
    pub fn show_earlier(&self, thread: String) {
        let Ok(thread) = thread.parse::<ThreadId>() else {
            return;
        };
        if let Some(open) = lock(&self.inner.state).open.get_mut(&thread) {
            // From what is here now, which has grown since it was opened.
            open.limit = open.replica.transcript().len() as u32 + PAGE;
        }
        self.inner.subscribe(thread, true);
    }

    pub fn thread(&self, thread: String) -> Option<ThreadView> {
        let id = thread.parse::<ThreadId>().ok()?;
        let state = lock(&self.inner.state);
        let row = state.overview.threads.iter().find(|info| info.id == id);
        let closed = Open::default();
        let open = state.open.get(&id).unwrap_or(&closed);
        Some(thread_view(row, &open.replica, open.state.as_ref()))
    }

    /// An open thread's entries from `from` on.
    pub fn entries(&self, thread: String, from: u32) -> Vec<Entry> {
        let Ok(id) = thread.parse::<ThreadId>() else {
            return Vec::new();
        };
        lock(&self.inner.state)
            .open
            .get(&id)
            .map(|open| entries(&open.replica, from))
            .unwrap_or_default()
    }

    pub async fn send(&self, thread: String, text: String) -> Result<(), ClientError> {
        let thread = id(&thread)?;
        self.done(Request::SendPrompt { thread, text }).await
    }

    pub async fn stop_turn(&self, thread: String) -> Result<(), ClientError> {
        let thread = id(&thread)?;
        self.done(Request::Cancel { thread }).await
    }

    /// The human has seen what's new in it.
    pub fn mark_read(&self, thread: String) {
        if let Ok(thread) = thread.parse() {
            self.inner.tell(Request::MarkRead { thread });
        }
    }

    /// A tool call with everything that was cut from it.
    pub async fn whole_tool(
        &self,
        thread: String,
        tool_id: String,
    ) -> Result<WholeTool, ClientError> {
        let request = Request::ToolCall {
            thread: id(&thread)?,
            id: tool_id,
        };
        match self.ask(request).await? {
            Response::ToolCall { call, digest } => Ok(WholeTool {
                tool: tool(&call),
                digest,
            }),
            _ => Err(unexpected()),
        }
    }

    /// Changes one of the agent's settings, with Face ID for those that can
    /// lift approvals.
    pub async fn set_setting(
        &self,
        thread: String,
        setting: String,
        value: String,
        with_face_id: bool,
    ) -> Result<(), ClientError> {
        let thread = id(&thread)?;
        if with_face_id {
            let action = Action::SetConfig {
                thread,
                option_id: setting,
                value,
            };
            return self.act(action).await.map(drop);
        }
        self.done(Request::SetConfig {
            thread,
            option_id: setting,
            value,
        })
        .await
    }

    // What waits on the human

    /// Lets the agent do what it asked for: takes Face ID. `title` and
    /// `digest` are the request's, as the human was shown it.
    pub async fn allow(
        &self,
        thread: String,
        generation: u64,
        request_id: u64,
        option: String,
        title: String,
        digest: Option<String>,
    ) -> Result<(), ClientError> {
        self.act(Action::AllowPermission {
            thread: id(&thread)?,
            generation,
            request_id,
            option_id: option,
            title,
            call: digest,
        })
        .await
        .map(drop)
    }

    pub async fn reject(
        &self,
        thread: String,
        generation: u64,
        request_id: u64,
        option: Option<String>,
    ) -> Result<(), ClientError> {
        self.done(Request::RejectPermission {
            thread: id(&thread)?,
            generation,
            request_id,
            option_id: option,
        })
        .await
    }

    /// What a merge that waits would bring in now.
    pub async fn merge_review(&self, swarm: String, handle: String) -> Result<Review, ClientError> {
        let swarm = id(&swarm)?;
        match self.ask(Request::MergeReview { swarm, handle }).await? {
            Response::Review { review: found } => Ok(review(found)),
            _ => Err(unexpected()),
        }
    }

    /// One file of a review.
    pub async fn merge_diff(
        &self,
        swarm: String,
        handle: String,
        work: Work,
        path: String,
    ) -> Result<Vec<DiffLine>, ClientError> {
        let request = Request::MergeDiff {
            swarm: id(&swarm)?,
            handle,
            work: work.into(),
            path,
        };
        match self.ask(request).await? {
            Response::Diff { patch } => Ok(patch_lines(&patch)),
            _ => Err(unexpected()),
        }
    }

    /// Merges what was reviewed, or nothing if that changed: takes Face ID.
    pub async fn approve_merge(
        &self,
        swarm: String,
        handle: String,
        task: u32,
        work: Work,
    ) -> Result<(), ClientError> {
        let swarm = id(&swarm)?;
        self.act(Action::ApproveMerge {
            swarm,
            handle,
            task,
            work: work.into(),
        })
        .await
        .map(drop)
    }

    pub async fn decline_merge(&self, swarm: String, handle: String) -> Result<(), ClientError> {
        let swarm = id(&swarm)?;
        self.done(Request::DeclineMerge { swarm, handle }).await
    }

    /// Writes to an agent in a swarm, or to all of them.
    pub async fn write_to_swarm(
        &self,
        swarm: String,
        to: Option<String>,
        text: String,
    ) -> Result<(), ClientError> {
        let swarm = id(&swarm)?;
        self.done(Request::SwarmMessage { swarm, to, text }).await
    }

    pub async fn dismiss_message(&self, swarm: String, seq: u64) -> Result<(), ClientError> {
        let swarm = id(&swarm)?;
        self.done(Request::DismissMessage { swarm, seq }).await
    }

    pub async fn resume_swarm(&self, swarm: String) -> Result<(), ClientError> {
        let swarm = id::<SwarmId>(&swarm)?;
        self.done(Request::ResumeSwarm { swarm }).await
    }

    pub async fn pause_swarm(&self, swarm: String) -> Result<(), ClientError> {
        let swarm = id::<SwarmId>(&swarm)?;
        self.done(Request::PauseSwarm { swarm }).await
    }

    // New threads and swarms

    pub async fn harnesses(&self, project: String) -> Result<Vec<Harness>, ClientError> {
        let project = id(&project)?;
        match self.ask(Request::Harnesses { project }).await? {
            Response::Harnesses { harnesses } => Ok(harnesses.into_iter().map(harness).collect()),
            _ => Err(unexpected()),
        }
    }

    /// Starts a thread and returns its id.
    pub async fn new_thread(
        &self,
        project: String,
        agent: AgentPick,
        text: String,
    ) -> Result<String, ClientError> {
        let request = Request::NewThread(proto::NewThread {
            project: id::<ProjectId>(&project)?,
            harness: agent.harness,
            model: agent.model,
            reasoning: agent.reasoning,
            text,
        });
        started(self.ask(request).await?)
    }

    /// Starts a swarm, with Face ID, and returns its first agent's thread.
    pub async fn new_swarm(&self, form: SwarmForm) -> Result<String, ClientError> {
        let plan = proto::NewSwarm {
            project: id(&form.project)?,
            kind: if form.led {
                helm_core::swarm::SwarmKind::Orchestrated
            } else {
                helm_core::swarm::SwarmKind::Mesh
            },
            goal: form.goal,
            agents: form.agents.into_iter().map(Into::into).collect(),
            workers: form.workers.map(Into::into),
            max_workers: form.max_workers,
            ask_before_merge: form.ask_before_merge,
        };
        started(self.act(Action::StartSwarm { plan }).await?)
    }

    // Changes

    pub async fn changes(&self, folder: Folder) -> Result<Changes, ClientError> {
        let root = folder.root()?;
        match self.ask(Request::GitStatus { root }).await? {
            Response::GitStatus { status } => Ok(changes(status)),
            _ => Err(unexpected()),
        }
    }

    pub async fn diff(
        &self,
        folder: Folder,
        path: String,
        side: Side,
    ) -> Result<Vec<DiffLine>, ClientError> {
        let request = Request::GitDiff {
            root: folder.root()?,
            path,
            side: side.into(),
        };
        match self.ask(request).await? {
            Response::Diff { patch } => Ok(patch_lines(&patch)),
            _ => Err(unexpected()),
        }
    }

    /// Everything in the folder that isn't committed yet.
    pub async fn folder_review(&self, folder: Folder) -> Result<Review, ClientError> {
        let root = folder.root()?;
        match self.ask(Request::FolderReview { root }).await? {
            Response::Review { review: found } => Ok(review(found)),
            _ => Err(unexpected()),
        }
    }

    /// One file of that review.
    pub async fn folder_diff(
        &self,
        folder: Folder,
        work: Work,
        path: String,
    ) -> Result<Vec<DiffLine>, ClientError> {
        let request = Request::FolderDiff {
            root: folder.root()?,
            work: work.into(),
            path,
        };
        match self.ask(request).await? {
            Response::Diff { patch } => Ok(patch_lines(&patch)),
            _ => Err(unexpected()),
        }
    }

    /// Commits what was reviewed, or nothing if that changed: takes Face ID.
    /// Returns what happened, to show.
    pub async fn commit_all(
        &self,
        folder: Folder,
        message: String,
        work: Work,
    ) -> Result<String, ClientError> {
        let root = folder.root()?;
        said(
            self.act(Action::CommitAll {
                root,
                message,
                work: work.into(),
            })
            .await?,
        )
    }

    pub async fn stage(&self, folder: Folder, paths: Vec<String>) -> Result<(), ClientError> {
        let root = folder.root()?;
        self.done(Request::Stage { root, paths }).await
    }

    pub async fn unstage(&self, folder: Folder, paths: Vec<String>) -> Result<(), ClientError> {
        let root = folder.root()?;
        self.done(Request::Unstage { root, paths }).await
    }

    /// Commits what's staged, if that's still `tree`: takes Face ID.
    /// Returns what happened, to show.
    pub async fn commit(
        &self,
        folder: Folder,
        message: String,
        tree: String,
    ) -> Result<String, ClientError> {
        let root = folder.root()?;
        said(
            self.act(Action::Commit {
                root,
                message,
                tree,
            })
            .await?,
        )
    }

    /// Pushes `branch`, if it's still at `head`: takes Face ID.
    pub async fn push(
        &self,
        folder: Folder,
        branch: String,
        head: String,
    ) -> Result<String, ClientError> {
        let root = folder.root()?;
        said(self.act(Action::Push { root, branch, head }).await?)
    }
}

impl HelmClient {
    pub(crate) async fn ask(&self, request: Request) -> Result<Response, ClientError> {
        let inner = self.inner.clone();
        RUNTIME
            .spawn(async move { inner.ask(request).await })
            .await
            .map_err(ClientError::failed)?
    }

    pub(crate) async fn done(&self, request: Request) -> Result<(), ClientError> {
        self.ask(request).await.map(drop)
    }

    pub(crate) async fn act(&self, action: Action) -> Result<Response, ClientError> {
        let inner = self.inner.clone();
        RUNTIME
            .spawn(async move { inner.act(action).await })
            .await
            .map_err(ClientError::failed)?
    }
}

impl Drop for HelmClient {
    fn drop(&mut self) {
        self.stop();
    }
}

pub(crate) fn unexpected() -> ClientError {
    ClientError::failed("Helm on your computer answered with something else.")
}

fn started(response: Response) -> Result<String, ClientError> {
    match response {
        Response::Thread { thread } => Ok(thread.to_string()),
        _ => Err(unexpected()),
    }
}

fn said(response: Response) -> Result<String, ClientError> {
    match response {
        Response::Message { text } => Ok(text),
        _ => Err(unexpected()),
    }
}

/// The computer's own "no".
fn refused(error: DeviceError) -> ClientError {
    match error {
        DeviceError::Refused(error) if matches!(error.code, ErrorCode::Stale | ErrorCode::Gone) => {
            ClientError::Changed {
                message: error.message,
            }
        }
        DeviceError::Unreachable(_) | DeviceError::Lost(_) => ClientError::Offline {
            message: error.to_string(),
        },
        error => ClientError::failed(error),
    }
}

/// Marks every try of one request.
fn once() -> String {
    Bytes::from(random::<16>()).hex()
}

impl Inner {
    fn say(&self, what: Changed) {
        self.listener.changed(what);
    }

    fn set_link(&self, link: Link) {
        {
            let mut state = lock(&self.state);
            if state.link == link {
                return;
            }
            state.link = link;
        }
        self.say(Changed::Link);
    }

    async fn run(&self, mut stopped: watch::Receiver<bool>) {
        let endpoint = tokio::select! {
            endpoint = self.bind() => endpoint,
            _ = stopped.changed() => None,
        };
        if let Some(endpoint) = endpoint {
            tokio::select! {
                _ = self.stay_connected(&endpoint) => {
                    // It was refused: that stays on screen until the app
                    // stops trying.
                    let _ = stopped.changed().await;
                }
                _ = stopped.changed() => {}
            }
            if let Some(session) = self.session.send_replace(None) {
                session.close();
            }
            // Says goodbye, which can take a while on a bad network.
            RUNTIME.spawn(async move { endpoint.close().await });
        }
        self.set_link(Link::Stopped);
    }

    async fn bind(&self) -> Option<Endpoint> {
        self.set_link(Link::Connecting);
        loop {
            let relay = net::relay_for(&lock(&self.state).host.address);
            match net::bind(&self.identity, &relay, Vec::new()).await {
                Ok(endpoint) => return Some(endpoint),
                Err(error) => self.set_link(Link::Offline {
                    message: error.to_string(),
                }),
            }
            sleep(Duration::from_secs(2)).await;
        }
    }

    /// Returns when trying again won't help.
    async fn stay_connected(&self, endpoint: &Endpoint) {
        let mut nudged = self.nudges.subscribe();
        let mut tries = 0;
        loop {
            let host = lock(&self.state).host.clone();
            let error = match device::connect(endpoint, &host).await {
                Ok(session) => {
                    tries = 0;
                    self.online(Arc::new(session)).await
                }
                Err(error) => error,
            };
            let message = error.to_string();
            if matches!(
                error,
                DeviceError::NotPaired | DeviceError::WrongHost | DeviceError::Version
            ) {
                self.set_link(Link::Refused { message });
                return;
            }
            tracing::info!(%error, tries, "not connected");
            self.set_link(match error {
                // Usually back in a moment.
                DeviceError::Lost(_) if tries == 0 => Link::Connecting,
                _ => Link::Offline { message },
            });
            let wait = RETRY[tries.min(RETRY.len() - 1)];
            tries += 1;
            tokio::select! {
                _ = sleep(Duration::from_secs(wait)), if tries > 1 => {}
                _ = sleep(Duration::from_millis(200)), if tries == 1 => {}
                _ = nudged.changed() => {}
            }
        }
    }

    /// Uses a connection until it goes, and says why it did.
    async fn online(&self, session: Arc<Session>) -> DeviceError {
        {
            let mut state = lock(&self.state);
            state.host.address = session.address.clone();
            state.host.info = session.info.clone();
        }
        self.say(Changed::Computer);
        // Both at once, so a thread that's opened meanwhile is asked for
        // once: here, or by `open_thread` if that finds the connection.
        let open: Vec<ThreadId> = {
            let mut state = lock(&self.state);
            self.session.send_replace(Some(session.clone()));
            let open = state.open.iter_mut().map(|(thread, open)| {
                open.asked_again = false;
                *thread
            });
            open.collect()
        };
        self.set_link(Link::Online {
            relayed: session.is_relayed(),
        });
        self.tell(Request::Overview);
        for thread in open {
            self.subscribe_on(session.clone(), thread, false);
        }
        let watch_path = async {
            loop {
                sleep(PATH_CHECK).await;
                self.set_link(Link::Online {
                    relayed: session.is_relayed(),
                });
            }
        };
        // Reading isn't stopped halfway: only the connection's end ends it.
        let read = async {
            loop {
                match session.next_push().await {
                    Ok(push) => self.pushed(push),
                    Err(error) => return error,
                }
            }
        };
        let error = tokio::select! {
            error = read => error,
            () = watch_path => unreachable!("it never ends"),
        };
        self.session.send_replace(None);
        error
    }

    fn pushed(&self, push: Push) {
        let mut said = Vec::new();
        let mut again = None;
        {
            let mut state = lock(&self.state);
            match push {
                Push::Overview { overview } => {
                    state.overview = overview;
                    said.push(Changed::Lists);
                }
                Push::Threads { threads } => {
                    for info in threads {
                        let known = state
                            .overview
                            .threads
                            .iter_mut()
                            .find(|known| known.id == info.id);
                        if let Some(known) = known {
                            *known = info;
                        }
                    }
                    said.push(Changed::Lists);
                }
                Push::Waiting { items } => {
                    state.overview.waiting = items;
                    said.push(Changed::Lists);
                }
                Push::Snapshot(part) => {
                    let thread = part.thread;
                    if let Some(open) = state.open.get_mut(&thread) {
                        let applied = open.replica.snapshot(part);
                        again = open.noted(thread, applied, &mut said);
                    }
                }
                Push::Events {
                    thread,
                    from,
                    next,
                    events,
                } => {
                    if let Some(open) = state.open.get_mut(&thread) {
                        let applied = open.replica.events(from, next, &events);
                        again = open.noted(thread, applied, &mut said);
                    }
                }
                Push::ThreadState {
                    thread,
                    state: news,
                } => {
                    if let Some(open) = state.open.get_mut(&thread) {
                        open.state = Some(news);
                        said.push(Changed::Thread {
                            thread: thread.to_string(),
                        });
                    }
                }
            }
        }
        if let Some(thread) = again {
            self.subscribe(thread, false);
        }
        for what in said {
            self.say(what);
        }
    }

    /// (Re)starts following an open thread from where the phone is, or
    /// `whole`, with its transcript again.
    fn subscribe(&self, thread: ThreadId, whole: bool) {
        let session = self.session.borrow().clone();
        if let Some(session) = session {
            self.subscribe_on(session, thread, whole);
        }
    }

    fn subscribe_on(&self, session: Arc<Session>, thread: ThreadId, whole: bool) {
        let request = {
            let state = lock(&self.state);
            let Some(open) = state.open.get(&thread) else {
                return;
            };
            Request::Subscribe {
                thread,
                cursor: open.replica.cursor().filter(|_| !whole),
                limit: open.limit.max(PAGE),
            }
        };
        self.tell_on(session, request);
    }

    /// Asks for something whose answer doesn't matter, if there's a
    /// connection. What a new connection needs is asked for again anyway.
    fn tell(&self, request: Request) {
        let session = self.session.borrow().clone();
        if let Some(session) = session {
            self.tell_on(session, request);
        }
    }

    fn tell_on(&self, session: Arc<Session>, request: Request) {
        RUNTIME.spawn(async move {
            if let Err(error) = session.request(request, None).await {
                tracing::debug!(%error, "a request without an answer failed");
            }
        });
    }

    /// The connection, waited for until `deadline`.
    async fn connected(&self, deadline: Instant) -> Result<Arc<Session>, ClientError> {
        if let Link::Refused { message } = &lock(&self.state).link {
            return Err(ClientError::Failed {
                message: message.clone(),
            });
        }
        let mut sessions = self.session.subscribe();
        let live = |session: &Option<Arc<Session>>| {
            session.as_ref().is_some_and(|session| !session.is_closed())
        };
        let found = timeout_at(deadline, sessions.wait_for(live)).await;
        if let Ok(Ok(session)) = found {
            return Ok(session.clone().expect("just checked"));
        }
        Err(ClientError::Offline {
            message: match &lock(&self.state).link {
                Link::Offline { message } | Link::Refused { message } => message.clone(),
                _ => "Your computer can't be reached now. Nothing was sent.".into(),
            },
        })
    }

    async fn ask(&self, request: Request) -> Result<Response, ClientError> {
        let deadline = Instant::now() + PATIENCE;
        let once = request.describe().map(|_| once());
        loop {
            let session = self.connected(deadline).await?;
            match session.request(request.clone(), once.clone()).await {
                Ok(response) => return Ok(response),
                // The same mark goes with the next try, so it's done once.
                Err(DeviceError::Lost(_)) if Instant::now() < deadline => {
                    sleep(Duration::from_millis(100)).await;
                }
                Err(DeviceError::Lost(_)) if once.is_some() => return Err(uncertain()),
                Err(error) => return Err(refused(error)),
            }
        }
    }

    async fn act(&self, action: Action) -> Result<Response, ClientError> {
        let session = self.connected(Instant::now() + PATIENCE).await?;
        let reason = action.describe();
        let action = serde_json::to_string(&action).map_err(ClientError::failed)?;
        let (counter, message) = session.to_sign(&action);
        let signer = self.signer.clone();
        let signatures = tokio::task::spawn_blocking(move || signer.sign(message, reason))
            .await
            .map_err(ClientError::failed)?
            .map_err(|error| match error {
                SignerError::Cancelled => ClientError::Cancelled,
                SignerError::Failed { message } => ClientError::Failed { message },
            })?;
        if session.is_closed() {
            // The signatures are only good for that connection.
            return Err(ClientError::Offline {
                message: "The connection changed meanwhile, so nothing was done. Try again.".into(),
            });
        }
        let signed = Signed {
            action,
            counter,
            p256: signatures.p256.into(),
            mldsa: signatures.mldsa.into(),
        };
        match session.signed(signed, Some(once())).await {
            Ok(response) => Ok(response),
            Err(DeviceError::Lost(_)) => Err(uncertain()),
            Err(error) => Err(refused(error)),
        }
    }
}

impl Open {
    /// Notes what a push changed. Returns the thread when it has to be asked
    /// for again.
    fn noted(
        &mut self,
        thread: ThreadId,
        applied: Applied,
        said: &mut Vec<Changed>,
    ) -> Option<ThreadId> {
        let from = match applied {
            Applied::Nothing => return None,
            Applied::Lost => {
                return (!std::mem::replace(&mut self.asked_again, true)).then_some(thread);
            }
            Applied::Everything => 0,
            Applied::From(index) => self.replica.omitted() + index as u32,
        };
        self.asked_again = false;
        let name = thread.to_string();
        said.push(Changed::Entries {
            thread: name.clone(),
            from,
        });
        // The plan, the settings and how full the context is.
        said.push(Changed::Thread { thread: name });
        None
    }
}

fn uncertain() -> ClientError {
    ClientError::Uncertain {
        message: "The connection was lost before your computer answered. Check whether it was \
                  done before you try again."
            .into(),
    }
}

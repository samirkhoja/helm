use serde::{Deserialize, Serialize};

/// What a thread is doing now.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThreadStatus {
    /// No message sent yet; the agent starts with the first one.
    Draft,
    /// Restored from disk; the next prompt reconnects to the agent.
    Dormant,
    /// The agent process is starting.
    Starting,
    Idle,
    Running,
    /// Waiting for the human to answer a permission request.
    NeedsApproval,
    /// The agent needs the human to sign in before it can start.
    NeedsSignIn,
    /// The agent could not start or crashed.
    Failed,
    /// The agent process ended.
    Exited,
}

impl ThreadStatus {
    pub fn is_busy(self) -> bool {
        matches!(
            self,
            ThreadStatus::Starting | ThreadStatus::Running | ThreadStatus::NeedsApproval
        )
    }

    pub fn label(self) -> &'static str {
        match self {
            ThreadStatus::Draft => "New",
            ThreadStatus::Dormant => "Not running",
            ThreadStatus::Starting => "Starting",
            ThreadStatus::Idle => "Ready",
            ThreadStatus::Running => "Working",
            ThreadStatus::NeedsApproval => "Needs approval",
            ThreadStatus::NeedsSignIn => "Sign-in required",
            ThreadStatus::Failed => "Failed",
            ThreadStatus::Exited => "Ended",
        }
    }
}

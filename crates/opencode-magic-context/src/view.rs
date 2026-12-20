//! Session presentation and command planning contracts.
use crate::{
    events::ServerId,
    rpc::RpcOutcome,
    snapshot::{Snapshot, SnapshotError},
    wire::{Claim, Command, Node},
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ChatState {
    /// No native ID is available, or the process has not been recognised.
    Waiting,
    ServiceMissing,
    Unavailable {
        message: String,
        incompatible: bool,
    },
    Live {
        endpoint: ServerId,
    },
    Stopped,
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Capabilities {
    pub recomp: bool,
    pub flush: bool,
    pub dream: bool,
    pub embed: bool,
    pub wrapup: bool,
}
#[derive(Clone, Debug, PartialEq)]
pub struct ChatView {
    pub session: String,
    pub native: Option<String>,
    pub state: ChatState,
    pub snapshot: Option<Snapshot>,
    pub snapshot_error: Option<SnapshotError>,
    pub capabilities: Capabilities,
    pub generation: u64,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EmbedAction {
    Status,
    Start,
    Pause,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReplyKind {
    Flush,
    Dream,
    Embed(EmbedAction),
    Recomp,
    Wrapup,
}
#[derive(Clone, Debug, PartialEq)]
pub enum CommandPlan {
    Done {
        ok: bool,
        message: Option<String>,
    },
    Call {
        method: &'static str,
        params: serde_json::Value,
        reply: ReplyKind,
    },
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Outcome {
    pub ok: bool,
    pub message: Option<String>,
    pub notify: Option<(String, String)>,
}
pub trait Presenter {
    fn space(&self, v: &ChatView) -> Vec<Node>;
    fn commands(&self, v: &ChatView) -> Vec<Command>;
    fn claims(&self, v: &ChatView) -> Vec<Claim>;
    fn plan_command(&self, v: &ChatView, command: &str) -> CommandPlan;
    fn plan_action(&self, v: &ChatView, action: &str, path: &[String]) -> CommandPlan;
    fn map_reply(&self, kind: ReplyKind, reply: &RpcOutcome) -> Outcome;
    fn capabilities_from(&self, replies: &[(&'static str, RpcOutcome)]) -> Capabilities;
    fn probe_methods(&self) -> [&'static str; 5];
}

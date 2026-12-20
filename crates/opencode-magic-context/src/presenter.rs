//! Presentation coordination.
use crate::{
    commands,
    rpc::RpcOutcome,
    sidebar,
    view::{Capabilities, ChatView, CommandPlan, Outcome, Presenter, ReplyKind},
    wire::{Claim, Command, Node},
};

#[derive(Default)]
pub struct MagicPresenter;

impl Presenter for MagicPresenter {
    fn space(&self, v: &ChatView) -> Vec<Node> {
        sidebar::space(v)
    }
    fn commands(&self, v: &ChatView) -> Vec<Command> {
        commands::command_list(v)
    }
    fn claims(&self, v: &ChatView) -> Vec<Claim> {
        commands::claim_list(v)
    }
    fn plan_command(&self, v: &ChatView, command: &str) -> CommandPlan {
        commands::plan_command(v, command)
    }
    fn plan_action(&self, v: &ChatView, action: &str, path: &[String]) -> CommandPlan {
        commands::plan_action(v, action, path)
    }
    fn map_reply(&self, kind: ReplyKind, reply: &RpcOutcome) -> Outcome {
        commands::map_reply(kind, reply)
    }
    fn capabilities_from(&self, replies: &[(&'static str, RpcOutcome)]) -> Capabilities {
        commands::capabilities_from(replies)
    }
    fn probe_methods(&self) -> [&'static str; 5] {
        commands::probe_methods()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::view::ChatState;

    #[test]
    fn delegates_waiting_view() {
        let view = ChatView {
            session: "chat".into(),
            native: None,
            state: ChatState::Waiting,
            snapshot: None,
            snapshot_error: None,
            capabilities: Capabilities::default(),
            generation: 0,
        };
        let presenter = MagicPresenter;
        assert_eq!(presenter.space(&view), sidebar::space(&view));
        assert_eq!(presenter.commands(&view), commands::command_list(&view));
        assert_eq!(presenter.claims(&view), commands::claim_list(&view));
        assert_eq!(
            presenter.plan_command(&view, "ctx-status"),
            commands::plan_command(&view, "ctx-status")
        );
        assert_eq!(presenter.probe_methods(), commands::probe_methods());
    }
}

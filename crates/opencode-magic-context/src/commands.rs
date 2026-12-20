//! Commands, claims and pure service-call planning.
use crate::{
    rpc::RpcOutcome,
    view::{Capabilities, ChatState, ChatView, CommandPlan, EmbedAction, Outcome, ReplyKind},
    wire::{Claim, Command, Layer, Opt},
};
use serde_json::{Value, json};

pub fn probe_methods() -> [&'static str; 5] {
    ["recomp", "flush", "dream", "embed", "wrapup"]
}

pub fn capabilities_from(replies: &[(&'static str, RpcOutcome)]) -> Capabilities {
    let available = |method| {
        replies
            .iter()
            .any(|(name, reply)| *name == method && reply.is_handler_answer())
    };
    Capabilities {
        recomp: available("recomp"),
        flush: available("flush"),
        dream: available("dream"),
        embed: available("embed"),
        wrapup: available("wrapup"),
    }
}

fn count(view: &ChatView) -> Option<u64> {
    if view.snapshot_error.is_some() {
        return None;
    }
    view.snapshot
        .as_ref()
        .and_then(|snapshot| snapshot.compartment_count())
}
fn available(view: &ChatView, command: &str) -> bool {
    if command == "ctx-status" {
        return true;
    }
    if !matches!(view.state, ChatState::Live { .. }) || view.native.as_deref().is_none_or(str::is_empty) {
        return false;
    }
    match command {
        "ctx-recomp" => view.capabilities.recomp && count(view).is_some(),
        "ctx-flush" => view.capabilities.flush,
        "ctx-dream" => view.capabilities.dream,
        "ctx-embed" => view.capabilities.embed,
        "ctx-wrapup" => view.capabilities.wrapup,
        _ => false,
    }
}
fn option(id: &str, label: &str, marked: bool) -> Opt {
    Opt {
        id: id.into(),
        label: label.into(),
        detail: None,
        marked,
        next: None,
    }
}
pub fn command_list(view: &ChatView) -> Vec<Command> {
    [
        ("ctx-status", "Context status"),
        ("ctx-recomp", "Rebuild context"),
        ("ctx-flush", "Flush context"),
        ("ctx-dream", "Dream"),
        ("ctx-embed", "Embed history"),
        ("ctx-wrapup", "Wrap up context"),
    ]
    .into_iter()
    .filter(|(id, _)| available(view, id))
    .map(|(id, label)| {
        let choice = match id {
            "ctx-recomp" => count(view).map(|n| Layer {
                title: ["Rebuild ", &n.to_string(), " compartments?"].concat(),
                options: vec![option("rebuild", "Rebuild", false), option("cancel", "Cancel", false)],
            }),
            "ctx-embed" => Some(Layer {
                title: "Embed history".into(),
                options: vec![
                    option("status", "Status", true),
                    option("start", "Start", false),
                    option("pause", "Pause", false),
                ],
            }),
            _ => None,
        };
        Command {
            id: id.into(),
            label: label.into(),
            slash: ["/", id].concat(),
            choice,
        }
    })
    .collect()
}
pub fn claim_list(view: &ChatView) -> Vec<Claim> {
    command_list(view)
        .into_iter()
        .map(|command| Claim {
            harness_command: command.id.clone(),
            command: command.id,
        })
        .collect()
}
fn done(ok: bool, message: Option<&str>) -> CommandPlan {
    CommandPlan::Done {
        ok,
        message: message.map(str::to_owned),
    }
}
fn unavailable(view: &ChatView, command: &str) -> CommandPlan {
    if command == "ctx-recomp" && matches!(view.state, ChatState::Live { .. }) && count(view).is_none() {
        done(false, Some("Compartment count is not available yet"))
    } else {
        done(false, Some("Command is unavailable for this session"))
    }
}
fn call(method: &'static str, params: Value, reply: ReplyKind) -> CommandPlan {
    CommandPlan::Call { method, params, reply }
}
pub fn plan_command(view: &ChatView, command: &str) -> CommandPlan {
    if !available(view, command) {
        return unavailable(view, command);
    }
    if command == "ctx-status" {
        return done(true, None);
    }
    let Some(native) = view.native.as_deref() else {
        return unavailable(view, command);
    };
    match command {
        "ctx-recomp" | "ctx-embed" => done(true, None),
        "ctx-flush" => call("flush", json!({"sessionId":native}), ReplyKind::Flush),
        "ctx-dream" => call("dream", json!({"sessionId":native}), ReplyKind::Dream),
        "ctx-wrapup" => call(
            "wrapup",
            json!({"sessionId":native,"messagesToKeep":20,"historyHandoff":true}),
            ReplyKind::Wrapup,
        ),
        _ => unavailable(view, command),
    }
}
pub fn plan_action(view: &ChatView, action: &str, path: &[String]) -> CommandPlan {
    if !available(view, action) {
        return unavailable(view, action);
    }
    let Some(native) = view.native.as_deref() else {
        return unavailable(view, action);
    };
    let [choice] = path else {
        return done(false, Some("Invalid picker choice"));
    };
    match (action, choice.as_str()) {
        ("ctx-recomp", "cancel") => done(true, None),
        ("ctx-recomp", "rebuild") => call(
            "recomp",
            json!({"sessionId":native,"historyHandoff":true}),
            ReplyKind::Recomp,
        ),
        ("ctx-embed", "status" | "start" | "pause") => {
            let kind = match choice.as_str() {
                "status" => EmbedAction::Status,
                "start" => EmbedAction::Start,
                _ => EmbedAction::Pause,
            };
            call(
                "embed",
                json!({"sessionId":native,"action":choice}),
                ReplyKind::Embed(kind),
            )
        }
        _ => done(false, Some("Invalid picker choice")),
    }
}
pub fn map_reply(kind: ReplyKind, reply: &RpcOutcome) -> Outcome {
    let (ok, message) = match reply {
        RpcOutcome::Error { message, .. } => (false, Some(message.clone())),
        RpcOutcome::Unauthorized | RpcOutcome::Unavailable(_) => (false, Some("Service did not answer".into())),
        RpcOutcome::Invalid(_) => (false, Some("Service reply could not be read".into())),
        RpcOutcome::Ok(body) if body.get("ok").and_then(Value::as_bool) != Some(true) => (
            false,
            Some(
                body.get("error")
                    .or_else(|| body.get("message"))
                    .and_then(Value::as_str)
                    .unwrap_or("Invalid service response")
                    .to_owned(),
            ),
        ),
        RpcOutcome::Ok(body) => {
            let message = body
                .get("message")
                .and_then(Value::as_str)
                .map(str::to_owned)
                .or_else(|| match kind {
                    ReplyKind::Recomp => Some("History rebuild started".into()),
                    ReplyKind::Wrapup => Some("Wrapup started".into()),
                    ReplyKind::Embed(EmbedAction::Start) => Some("Embedding started".into()),
                    _ => None,
                });
            (true, message)
        }
    };
    Outcome {
        ok,
        message,
        notify: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{events::ServerId, snapshot};
    fn view() -> ChatView {
        let snapshot = snapshot::parse(&json!({"usagePercentage":1,"inputTokens":1,"contextLimit":1,"executeThreshold":1,"systemPromptTokens":1,"docsTokens":1,"compartmentTokens":1,"compartmentCount":4,"factTokens":1,"memoryTokens":1,"memoryBlockCount":1,"profileTokens":1,"conversationTokens":1,"toolCallTokens":1,"toolDefinitionTokens":1,"pendingOpsCount":1,"memoryCount":1})).unwrap();
        ChatView {
            session: "chat".into(),
            native: Some("native".into()),
            state: ChatState::Live {
                endpoint: ServerId {
                    instance: "i".into(),
                    pid: 1,
                    port: 1,
                },
            },
            snapshot: Some(snapshot),
            snapshot_error: None,
            capabilities: Capabilities {
                recomp: true,
                flush: true,
                dream: true,
                embed: true,
                wrapup: true,
            },
            generation: 0,
        }
    }
    #[test]
    fn commands_claims_and_gating() {
        let mut v = view();
        assert_eq!(command_list(&v).len(), 6);
        assert_eq!(claim_list(&v).len(), 6);
        let commands = command_list(&v);
        assert!(
            commands[1]
                .choice
                .as_ref()
                .unwrap()
                .title
                .contains("4 compartments")
        );
        assert!(commands[4].choice.as_ref().unwrap().options[0].marked);
        v.capabilities.flush = false;
        assert!(!claim_list(&v).iter().any(|c| c.command == "ctx-flush"));
        v.state = ChatState::Waiting;
        assert_eq!(command_list(&v).len(), 1);
        assert_eq!(plan_command(&v, "ctx-status"), done(true, None));
        for id in ["ctx-recomp", "ctx-flush", "ctx-dream", "ctx-embed", "ctx-wrapup"] {
            assert!(matches!(plan_command(&v, id), CommandPlan::Done { ok: false, .. }));
        }
    }
    #[test]
    fn snapshot_error_withdraws_recomp_and_rejects_plans() {
        let mut v = view();
        v.snapshot_error = Some(snapshot::SnapshotError::ServiceError("snapshot failed".into()));
        assert!(v.snapshot.is_some());
        assert!(!command_list(&v).iter().any(|c| c.id == "ctx-recomp"));
        assert!(!claim_list(&v).iter().any(|c| c.command == "ctx-recomp"));
        let expected = done(false, Some("Compartment count is not available yet"));
        assert_eq!(plan_command(&v, "ctx-recomp"), expected);
        assert_eq!(plan_action(&v, "ctx-recomp", &["rebuild".into()]), expected);
        assert_eq!(plan_action(&v, "ctx-recomp", &["cancel".into()]), expected);
    }
    #[test]
    fn plans_commands_and_choices() {
        let v = view();
        assert_eq!(plan_command(&v, "ctx-status"), done(true, None));
        assert_eq!(plan_command(&v, "ctx-recomp"), done(true, None));
        assert_eq!(plan_command(&v, "ctx-embed"), done(true, None));
        assert_eq!(
            plan_command(&v, "ctx-flush"),
            call("flush", json!({"sessionId":"native"}), ReplyKind::Flush)
        );
        assert_eq!(
            plan_command(&v, "ctx-dream"),
            call("dream", json!({"sessionId":"native"}), ReplyKind::Dream)
        );
        assert_eq!(
            plan_command(&v, "ctx-wrapup"),
            call(
                "wrapup",
                json!({"sessionId":"native","messagesToKeep":20,"historyHandoff":true}),
                ReplyKind::Wrapup
            )
        );
        assert_eq!(plan_action(&v, "ctx-recomp", &["cancel".into()]), done(true, None));
        assert_eq!(
            plan_action(&v, "ctx-recomp", &["rebuild".into()]),
            call(
                "recomp",
                json!({"sessionId":"native","historyHandoff":true}),
                ReplyKind::Recomp
            )
        );
        for (name, kind) in [
            ("status", EmbedAction::Status),
            ("start", EmbedAction::Start),
            ("pause", EmbedAction::Pause),
        ] {
            assert_eq!(
                plan_action(&v, "ctx-embed", &[name.into()]),
                call(
                    "embed",
                    json!({"sessionId":"native","action":name}),
                    ReplyKind::Embed(kind)
                )
            );
        }
        for path in [vec![], vec!["bad".into()], vec!["status".into(), "extra".into()]] {
            assert!(matches!(
                plan_action(&v, "ctx-embed", &path),
                CommandPlan::Done { ok: false, .. }
            ));
        }
        let mut missing = v;
        missing.snapshot.as_mut().unwrap().compartment_count = None;
        assert!(!command_list(&missing).iter().any(|c| c.id == "ctx-recomp"));
        assert!(matches!(
            plan_command(&missing, "ctx-recomp"),
            CommandPlan::Done { ok: false, .. }
        ));
        assert!(matches!(
            plan_action(&missing, "ctx-recomp", &["rebuild".into()]),
            CommandPlan::Done { ok: false, .. }
        ));
        missing.native = None;
        assert!(matches!(
            plan_command(&missing, "ctx-flush"),
            CommandPlan::Done { ok: false, .. }
        ));
    }
    #[test]
    fn replies_and_probes() {
        let caps = capabilities_from(&[
            (
                "recomp",
                RpcOutcome::Error {
                    message: "no session".into(),
                    not_found: false,
                },
            ),
            (
                "flush",
                RpcOutcome::Error {
                    message: "missing".into(),
                    not_found: true,
                },
            ),
            ("dream", RpcOutcome::Unavailable("timeout".into())),
        ]);
        assert!(caps.recomp && !caps.flush && !caps.dream);
        let error = map_reply(
            ReplyKind::Flush,
            &RpcOutcome::Error {
                message: "refused".into(),
                not_found: false,
            },
        );
        assert!(!error.ok && error.message.as_deref() == Some("refused"));
        assert!(
            map_reply(ReplyKind::Dream, &RpcOutcome::Unavailable("timeout".into()))
                .message
                .unwrap()
                .contains("did not answer")
        );
        let invalid = map_reply(ReplyKind::Dream, &RpcOutcome::Invalid("bad response".into()));
        assert!(!invalid.ok && invalid.message.as_deref() == Some("Service reply could not be read"));
        assert_eq!(
            map_reply(
                ReplyKind::Flush,
                &RpcOutcome::Ok(json!({"ok":true,"message":"flushed"}))
            )
            .message
            .as_deref(),
            Some("flushed")
        );
        for kind in [
            ReplyKind::Dream,
            ReplyKind::Embed(EmbedAction::Status),
            ReplyKind::Embed(EmbedAction::Pause),
        ] {
            assert_eq!(
                map_reply(kind, &RpcOutcome::Ok(json!({"ok":true,"message":"service text"})))
                    .message
                    .as_deref(),
                Some("service text")
            );
        }
        for kind in [
            ReplyKind::Recomp,
            ReplyKind::Wrapup,
            ReplyKind::Embed(EmbedAction::Start),
        ] {
            assert!(
                map_reply(kind, &RpcOutcome::Ok(json!({"ok":true})))
                    .message
                    .unwrap()
                    .contains("started")
            );
        }
    }
}

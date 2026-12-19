//! Sidebar rendering.
use std::fmt::Write;
use crate::{snapshot::{Snapshot, SnapshotError}, view::{ChatState, ChatView}, wire::{Color, Node, Tone}};

fn text(value: impl Into<String>, tone: Tone, color: Option<Color>) -> Node { Node::Text { text: value.into(), tone, color } }
fn row(label: impl Into<String>, detail: impl Into<String>, detail_color: Option<Color>) -> Node { Node::Row { label: label.into(), detail: Some(detail.into()), color: None, detail_color } }
fn compact(n: u64) -> String {
    if n < 1000 { return n.to_string(); }
    let (divisor, suffix) = if n >= 1_000_000 { (1_000_000.0, "M") } else { (1000.0, "k") };
    let mut out = String::new(); let _ = write!(out, "{:.1}{suffix}", n as f64 / divisor); out
}
fn percent(n: f64) -> String { let mut out = String::new(); let _ = write!(out, "{n:.1}%"); out }
fn count(rows: &mut Vec<Node>, label: &str, n: Option<u64>) { if let Some(n) = n { rows.push(row(label, n.to_string(), None)); } }
fn tokens(rows: &mut Vec<Node>, label: &str, n: Option<u64>) { if let Some(n) = n { rows.push(row(label, compact(n), None)); } }
fn warning(rows: &mut Vec<Node>, message: impl Into<String>) { rows.push(text(message, Tone::Normal, Some(Color::Yellow))); }
fn pair(a: Option<u64>, b: Option<u64>) -> Option<String> {
    match (a,b) { (Some(a),Some(b)) => Some([a.to_string(),b.to_string()].join(" / ")), (Some(a),None) | (None,Some(a)) => Some(a.to_string()), _ => None }
}
fn snapshot_rows(s: &Snapshot) -> Vec<Node> {
    let mut rows = Vec::new();
    if s.compaction_enabled == Some(false) {
        if let Some(n) = s.native_context_usage_percentage { rows.push(row("Context", percent(n), None)); }
        count(&mut rows, "Memories", s.memory_count); count(&mut rows, "Notes", s.session_note_count);
        count(&mut rows, "Archived compartments", s.archived_compartment_count.filter(|n| *n > 0));
        count(&mut rows, "Smart Notes ready", s.ready_smart_note_count.filter(|n| *n > 0));
    } else {
        let mut detail = String::new();
        let _ = write!(detail, "{} · {} / {} · execute {}", percent(s.usage_percentage), compact(s.input_tokens), compact(s.context_limit), percent(s.execute_threshold));
        if s.execute_threshold_clamped == Some(true) { detail.push_str(" (clamped)"); }
        rows.push(row("Context", detail, (s.usage_percentage >= s.execute_threshold).then_some(Color::Yellow)));
        if let Some(n) = s.native_context_usage_percentage { rows.push(row("Native compaction", percent(n), None)); }
        tokens(&mut rows, "System", s.tokens.system); tokens(&mut rows, "Docs", s.tokens.docs);
        if let Some(n) = s.tokens.compartments {
            let mut detail = compact(n);
            if let Some(n) = s.compartment_count { let _ = write!(detail, " · {n} compartments"); }
            if let Some(n) = s.archived_compartment_count { let _ = write!(detail, " · {n} archived"); }
            rows.push(row("Compartments", detail, None));
        }
        for (label, n) in [("Facts", s.tokens.facts), ("Memories", s.tokens.memories), ("User Profile", s.tokens.user_profile), ("Conversation", s.tokens.conversation), ("Tool Calls", s.tokens.tool_calls), ("Tool Defs", s.tokens.tool_defs)] { tokens(&mut rows, label, n); }
        if s.tail_hygiene.is_some() { tokens(&mut rows, "Hygiene", s.tokens.hygiene); }
        tokens(&mut rows, "Total tokens", s.tokens.total);
        if let Some(running) = s.historian_running { rows.push(row("Historian", if running { "running" } else { "idle" }, None)); }
        if let Some(active) = s.compartment_in_progress { rows.push(row("In progress", if active { "yes" } else { "no" }, None)); }
        count(&mut rows, "Historian failures", s.historian_failure_count); count(&mut rows, "Injected memories", s.memory_block_count);
        count(&mut rows, "Memories", s.memory_count); count(&mut rows, "Queue", s.pending_ops_count);
        count(&mut rows, "Notes", s.session_note_count); count(&mut rows, "Smart Notes ready", s.ready_smart_note_count);
    }
    if let Some(p) = &s.dreamer_progress {
        let mut parts = Vec::new();
        if let Some(task) = &p.task { parts.push(task.clone()); }
        if let Some(category) = &p.category { parts.push(category.clone()); }
        if let Some(n) = pair(p.processed, p.total) { parts.push(n); }
        if let Some(n) = p.refused { let mut v = String::new(); let _ = write!(v, "{n} refused"); parts.push(v); }
        if !parts.is_empty() { rows.push(row("Dreamer current progress", parts.join(" · "), None)); }
    }
    if let Some(ms) = s.last_dreamer_run_at {
        let seconds = (ms / 1000) % 86_400; let mut v = String::new();
        let _ = write!(v, "{:02}:{:02}:{:02} UTC", seconds / 3600, seconds / 60 % 60, seconds % 60);
        rows.push(row("Dreamer last run", v, None));
    }
    if let Some(backlog) = &s.dreamer_backlog { for (name, entry) in backlog { if let Some(n) = pair(entry.pending, entry.total) { rows.push(row(["Dreamer backlog: ", name].concat(), n, None)); } } }
    if let Some(p) = &s.recomp_progress {
        for (label, value) in [("Kind", &p.kind), ("Phase", &p.phase), ("Paused", &p.paused_reason), ("Message", &p.message), ("Note", &p.note)] { if let Some(value) = value { rows.push(row(label, value.clone(), None)); } }
        if let Some(n) = pair(p.processed_messages, p.total_messages) { rows.push(row("Messages processed", n, None)); }
        count(&mut rows, "Passes", p.pass_count); count(&mut rows, "Compartments created", p.compartments_created);
    }
    if let Some(error) = &s.last_transform_error { rows.push(text(error.clone(), Tone::Error, None)); }
    if let Some(message) = &s.project_binding_warning { warning(&mut rows, message.clone()); }
    if let Some(limits) = &s.host_limitations { for limit in limits { warning(&mut rows, limit.clone()); } }
    if s.fork_history_gap == Some(true) { warning(&mut rows, "Fork history gap"); }
    if let Some(failures) = &s.dreamer_failures { for failure in failures {
        let mut parts = vec!["Dreamer failure".to_owned()];
        if let Some(task) = &failure.task { parts.push(task.clone()); } if let Some(error) = &failure.error { parts.push(error.clone()); }
        if let Some(n) = failure.retry_count { let mut v = String::new(); let _ = write!(v, "{n} retries"); parts.push(v); }
        warning(&mut rows, parts.join(": "));
    } }
    for skips in [&s.dreamer_skipped, &s.hidden_model_skips].into_iter().flatten() { for skip in skips { warning(&mut rows, ["Dreamer skipped: ", skip].concat()); } }
    rows
}

pub fn space(view: &ChatView) -> Vec<Node> {
    let children = match &view.state {
        ChatState::Waiting => vec![text("Gathering context information…", Tone::Muted, None)],
        ChatState::ServiceMissing => vec![text("Magic Context is not running for this chat's project", Tone::Muted, None)],
        ChatState::Stopped => vec![text("Magic Context service stopped", Tone::Muted, None)],
        ChatState::Unavailable { message, incompatible } => vec![text(if *incompatible { "Magic Context service replies cannot be read" } else { message }, Tone::Error, None)],
        ChatState::Live { .. } => match &view.snapshot_error {
            Some(SnapshotError::Disabled(message) | SnapshotError::Paused(message)) => vec![text(message.clone(), Tone::Muted, None)],
            Some(SnapshotError::ServiceError(message)) => vec![text(message.clone(), Tone::Error, None)],
            Some(SnapshotError::Incompatible(_)) => vec![text("Magic Context service replies cannot be read", Tone::Error, None)],
            None => view.snapshot.as_ref().map_or_else(|| vec![text("Gathering context information…", Tone::Muted, None)], snapshot_rows),
        },
    };
    vec![Node::Section { title: "Magic Context".into(), collapsible: true, collapsed: false, children, color: None, icon_color: None }]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{events::ServerId, snapshot::{Snapshot, TokenBreakdown}, view::Capabilities};

    fn view(state: ChatState) -> ChatView {
        ChatView { session: "chat".into(), native: None, state, snapshot: None, snapshot_error: None, capabilities: Capabilities::default(), generation: 0 }
    }
    fn live() -> ChatState { ChatState::Live { endpoint: ServerId { instance: "test".into(), pid: 1, port: 1 } } }
    fn snapshot() -> Snapshot {
        Snapshot { usage_percentage: 70.0, input_tokens: 1000, context_limit: 10000, execute_threshold: 70.0,
            native_context_usage_percentage: None, compaction_enabled: None, execute_threshold_clamped: None,
            compartment_count: None, archived_compartment_count: None, memory_count: None, memory_block_count: None,
            pending_ops_count: None, historian_running: None, compartment_in_progress: None, historian_failure_count: None,
            session_note_count: None, ready_smart_note_count: None, last_transform_error: None, project_binding_warning: None,
            fork_history_gap: None, last_dreamer_run_at: None,
            tokens: TokenBreakdown { system: None, docs: None, compartments: None, facts: None, memories: None, user_profile: None, conversation: None, tool_calls: None, tool_defs: None, hygiene: None, total: None },
            host_limitations: None, tail_hygiene: None, dreamer_backlog: None, dreamer_progress: None, dreamer_failures: None, dreamer_skipped: None, hidden_model_skips: None, recomp_progress: None }
    }
    fn children(view: &ChatView) -> Vec<Node> {
        let nodes = space(view); assert_eq!(nodes.len(), 1);
        let Node::Section { title, collapsible, children, .. } = &nodes[0] else { panic!("section expected") };
        assert_eq!(title, "Magic Context"); assert!(collapsible); children.clone()
    }
    #[test]
    fn states_and_snapshot_errors_are_single_lines() {
        for (state, tone) in [(ChatState::Waiting, Tone::Muted), (ChatState::ServiceMissing, Tone::Muted), (ChatState::Stopped, Tone::Muted), (ChatState::Unavailable { message: "down".into(), incompatible: false }, Tone::Error), (ChatState::Unavailable { message: "bad".into(), incompatible: true }, Tone::Error)] {
            assert!(matches!(&children(&view(state))[..], [Node::Text { tone: actual, .. }] if *actual == tone));
        }
        for (error, tone) in [(SnapshotError::Disabled("disabled".into()), Tone::Muted), (SnapshotError::Paused("paused".into()), Tone::Muted), (SnapshotError::ServiceError("error".into()), Tone::Error), (SnapshotError::Incompatible("bad".into()), Tone::Error)] {
            let mut v = view(live()); v.snapshot_error = Some(error);
            assert!(matches!(&children(&v)[..], [Node::Text { tone: actual, .. }] if *actual == tone));
        }
    }
    #[test]
    fn threshold_compaction_and_warnings() {
        let mut v = view(live()); let mut s = snapshot();
        s.tokens.system = Some(1200); s.last_transform_error = Some("error".into()); s.project_binding_warning = Some("warning".into());
        v.snapshot = Some(s.clone()); let rows = children(&v);
        assert!(rows.iter().any(|n| matches!(n, Node::Row { label, detail_color: Some(Color::Yellow), .. } if label == "Context")));
        assert!(rows.iter().any(|n| matches!(n, Node::Text { tone: Tone::Error, .. })));
        assert!(rows.iter().any(|n| matches!(n, Node::Text { color: Some(Color::Yellow), .. })));
        assert!(!rows.iter().any(|n| matches!(n, Node::Action { .. })));
        s.usage_percentage = 69.0; v.snapshot = Some(s.clone());
        assert!(children(&v).iter().any(|n| matches!(n, Node::Row { label, detail_color: None, .. } if label == "Context")));
        s.compaction_enabled = Some(false); s.native_context_usage_percentage = Some(12.0); s.memory_count = Some(2); v.snapshot = Some(s);
        let rows = children(&v); assert!(rows.iter().any(|n| matches!(n, Node::Row { label, .. } if label == "Memories")));
        assert!(!rows.iter().any(|n| matches!(n, Node::Row { label, .. } if label == "System")));
    }
}

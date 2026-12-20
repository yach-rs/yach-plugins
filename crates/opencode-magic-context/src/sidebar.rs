//! Sidebar rendering aligned with the Magic Context TUI sidebar (`sidebar-content.tsx`).
use crate::{
    snapshot::{RecompProgress, Snapshot, SnapshotError},
    view::{ChatState, ChatView},
    wire::{Color, Node, Tone},
};
use std::{
    fmt::Write,
    time::{SystemTime, UNIX_EPOCH},
};

#[derive(Clone, Copy)]
enum StatStyle {
    Normal,
    Accent,
    Warning,
    Dim,
    Success,
    Error,
}

fn text(value: impl Into<String>, tone: Tone, color: Option<Color>) -> Node {
    Node::Text {
        text: value.into(),
        tone,
        color,
    }
}

fn row(label: impl Into<String>, detail: impl Into<String>, color: Option<Color>, detail_color: Option<Color>) -> Node {
    Node::Row {
        label: label.into(),
        detail: Some(detail.into()),
        color,
        detail_color,
    }
}

fn stat_row(label: impl Into<String>, value: impl Into<String>, style: StatStyle) -> Node {
    let detail_color = match style {
        StatStyle::Normal => Color::Text,
        StatStyle::Accent => Color::Blue,
        StatStyle::Warning => Color::Yellow,
        StatStyle::Dim => Color::Muted,
        StatStyle::Success => Color::Green,
        StatStyle::Error => Color::Red,
    };
    row(label, value, Some(Color::Muted), Some(detail_color))
}

fn section(title: &str, children: Vec<Node>) -> Node {
    Node::Section {
        title: title.into(),
        collapsible: false,
        collapsed: false,
        children,
        color: Some(Color::Text),
        icon_color: None,
    }
}

fn compact_tokens(value: u64) -> String {
    let mut out = String::new();
    if value >= 1_000_000 {
        let _ = write!(out, "{:.1}M", value as f64 / 1_000_000.0);
    } else if value >= 1_000 {
        let _ = write!(out, "{}K", ((value as f64) / 1_000.0).round() as u64);
    } else {
        let _ = write!(out, "{value}");
    }
    out
}

fn percent_one(n: f64) -> String {
    let mut out = String::new();
    let _ = write!(out, "{n:.1}%");
    out
}

fn format_threshold_percent(value: f64) -> String {
    if !value.is_finite() {
        return "—".into();
    }
    let rounded = value.round();
    if (value - rounded).abs() < 0.05 {
        return (rounded as i64).to_string();
    }
    let mut out = String::new();
    let _ = write!(out, "{value:.1}");
    out
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

fn relative_time(ms: u64, current_ms: u64) -> String {
    let diff = current_ms.saturating_sub(ms);
    let mut out = String::new();
    if diff < 60_000 {
        out.push_str("just now");
    } else if diff < 3_600_000 {
        let _ = write!(out, "{}m ago", diff / 60_000);
    } else if diff < 86_400_000 {
        let _ = write!(out, "{}h ago", diff / 3_600_000);
    } else {
        let _ = write!(out, "{}d ago", diff / 86_400_000);
    }
    out
}

fn progress_bar(fraction: f64) -> String {
    const WIDTH: usize = 14;
    let clamped = fraction.clamp(0.0, 1.0);
    let filled = (clamped * WIDTH as f64).round() as usize;
    let mut out = String::from("[");
    out.push_str(&"█".repeat(filled));
    out.push_str(&"░".repeat(WIDTH.saturating_sub(filled)));
    out.push(']');
    out
}

fn render_failure_key(key: &str) -> String {
    match key {
        "historian_unavailable" => {
            "History compression could not finish this turn. It will retry automatically. (MC-H01)"
                .into()
        }
        "historian_saved_history_misaligned" => {
            "History compression is paused because this session's saved summaries no longer line up with its messages. Run /ctx-recomp to rebuild them. (MC-H03)"
                .into()
        }
        "fork_history_gap" => {
            "This fork's saved history has a gap. Run /ctx-recomp to rebuild its history. (MC-H09)"
                .into()
        }
        "history_boundary_unresolved" => {
            "This request was not sent: it is larger than the model's context window, and Magic Context could not cut the already-summarized history out of it. Run /ctx-flush to compress the history now, then send your message again. (MC-H04)"
                .into()
        }
        "history_boundary_recovering" => {
            "This request was not sent: it is larger than the model's context window, and Magic Context could not cut the already-summarized history out of it. Send your message again: Magic Context will first summarize more of the history and drop old tool output to make it fit. (MC-H08)"
                .into()
        }
        "history_over_window_unmanaged" => {
            "This request was not sent: this session's history is larger than the model's context window, and Magic Context does not have a summary of it yet to send in its place. Send your message again once history compression has caught up, or switch to a model with a larger context window. (MC-H06)"
                .into()
        }
        "frozen_history_over_window" => {
            "This request was not sent: the conversation is larger than the context window the provider reported, and the compressed history Magic Context has ready does not fit either. Run /ctx-flush to compress it now, then send your message again. (MC-H07)"
                .into()
        }
        "historian_window_too_small" => {
            "History compression is paused because the history model's context window is too small for its instructions. Set historian.model in magic-context.jsonc to a model with a larger context window. (MC-H05)"
                .into()
        }
        "compaction_marker_missing" => {
            "The history boundary marker is missing from the OpenCode store, so requests carry the full session. It is retried on every message; if this persists, run /ctx-flush. (MC-C11)"
                .into()
        }
        "memory_mirror_stalled" => {
            "Memory synchronization stopped before the host mirror caught up. Send another message to resume it, or run ck doctor drain-authority. (MC-M01)"
                .into()
        }
        "memory_authority_mismatch" => {
            "Memory authority is inconsistent between the host and module. Run ck doctor drain-authority before changing Rust mode. (MC-M02)"
                .into()
        }
        "dreamer_task_failing" => {
            "A background maintenance task keeps failing on its schedule. Check the Magic Context log for the failing task and its error. (MC-S05)"
                .into()
        }
        other => other.to_owned(),
    }
}

fn push_top_alerts(nodes: &mut Vec<Node>, s: &Snapshot) {
    if let Some(error) = &s.last_transform_error {
        nodes.push(text(["⚠ ", error].concat(), Tone::Error, None));
    }
    if let Some(warning) = &s.project_binding_warning {
        nodes.push(text(["⚠ ", warning].concat(), Tone::Normal, Some(Color::Yellow)));
    }
    let mut limits = s.host_limitations.clone().unwrap_or_default();
    if s.fork_history_gap == Some(true) && !limits.iter().any(|k| k == "fork_history_gap") {
        limits.push("fork_history_gap".into());
    }
    for limit in limits {
        nodes.push(text(
            ["⚠ ", &render_failure_key(&limit)].concat(),
            Tone::Normal,
            Some(Color::Yellow),
        ));
    }
    if let Some(p) = &s.dreamer_progress
        && let Some(task) = &p.task
    {
        let mut line = ["Dreamer ", task, ": "].concat();
        let _ = write!(line, "{}/{} processed", p.processed.unwrap_or(0), p.total.unwrap_or(0));
        nodes.push(text(line, Tone::Normal, Some(Color::Yellow)));
    }
}

fn native_compaction_label(s: &Snapshot) -> String {
    if s.context_limit == 0 {
        if let Some(pct) = s.native_context_usage_percentage {
            return ["Context: ", &percent_one(pct), " · native compaction"].concat();
        }
        return "Context: unknown · native compaction".into();
    }
    let pct = s
        .native_context_usage_percentage
        .unwrap_or_else(|| (s.input_tokens as f64 / s.context_limit as f64) * 100.0);
    ["Context: ", &percent_one(pct), " · native compaction"].concat()
}

fn push_breakdown(nodes: &mut Vec<Node>, s: &Snapshot, compaction_off: bool) {
    if compaction_off {
        let label = native_compaction_label(s);
        if s.input_tokens > 0 && s.context_limit > 0 {
            let tokens = [compact_tokens(s.input_tokens), compact_tokens(s.context_limit)].join(" / ");
            nodes.push(row(label, tokens, Some(Color::Blue), Some(Color::Blue)));
        } else {
            nodes.push(text(label, Tone::Normal, Some(Color::Blue)));
        }
        return;
    }
    if s.input_tokens == 0 {
        return;
    }
    if s.context_limit > 0 {
        let summary_color = if s.usage_percentage >= 80.0 {
            Color::Red
        } else if s.usage_percentage >= 65.0 {
            Color::Yellow
        } else {
            Color::Blue
        };
        let mut left = [
            &percent_one(s.usage_percentage),
            " / ",
            &format_threshold_percent(s.execute_threshold),
            "%",
        ]
        .concat();
        if s.execute_threshold_clamped == Some(true) {
            left.push('*');
        }
        let right = [compact_tokens(s.input_tokens), compact_tokens(s.context_limit)].join(" / ");
        nodes.push(row(left, right, Some(summary_color), Some(summary_color)));
    }

    let total = s.input_tokens.max(1) as f64;
    for (label, amount, color, always_show) in [
        ("System", s.tokens.system, Color::Violet, false),
        ("Docs", s.tokens.docs, Color::Cyan, false),
        ("Compartments", s.tokens.compartments, Color::Blue, false),
        ("Facts", s.tokens.facts, Color::Yellow, false),
        ("Memories", s.tokens.memories, Color::Green, false),
        ("User Profile", s.tokens.user_profile, Color::Sky, false),
        ("Conversation", s.tokens.conversation, Color::Red, true),
        ("Tool Calls", s.tokens.tool_calls, Color::Orange, false),
        ("Tool Defs", s.tokens.tool_defs, Color::Magenta, false),
    ] {
        let Some(tokens) = amount else {
            continue;
        };
        if !always_show && tokens == 0 {
            continue;
        }
        let pct = ((tokens as f64 / total) * 100.0).round() as u64;
        let mut detail = compact_tokens(tokens);
        let _ = write!(detail, " ({pct}%)");
        nodes.push(row(label, detail, Some(color), Some(Color::Muted)));
    }

    if let Some(hygiene) = &s.tail_hygiene {
        let sev = hygiene.severity.unwrap_or(0.0) * 100.0;
        let u = compact_tokens(hygiene.reclaimable_tokens.unwrap_or(0));
        let t = compact_tokens(hygiene.eligible_tokens.unwrap_or(0));
        let mut value = String::new();
        let _ = write!(value, "{sev:.1}% · {u}/{t}");
        let style = if hygiene.evaluable == Some(false) {
            StatStyle::Warning
        } else {
            StatStyle::Normal
        };
        nodes.push(stat_row("Hygiene", value, style));
    }
}

fn recomp_section(p: &RecompProgress) -> Node {
    let kind = p.kind.as_deref().unwrap_or("recomp");
    let (verb, active) = match kind {
        "upgrade" => ("Upgrade", "upgrading ⟳"),
        "embed" => ("Embed", "embedding ⟳"),
        "wrapup" => ("Wrapup", "wrapping ⟳"),
        _ => ("Recomp", "comparting ⟳"),
    };
    let phase = p.phase.as_deref().unwrap_or("recomp");
    let (status_text, status_style) = match phase {
        "migration" => ("Migrating memories ⟳".to_owned(), StatStyle::Warning),
        "done" => (["✓ ", verb, " complete"].concat(), StatStyle::Success),
        "skipped" => ("stopped".to_owned(), StatStyle::Dim),
        "failed" if p.paused_reason.is_some() => ([verb, " paused"].concat(), StatStyle::Warning),
        "failed" => (["✗ ", verb, " failed"].concat(), StatStyle::Error),
        _ => (active.to_owned(), StatStyle::Warning),
    };
    let mut children = vec![stat_row("Status", status_text, status_style)];
    let total = p.total_messages.unwrap_or(0);
    let processed = p.processed_messages.unwrap_or(0);
    if phase == "recomp" && total > 0 {
        let fraction = processed as f64 / total as f64;
        let pct = (fraction * 100.0).round() as u64;
        children.push(row(
            progress_bar(fraction),
            [&pct.to_string(), "%"].concat(),
            Some(Color::Blue),
            Some(Color::Muted),
        ));
    }
    if matches!(phase, "recomp" | "migration")
        && let Some(note) = &p.note
    {
        children.push(text(note.clone(), Tone::Muted, None));
    }
    if phase == "recomp" {
        let value = if kind == "embed" {
            let mut v = String::new();
            let _ = write!(v, "{processed}/{total} embedded");
            v
        } else {
            let created = p.compartments_created.unwrap_or(0);
            let passes = p.pass_count.unwrap_or(0);
            let word = if passes == 1 { "pass" } else { "passes" };
            let mut v = String::new();
            let _ = write!(v, "{created} ({passes} {word})");
            v
        };
        children.push(stat_row("Compartments", value, StatStyle::Dim));
    }
    if matches!(phase, "failed" | "skipped")
        && let Some(reason) = p.paused_reason.as_ref().or(p.message.as_ref())
    {
        children.push(text(reason.clone(), Tone::Muted, None));
    }
    section(verb, children)
}

fn snapshot_nodes(s: &Snapshot, current_ms: u64) -> Vec<Node> {
    let compaction_off = s.compaction_enabled == Some(false);
    let mut nodes = Vec::new();
    push_top_alerts(&mut nodes, s);
    push_breakdown(&mut nodes, s, compaction_off);

    if !compaction_off {
        let running = s.historian_running == Some(true);
        let historian_rows = vec![
            stat_row(
                "Status",
                if running { "comparting ⟳" } else { "idle" },
                if running { StatStyle::Warning } else { StatStyle::Dim },
            ),
            stat_row(
                "Compartments",
                s.compartment_count.unwrap_or(0).to_string(),
                StatStyle::Normal,
            ),
        ];
        nodes.push(section("Historian", historian_rows));
        if let Some(progress) = &s.recomp_progress {
            nodes.push(recomp_section(progress));
        }
    }

    let mut memory_rows = vec![stat_row(
        "Memories",
        s.memory_count.unwrap_or(0).to_string(),
        StatStyle::Accent,
    )];
    if !compaction_off && let Some(injected) = s.memory_block_count.filter(|n| *n > 0) {
        memory_rows.push(stat_row("Injected", injected.to_string(), StatStyle::Dim));
    }
    nodes.push(section("Memory", memory_rows));

    let mut status_rows = Vec::new();
    if compaction_off {
        status_rows.push(stat_row(
            "Notes",
            s.session_note_count.unwrap_or(0).to_string(),
            StatStyle::Dim,
        ));
        if let Some(archived) = s.archived_compartment_count.filter(|n| *n > 0) {
            status_rows.push(stat_row("Archived compartments", archived.to_string(), StatStyle::Dim));
        }
        if let Some(ready) = s.ready_smart_note_count.filter(|n| *n > 0) {
            status_rows.push(stat_row(
                "Smart Notes",
                [&ready.to_string(), " ready"].concat(),
                StatStyle::Accent,
            ));
        }
    } else {
        if let Some(pending) = s.pending_ops_count.filter(|n| *n > 0) {
            status_rows.push(stat_row(
                "Queue",
                [&pending.to_string(), " pending"].concat(),
                StatStyle::Warning,
            ));
        }
        if let Some(notes) = s.session_note_count.filter(|n| *n > 0) {
            status_rows.push(stat_row("Notes", notes.to_string(), StatStyle::Normal));
        }
        if let Some(ready) = s.ready_smart_note_count.filter(|n| *n > 0) {
            status_rows.push(stat_row(
                "Smart Notes",
                [&ready.to_string(), " ready"].concat(),
                StatStyle::Accent,
            ));
        }
    }
    if !status_rows.is_empty() {
        nodes.push(section("Status", status_rows));
    }

    if s.last_dreamer_run_at.is_some() || s.dreamer_progress.is_some() {
        let mut dreamer_rows = Vec::new();
        if let Some(p) = &s.dreamer_progress
            && let Some(task) = &p.task
        {
            let mut value = String::new();
            let _ = write!(value, "{task} {}/{}", p.processed.unwrap_or(0), p.total.unwrap_or(0));
            dreamer_rows.push(stat_row("Current", value, StatStyle::Warning));
        }
        if let Some(last_ms) = s.last_dreamer_run_at {
            dreamer_rows.push(stat_row("Last run", relative_time(last_ms, current_ms), StatStyle::Dim));
        }
        if let Some(backlog) = &s.dreamer_backlog {
            for (task, entry) in backlog {
                let mut value = String::new();
                let _ = write!(value, "{}/{}", entry.pending.unwrap_or(0), entry.total.unwrap_or(0));
                dreamer_rows.push(stat_row(task.clone(), value, StatStyle::Dim));
            }
        }
        nodes.push(section("Dreamer", dreamer_rows));
    }

    if let Some(total) = s.tokens.total {
        nodes.push(section(
            "Stats",
            vec![stat_row("Total tokens", compact_tokens(total), StatStyle::Dim)],
        ));
    }

    nodes
}

pub fn space(view: &ChatView) -> Vec<Node> {
    let children = match &view.state {
        ChatState::ServiceMissing => vec![text(
            "Magic Context is not running for this chat's project",
            Tone::Muted,
            None,
        )],
        ChatState::Stopped => vec![text("Magic Context service stopped", Tone::Muted, None)],
        ChatState::Unavailable { message, incompatible } => vec![text(
            if *incompatible {
                "Magic Context service replies cannot be read"
            } else {
                message
            },
            Tone::Error,
            None,
        )],
        ChatState::Waiting | ChatState::Live { .. } => match &view.snapshot_error {
            Some(SnapshotError::Disabled(message) | SnapshotError::Paused(message)) => {
                vec![text(message.clone(), Tone::Muted, None)]
            }
            Some(SnapshotError::ServiceError(message)) => {
                vec![text(message.clone(), Tone::Error, None)]
            }
            Some(SnapshotError::Incompatible(_)) => {
                vec![text("Magic Context service replies cannot be read", Tone::Error, None)]
            }
            None => view.snapshot.as_ref().map_or_else(
                || vec![text("Gathering context information…", Tone::Muted, None)],
                |s| snapshot_nodes(s, now_ms()),
            ),
        },
    };
    vec![Node::Section {
        title: "Magic Context".into(),
        collapsible: true,
        collapsed: false,
        children,
        color: None,
        icon_color: None,
    }]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        events::ServerId,
        snapshot::{DreamerBacklog, Snapshot, TailHygiene, TokenBreakdown},
        view::Capabilities,
    };
    use std::collections::BTreeMap;

    fn view(state: ChatState) -> ChatView {
        ChatView {
            session: "chat".into(),
            native: None,
            state,
            snapshot: None,
            snapshot_error: None,
            capabilities: Capabilities::default(),
            generation: 0,
        }
    }
    fn live() -> ChatState {
        ChatState::Live {
            endpoint: ServerId {
                instance: "test".into(),
                pid: 1,
                port: 1,
            },
        }
    }
    fn snapshot() -> Snapshot {
        Snapshot {
            usage_percentage: 70.0,
            input_tokens: 180_000,
            context_limit: 1_000_000,
            execute_threshold: 65.0,
            native_context_usage_percentage: None,
            compaction_enabled: None,
            execute_threshold_clamped: None,
            compartment_count: Some(12),
            archived_compartment_count: None,
            memory_count: Some(200),
            memory_block_count: Some(30),
            pending_ops_count: Some(4),
            historian_running: Some(false),
            compartment_in_progress: None,
            historian_failure_count: None,
            session_note_count: Some(0),
            ready_smart_note_count: Some(0),
            last_transform_error: None,
            project_binding_warning: None,
            fork_history_gap: None,
            last_dreamer_run_at: None,
            tokens: TokenBreakdown {
                system: Some(30_000),
                docs: Some(0),
                compartments: Some(60_000),
                facts: Some(0),
                memories: Some(20_000),
                user_profile: Some(3_000),
                conversation: Some(0),
                tool_calls: Some(50_000),
                tool_defs: Some(17_000),
                hygiene: None,
                total: Some(56_900_000),
            },
            host_limitations: None,
            tail_hygiene: Some(TailHygiene {
                reclaimable_tokens: Some(22_000),
                eligible_tokens: Some(150_000),
                severity: Some(0.146),
                evaluable: Some(true),
            }),
            dreamer_backlog: None,
            dreamer_progress: None,
            dreamer_failures: None,
            dreamer_skipped: None,
            hidden_model_skips: None,
            recomp_progress: None,
        }
    }
    fn children(view: &ChatView) -> Vec<Node> {
        let nodes = space(view);
        assert_eq!(nodes.len(), 1);
        let Node::Section {
            title,
            collapsible,
            children,
            ..
        } = &nodes[0]
        else {
            panic!("section expected")
        };
        assert_eq!(title, "Magic Context");
        assert!(collapsible);
        children.clone()
    }
    #[test]
    fn states_and_snapshot_errors_are_single_lines() {
        for (state, tone) in [
            (ChatState::Waiting, Tone::Muted),
            (ChatState::ServiceMissing, Tone::Muted),
            (ChatState::Stopped, Tone::Muted),
            (
                ChatState::Unavailable {
                    message: "down".into(),
                    incompatible: false,
                },
                Tone::Error,
            ),
            (
                ChatState::Unavailable {
                    message: "bad".into(),
                    incompatible: true,
                },
                Tone::Error,
            ),
        ] {
            assert!(matches!(&children(&view(state))[..], [Node::Text { tone: actual, .. }] if *actual == tone));
        }
        for (error, tone) in [
            (SnapshotError::Disabled("disabled".into()), Tone::Muted),
            (SnapshotError::Paused("paused".into()), Tone::Muted),
            (SnapshotError::ServiceError("error".into()), Tone::Error),
            (SnapshotError::Incompatible("bad".into()), Tone::Error),
        ] {
            let mut v = view(live());
            v.snapshot_error = Some(error);
            assert!(matches!(&children(&v)[..], [Node::Text { tone: actual, .. }] if *actual == tone));
        }
    }
    #[test]
    fn matches_tui_section_order_colors_and_omissions() {
        let mut s = snapshot();
        s.last_transform_error = Some("transform boom".into());
        s.project_binding_warning = Some("binding warn".into());
        s.fork_history_gap = Some(true);
        s.last_dreamer_run_at = Some(1_000_000 - 15 * 60_000);
        let mut backlog = BTreeMap::new();
        backlog.insert(
            "classify-memories".into(),
            DreamerBacklog {
                pending: Some(40),
                total: Some(2088),
                category: None,
            },
        );
        s.dreamer_backlog = Some(backlog);

        let nodes = snapshot_nodes(&s, 1_000_000);
        // Top alerts precede the summary row.
        assert!(matches!(&nodes[0], Node::Text { text, tone: Tone::Error, .. } if text == "⚠ transform boom"));
        assert!(matches!(&nodes[1], Node::Text { text, color: Some(Color::Yellow), .. } if text == "⚠ binding warn"));
        assert!(matches!(&nodes[2], Node::Text { text, color: Some(Color::Yellow), .. } if text.contains("MC-H09")));

        // Context summary row uses TUI pressure thresholds (<65 Blue, >=65 Yellow, >=80 Red).
        assert!(matches!(
            &nodes[3],
            Node::Row {
                label,
                detail: Some(detail),
                color: Some(Color::Yellow),
                detail_color: Some(Color::Yellow),
            } if label == "70.0% / 65%" && detail == "180K / 1.0M"
        ));

        // Zero buckets (Docs, Facts) are omitted; Conversation is always retained even at 0;
        // non-zero buckets carry their TUI palette colors and `<tokens> (<pct>%)` details.
        assert!(
            !nodes
                .iter()
                .any(|n| matches!(n, Node::Row { label, .. } if label == "Docs" || label == "Facts"))
        );
        assert!(nodes.iter().any(|n| matches!(
            n,
            Node::Row {
                label,
                detail: Some(detail),
                color: Some(Color::Violet),
                detail_color: Some(Color::Muted),
            } if label == "System" && detail == "30K (17%)"
        )));
        assert!(nodes.iter().any(|n| matches!(
            n,
            Node::Row {
                label,
                detail: Some(detail),
                color: Some(Color::Red),
                detail_color: Some(Color::Muted),
            } if label == "Conversation" && detail == "0 (0%)"
        )));
        assert!(nodes.iter().any(|n| matches!(
            n,
            Node::Row {
                label,
                detail: Some(detail),
                color: Some(Color::Magenta),
                detail_color: Some(Color::Muted),
            } if label == "Tool Defs" && detail == "17K (9%)"
        )));
        assert!(nodes.iter().any(|n| matches!(
            n,
            Node::Row {
                label,
                detail: Some(detail),
                color: Some(Color::Muted),
                detail_color: Some(Color::Text),
            } if label == "Hygiene" && detail == "14.6% · 22K/150K"
        )));

        // Named sections appear in exact TUI order: Historian -> Memory -> Status -> Dreamer -> Stats.
        let section_titles: Vec<&str> = nodes
            .iter()
            .filter_map(|n| match n {
                Node::Section { title, .. } => Some(title.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(section_titles, ["Historian", "Memory", "Status", "Dreamer", "Stats"]);

        // Memory puts Memories before Injected; Dreamer uses relative time and bare task names.
        let memory = nodes
            .iter()
            .find_map(|n| match n {
                Node::Section { title, children, .. } if title == "Memory" => Some(children),
                _ => None,
            })
            .unwrap();
        assert!(
            matches!(&memory[0], Node::Row { label, detail: Some(d), detail_color: Some(Color::Blue), .. } if label == "Memories" && d == "200")
        );
        assert!(
            matches!(&memory[1], Node::Row { label, detail: Some(d), detail_color: Some(Color::Muted), .. } if label == "Injected" && d == "30")
        );

        let dreamer = nodes
            .iter()
            .find_map(|n| match n {
                Node::Section { title, children, .. } if title == "Dreamer" => Some(children),
                _ => None,
            })
            .unwrap();
        assert!(
            matches!(&dreamer[0], Node::Row { label, detail: Some(d), .. } if label == "Last run" && d == "15m ago")
        );
        assert!(
            matches!(&dreamer[1], Node::Row { label, detail: Some(d), .. } if label == "classify-memories" && d == "40/2088")
        );

        // Pressure colors at <65% (Blue) and >=80% (Red), and Status section omitted when all zero.
        s.usage_percentage = 42.0;
        s.pending_ops_count = Some(0);
        let nodes = snapshot_nodes(&s, 1_000_000);
        assert!(nodes.iter().any(|n| matches!(
            n,
            Node::Row { label, color: Some(Color::Blue), .. } if label == "42.0% / 65%"
        )));
        assert!(
            !nodes
                .iter()
                .any(|n| matches!(n, Node::Section { title, .. } if title == "Status"))
        );

        s.usage_percentage = 84.5;
        let nodes = snapshot_nodes(&s, 1_000_000);
        assert!(nodes.iter().any(|n| matches!(
            n,
            Node::Row { label, color: Some(Color::Red), .. } if label == "84.5% / 65%"
        )));

        // Compaction-off mode omits Historian and breakdown rows, keeping Memory and Status.
        s.compaction_enabled = Some(false);
        let nodes = snapshot_nodes(&s, 1_000_000);
        assert!(nodes.iter().any(|n| matches!(
            n,
            Node::Row { label, detail: Some(d), color: Some(Color::Blue), .. }
                if label == "Context: 18.0% · native compaction" && d == "180K / 1.0M"
        )));
        assert!(
            !nodes
                .iter()
                .any(|n| matches!(n, Node::Section { title, .. } if title == "Historian"))
        );
    }
}

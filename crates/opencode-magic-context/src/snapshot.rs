//! Display-only parsing of the private sidebar snapshot RPC.

use serde_json::Value;
use std::collections::BTreeMap;

#[derive(Clone, Debug, PartialEq)]
pub struct Snapshot {
    pub usage_percentage: f64,
    pub input_tokens: u64,
    pub context_limit: u64,
    pub execute_threshold: f64,
    pub native_context_usage_percentage: Option<f64>,
    pub compaction_enabled: Option<bool>,
    pub execute_threshold_clamped: Option<bool>,
    pub compartment_count: Option<u64>,
    pub archived_compartment_count: Option<u64>,
    pub memory_count: Option<u64>,
    pub memory_block_count: Option<u64>,
    pub pending_ops_count: Option<u64>,
    pub historian_running: Option<bool>,
    pub compartment_in_progress: Option<bool>,
    pub historian_failure_count: Option<u64>,
    pub session_note_count: Option<u64>,
    pub ready_smart_note_count: Option<u64>,
    pub last_transform_error: Option<String>,
    pub project_binding_warning: Option<String>,
    pub fork_history_gap: Option<bool>,
    pub last_dreamer_run_at: Option<u64>,
    pub tokens: TokenBreakdown,
    pub host_limitations: Option<Vec<String>>,
    pub tail_hygiene: Option<TailHygiene>,
    pub dreamer_backlog: Option<BTreeMap<String, DreamerBacklog>>,
    pub dreamer_progress: Option<DreamerProgress>,
    pub dreamer_failures: Option<Vec<DreamerFailure>>,
    pub dreamer_skipped: Option<Vec<String>>,
    pub hidden_model_skips: Option<Vec<String>>,
    pub recomp_progress: Option<RecompProgress>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct TokenBreakdown {
    pub system: Option<u64>,
    pub docs: Option<u64>,
    pub compartments: Option<u64>,
    pub facts: Option<u64>,
    pub memories: Option<u64>,
    pub user_profile: Option<u64>,
    pub conversation: Option<u64>,
    pub tool_calls: Option<u64>,
    pub tool_defs: Option<u64>,
    pub hygiene: Option<u64>,
    pub total: Option<u64>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct TailHygiene {
    pub reclaimable_tokens: Option<u64>,
    pub eligible_tokens: Option<u64>,
    pub severity: Option<f64>,
    pub evaluable: Option<bool>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct DreamerBacklog {
    pub pending: Option<u64>,
    pub total: Option<u64>,
    pub category: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct DreamerProgress {
    pub task: Option<String>,
    pub processed: Option<u64>,
    pub total: Option<u64>,
    pub started_at: Option<u64>,
    pub category: Option<String>,
    pub refused: Option<u64>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct DreamerFailure {
    pub task: Option<String>,
    pub error: Option<String>,
    pub last_succeeded_at: Option<u64>,
    pub retry_count: Option<u64>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct RecompProgress {
    pub kind: Option<String>,
    pub phase: Option<String>,
    pub processed_messages: Option<u64>,
    pub total_messages: Option<u64>,
    pub pass_count: Option<u64>,
    pub compartments_created: Option<u64>,
    pub paused_reason: Option<String>,
    pub message: Option<String>,
    pub note: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum SnapshotError {
    Disabled(String),
    Paused(String),
    ServiceError(String),
    Incompatible(String),
}

impl Snapshot {
    pub fn compartment_count(&self) -> Option<u64> {
        self.compartment_count
    }
}

fn number(value: &Value, key: &str) -> Option<u64> {
    value.get(key)?.as_u64()
}
fn text(value: &Value, key: &str) -> Option<String> {
    value.get(key)?.as_str().map(str::to_owned)
}
fn flag(value: &Value, key: &str) -> Option<bool> {
    value.get(key)?.as_bool()
}
fn strings(value: &Value, key: &str) -> Option<Vec<String>> {
    Some(
        value
            .get(key)?
            .as_array()?
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect(),
    )
}

/// Parses a `sidebar-snapshot` reply; `tail_hygiene` reflects live in-process session state.
pub fn parse(body: &Value) -> Result<Snapshot, SnapshotError> {
    if let Some(error) = text(body, "error") {
        return Err(SnapshotError::ServiceError(error));
    }
    if flag(body, "disabled") == Some(true) {
        let paused = flag(body, "paused") == Some(true);
        let message = text(body, "message").unwrap_or_else(|| {
            if paused {
                "Magic Context is paused for this project (project identity unavailable)".to_owned()
            } else {
                "Magic Context is disabled for this project".to_owned()
            }
        });
        return Err(if paused {
            SnapshotError::Paused(message)
        } else {
            SnapshotError::Disabled(message)
        });
    }
    const COUNTS: &[&str] = &[
        "inputTokens",
        "contextLimit",
        "systemPromptTokens",
        "docsTokens",
        "compartmentTokens",
        "compartmentCount",
        "factTokens",
        "memoryTokens",
        "memoryBlockCount",
        "profileTokens",
        "conversationTokens",
        "toolCallTokens",
        "toolDefinitionTokens",
        "pendingOpsCount",
        "memoryCount",
    ];
    const PERCENTAGES: &[&str] = &["usagePercentage", "executeThreshold"];
    let missing: Vec<&str> = COUNTS
        .iter()
        .copied()
        .filter(|key| number(body, key).is_none())
        .chain(
            PERCENTAGES
                .iter()
                .copied()
                .filter(|key| body.get(key).and_then(Value::as_f64).is_none()),
        )
        .collect();
    if !missing.is_empty() {
        return Err(SnapshotError::Incompatible(missing.join(", ")));
    }

    let hygiene = body.get("tailHygiene").filter(|v| v.is_object());
    let tail_hygiene = hygiene.map(|v| TailHygiene {
        reclaimable_tokens: number(v, "u"),
        eligible_tokens: number(v, "t"),
        severity: v.get("severity").and_then(Value::as_f64),
        evaluable: flag(v, "evaluable"),
    });
    let dreamer_backlog = body
        .get("dreamerBacklog")
        .and_then(Value::as_object)
        .map(|entries| {
            entries
                .iter()
                .filter(|(_, v)| v.is_object())
                .map(|(key, v)| {
                    (
                        key.clone(),
                        DreamerBacklog {
                            pending: number(v, "pending"),
                            total: number(v, "total"),
                            category: text(v, "category"),
                        },
                    )
                })
                .collect()
        });
    let dreamer_progress = body
        .get("dreamerProgress")
        .filter(|v| v.is_object())
        .map(|v| DreamerProgress {
            task: text(v, "task"),
            processed: number(v, "processed"),
            total: number(v, "total"),
            started_at: number(v, "startedAt"),
            category: text(v, "category"),
            refused: number(v, "refused"),
        });
    let dreamer_failures = body
        .get("dreamerFailures")
        .and_then(Value::as_array)
        .map(|entries| {
            entries
                .iter()
                .filter(|v| v.is_object())
                .map(|v| DreamerFailure {
                    task: text(v, "task"),
                    error: text(v, "error"),
                    last_succeeded_at: number(v, "lastSucceededAt"),
                    retry_count: number(v, "retryCount"),
                })
                .collect()
        });
    let recomp_progress = body
        .get("recompProgress")
        .filter(|v| v.is_object())
        .map(|v| RecompProgress {
            kind: text(v, "kind"),
            phase: text(v, "phase"),
            processed_messages: number(v, "processedMessages"),
            total_messages: number(v, "totalMessages"),
            pass_count: number(v, "passCount"),
            compartments_created: number(v, "compartmentsCreated"),
            paused_reason: v
                .get("message")
                .and_then(Value::as_str)
                .filter(|message| message.starts_with("## Magic Recomp — Paused"))
                .and_then(|message| {
                    message
                        .split_once('\n')
                        .map(|(_, reason)| reason.trim().to_owned())
                })
                .or_else(|| text(v, "pausedReason")),
            message: text(v, "message"),
            note: text(v, "note"),
        });
    Ok(Snapshot {
        usage_percentage: body["usagePercentage"].as_f64().unwrap_or_default(),
        input_tokens: number(body, "inputTokens").unwrap_or_default(),
        context_limit: number(body, "contextLimit").unwrap_or_default(),
        execute_threshold: body["executeThreshold"].as_f64().unwrap_or_default(),
        native_context_usage_percentage: body
            .get("native_context_usage_percentage")
            .and_then(Value::as_f64),
        compaction_enabled: flag(body, "compaction_enabled"),
        execute_threshold_clamped: flag(body, "executeThresholdClamped"),
        compartment_count: number(body, "compartmentCount"),
        archived_compartment_count: number(body, "archivedCompartmentCount"),
        memory_count: number(body, "memoryCount"),
        memory_block_count: number(body, "memoryBlockCount"),
        pending_ops_count: number(body, "pendingOpsCount"),
        historian_running: flag(body, "historianRunning"),
        compartment_in_progress: flag(body, "compartmentInProgress"),
        historian_failure_count: number(body, "historianFailureCount"),
        session_note_count: number(body, "sessionNoteCount"),
        ready_smart_note_count: number(body, "readySmartNoteCount"),
        last_transform_error: text(body, "lastTransformError"),
        project_binding_warning: text(body, "projectBindingWarning"),
        fork_history_gap: flag(body, "forkHistoryGap"),
        last_dreamer_run_at: number(body, "lastDreamerRunAt"),
        tokens: TokenBreakdown {
            system: number(body, "systemPromptTokens"),
            docs: number(body, "docsTokens"),
            compartments: number(body, "compartmentTokens"),
            facts: number(body, "factTokens"),
            memories: number(body, "memoryTokens"),
            user_profile: number(body, "profileTokens"),
            conversation: number(body, "conversationTokens"),
            tool_calls: number(body, "toolCallTokens"),
            tool_defs: number(body, "toolDefinitionTokens"),
            hygiene: hygiene.and_then(|v| number(v, "u")),
            total: number(body, "totalInputTokens"),
        },
        host_limitations: strings(body, "hostLimitations"),
        tail_hygiene,
        dreamer_backlog,
        dreamer_progress,
        dreamer_failures,
        dreamer_skipped: strings(body, "dreamerSkipped"),
        hidden_model_skips: strings(body, "hiddenModelSkips"),
        recomp_progress,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn minimal() -> Value {
        json!({"usagePercentage": 12.5, "inputTokens": 100, "contextLimit": 1000,
            "executeThreshold": 65, "systemPromptTokens": 1, "docsTokens": 2,
            "compartmentTokens": 3, "compartmentCount": 4, "factTokens": 5,
            "memoryTokens": 6, "memoryBlockCount": 7, "profileTokens": 8,
            "conversationTokens": 9, "toolCallTokens": 10, "toolDefinitionTokens": 11,
            "pendingOpsCount": 12, "memoryCount": 13})
    }
    #[test]
    fn minimal_and_compaction_off() {
        let mut body = minimal();
        let snapshot = parse(&body).expect("minimal reply");
        assert_eq!(snapshot.compartment_count(), Some(4));
        assert_eq!(snapshot.tail_hygiene, None);
        assert_eq!(snapshot.session_note_count, None);
        body["compaction_enabled"] = json!(false);
        body["native_context_usage_percentage"] = json!(14.2);
        let snapshot = parse(&body).expect("compaction off");
        assert_eq!(snapshot.compaction_enabled, Some(false));
        assert_eq!(snapshot.native_context_usage_percentage, Some(14.2));
    }
    #[test]
    fn full_reply_and_unknown_fields() {
        let mut body = minimal();
        body["tailHygiene"] = json!({"u": 7, "t": 10, "severity": 0.7, "evaluable": true});
        body["totalInputTokens"] = json!(101);
        body["dreamerBacklog"] = json!({"verify": {"pending": 2, "total": 3}});
        body["dreamerProgress"] = json!({"task": "verify", "processed": 1, "total": 3});
        body["dreamerFailures"] = json!([{"task": "verify", "error": "failed"}]);
        body["recompProgress"] =
            json!({"kind": "wrapup", "phase": "recomp", "processedMessages": 2, "totalMessages": 3});
        body["futureField"] = json!({"ignored": true});
        let snapshot = parse(&body).expect("full reply");
        assert_eq!(snapshot.tokens.hygiene, Some(7));
        assert_eq!(snapshot.tokens.total, Some(101));
        assert_eq!(snapshot.dreamer_backlog.unwrap()["verify"].pending, Some(2));
        assert_eq!(snapshot.dreamer_progress.unwrap().task.as_deref(), Some("verify"));
        assert_eq!(snapshot.dreamer_failures.unwrap()[0].error.as_deref(), Some("failed"));
        assert_eq!(snapshot.recomp_progress.unwrap().kind.as_deref(), Some("wrapup"));
    }
    #[test]
    fn errors_and_missing_numbers_are_distinct() {
        assert!(matches!(
            parse(&json!({"disabled":true})),
            Err(SnapshotError::Disabled(_))
        ));
        assert!(matches!(
            parse(&json!({"disabled":true,"paused":true})),
            Err(SnapshotError::Paused(_))
        ));
        assert_eq!(
            parse(&json!({"error":"broken", "disabled":true})),
            Err(SnapshotError::ServiceError("broken".to_owned()))
        );
        let mut body = minimal();
        body["usagePercentage"] = json!("not a number");
        body.as_object_mut().unwrap().remove("memoryCount");
        let Err(SnapshotError::Incompatible(fields)) = parse(&body) else {
            panic!("expected incompatible reply")
        };
        assert!(fields.contains("usagePercentage"));
        assert!(fields.contains("memoryCount"));
    }
    #[test]
    fn paused_and_disabled_fallbacks_are_distinct() {
        assert_eq!(
            parse(&json!({"disabled": true})),
            Err(SnapshotError::Disabled(
                "Magic Context is disabled for this project".into()
            ))
        );
        assert_eq!(
            parse(&json!({"disabled": true, "paused": true})),
            Err(SnapshotError::Paused(
                "Magic Context is paused for this project (project identity unavailable)".into()
            ))
        );
        assert_eq!(
            parse(&json!({"disabled": true, "paused": true, "message": "custom"})),
            Err(SnapshotError::Paused("custom".into()))
        );
    }
    #[test]
    fn recomp_paused_reason_comes_from_message_or_field() {
        let mut body = minimal();
        body["recompProgress"] =
            json!({"message": "## Magic Recomp — Paused\n  Waiting for input  \n", "pausedReason": "fallback"});
        assert_eq!(
            parse(&body)
                .unwrap()
                .recomp_progress
                .unwrap()
                .paused_reason
                .as_deref(),
            Some("Waiting for input")
        );
        body["recompProgress"] = json!({"message": "Other progress", "pausedReason": "fallback"});
        assert_eq!(
            parse(&body)
                .unwrap()
                .recomp_progress
                .unwrap()
                .paused_reason
                .as_deref(),
            Some("fallback")
        );
        body["recompProgress"] = json!({"message": "## Magic Recomp — Paused", "pausedReason": "fallback"});
        assert_eq!(
            parse(&body)
                .unwrap()
                .recomp_progress
                .unwrap()
                .paused_reason
                .as_deref(),
            Some("fallback")
        );
    }
}

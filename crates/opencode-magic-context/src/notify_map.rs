//! Translate service notifications to host-facing presentation events.
use crate::events::Notification;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NotificationKind {
    Toast { title: Option<String>, message: String },
    ResultDialog { title: String, message: String },
    Refresh,
    RecompDialog,
    Unknown,
}
pub fn classify(notification: &Notification) -> NotificationKind {
    let payload = &notification.payload;
    let text = |key| {
        payload
            .get(key)
            .and_then(serde_json::Value::as_str)
            .map(str::to_owned)
    };
    match notification.kind.as_str() {
        "toast" => match text("message") {
            Some(message) => NotificationKind::Toast {
                title: text("title"),
                message,
            },
            None => NotificationKind::Unknown,
        },
        "action" => match payload.get("action").and_then(serde_json::Value::as_str) {
            Some("show-result-dialog") => match (text("title"), text("message")) {
                (Some(title), Some(message)) => NotificationKind::ResultDialog { title, message },
                _ => NotificationKind::Unknown,
            },
            Some("show-status-dialog" | "refresh-sidebar" | "wrapup-progress-kick") => NotificationKind::Refresh,
            Some("show-recomp-dialog") => NotificationKind::RecompDialog,
            _ => NotificationKind::Unknown,
        },
        _ => NotificationKind::Unknown,
    }
}
pub fn notify_for(kind: &NotificationKind) -> Option<(String, String)> {
    match kind {
        NotificationKind::Toast { title, message } => {
            Some((title.clone().unwrap_or_else(|| "Magic Context".into()), message.clone()))
        }
        NotificationKind::ResultDialog { title, message } => Some((title.clone(), message.clone())),
        _ => None,
    }
}
pub fn recomp_diverted_notice() -> (String, String) {
    (
        "Magic Context".into(),
        "The rebuild was not started. Invoke /ctx-recomp again to use the confirmation picker.".into(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    fn notification(kind: &str, payload: serde_json::Value) -> Notification {
        Notification {
            id: 1,
            session: Some("s".into()),
            kind: kind.into(),
            payload,
        }
    }
    #[test]
    fn classifies_notifications_and_feedback() {
        let toast = classify(&notification(
            "toast",
            json!({"message":"hello", "variant":"info", "duration":100}),
        ));
        assert_eq!(notify_for(&toast), Some(("Magic Context".into(), "hello".into())));
        let titled = classify(&notification("toast", json!({"title":"Title", "message":"hello"})));
        assert_eq!(notify_for(&titled), Some(("Title".into(), "hello".into())));
        let result = classify(&notification(
            "action",
            json!({"action":"show-result-dialog", "title":"Done", "message":"ok"}),
        ));
        assert_eq!(notify_for(&result), Some(("Done".into(), "ok".into())));
        for action in ["show-status-dialog", "refresh-sidebar", "wrapup-progress-kick"] {
            let kind = classify(&notification("action", json!({"action":action})));
            assert_eq!(kind, NotificationKind::Refresh);
            assert_eq!(notify_for(&kind), None);
        }
        let recomp = classify(&notification("action", json!({"action":"show-recomp-dialog"})));
        assert_eq!(recomp, NotificationKind::RecompDialog);
        assert_eq!(notify_for(&recomp), None);
        for item in [
            notification("action", json!({"action":"other"})),
            notification("toast", json!({})),
            notification("other", json!({})),
            notification("action", json!({"action":"show-result-dialog"})),
        ] {
            assert_eq!(classify(&item), NotificationKind::Unknown);
        }
        assert!(recomp_diverted_notice().1.contains("not started"));
    }
}

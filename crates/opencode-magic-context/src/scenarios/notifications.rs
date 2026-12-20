//! Notification scenarios.
use super::*;
use crate::fake::FakeReply;
use serde_json::json;

fn configure(fake: &FakeService) {
    fake.register("sidebar-snapshot", |_| FakeReply::Ok(json!({"usagePercentage":20,"executeThreshold":90,"inputTokens":1,"contextLimit":100,"compartmentCount":1,"systemPromptTokens":1,"docsTokens":1,"compartmentTokens":1,"factTokens":1,"memoryTokens":1,"memoryBlockCount":1,"profileTokens":1,"conversationTokens":1,"toolCallTokens":1,"toolDefinitionTokens":1,"pendingOpsCount":1,"memoryCount":1})));
}
fn snapshots(fake: &FakeService) -> usize {
    fake.calls()
        .iter()
        .filter(|c| c.method == "sidebar-snapshot")
        .count()
}
fn notices(h: &Harness) -> Vec<Value> {
    h.lines()
        .into_iter()
        .filter(|v| v["type"] == "notify")
        .collect()
}

#[test]
fn acknowledgements_filtering_and_immediate_refreshes() {
    let f = Fixture::new();
    let fake = f.fake("project");
    fake.set_owner("native", true);
    configure(&fake);
    let replay = fake.queue_notification(Some("native"), "toast", json!({"message":"old"}));
    let mut h = f.hub();
    h.attach("chat", Some("native"));
    h.tick();
    h.pump();
    assert!(fake.acked().contains(&replay));
    assert_eq!(snapshots(&fake), 1);
    assert!(notices(&h).is_empty());
    let fresh = fake.push(Some("native"), "toast", json!({"message":"fresh"}));
    h.pump();
    assert!(fake.acked().contains(&fresh));
    assert_eq!(notices(&h).len(), 1);
    assert_eq!(notices(&h)[0]["session"], "chat");
    assert!(snapshots(&fake) >= 1);
    let before = snapshots(&fake);
    let result = fake.push(
        Some("native"),
        "action",
        json!({"action":"show-result-dialog","title":"Done","message":"complete"}),
    );
    h.pump();
    assert!(fake.acked().contains(&result));
    assert_eq!(notices(&h).len(), 2);
    assert_eq!(snapshots(&fake), before + 1);
    let before = snapshots(&fake);
    let refresh = fake.push(Some("native"), "action", json!({"action":"refresh-sidebar"}));
    h.pump();
    assert!(fake.acked().contains(&refresh));
    assert_eq!(snapshots(&fake), before + 1);
    assert_eq!(notices(&h).len(), 2);
    let before = snapshots(&fake);
    let output = h.lines().len();
    let global = fake.push(None, "toast", json!({"message":"global"}));
    let other = fake.push_misrouted("native", Some("other"), "toast", json!({"message":"other"}));
    let unknown = fake.push(Some("native"), "action", json!({"action":"unknown"}));
    fake.inject_raw(
        "native",
        r#"{"type":"notification","notification":{"id":999999,"type":"toast","payload":null}}"#,
    );
    h.pump();
    for id in [global, other, unknown] {
        assert!(fake.acked().contains(&id));
    }
    assert!(!fake.acked().contains(&999999));
    assert_eq!(snapshots(&fake), before);
    assert_eq!(h.lines().len(), output);
}

#[test]
fn later_outcomes_are_notifications() {
    let f = Fixture::new();
    let fake = f.fake("project");
    fake.set_owner("native", true);
    configure(&fake);
    for method in ["recomp", "dream", "wrapup", "embed"] {
        fake.register(method, |_| FakeReply::Ok(json!({"ok":true})));
    }
    let mut h = f.hub();
    h.attach("chat", Some("native"));
    h.tick();
    h.pump();
    fake.push(Some("native"), "toast", json!({"message":"recognise"}));
    h.pump();
    for (index, (command, choice, title)) in [
        ("ctx-recomp", Some("rebuild"), "Recomp"),
        ("ctx-dream", None, "Dream"),
        ("ctx-wrapup", None, "Wrapup"),
        ("ctx-embed", Some("start"), "Embed"),
    ]
    .into_iter()
    .enumerate()
    {
        let request = 10 + index as u64 * 2;
        h.invoke_command("chat", command, request);
        h.pump();
        assert!(
            h.results()
                .iter()
                .any(|r| r["request"] == request && r["ok"] == true)
        );
        if let Some(choice) = choice {
            h.invoke_action("chat", command, &[choice], request + 1);
            h.pump();
            assert!(
                h.results()
                    .iter()
                    .any(|r| r["request"] == request + 1 && r["ok"] == true)
            );
        }
        let before = notices(&h).len();
        let id = fake.push(
            Some("native"),
            "action",
            json!({"action":"show-result-dialog","title":title,"message":"finished"}),
        );
        h.pump();
        let all = notices(&h);
        assert_eq!(all.len(), before + 1);
        assert_eq!(all[before]["title"], title);
        assert_eq!(all[before]["body"], "finished");
        assert_eq!(all[before]["session"], "chat");
        assert!(fake.acked().contains(&id));
    }
}

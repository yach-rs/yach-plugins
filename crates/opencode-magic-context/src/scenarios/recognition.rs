//! End-to-end recognition and replay scenarios.
use super::*;
use crate::fake::FakeReply;
use serde_json::json;

fn configure(fake: &FakeService, usage: u64) {
    fake.register("sidebar-snapshot", move |_| FakeReply::Ok(json!({"usagePercentage":usage,"executeThreshold":90,"inputTokens":1,"contextLimit":100,"compartmentCount":1,"systemPromptTokens":1,"docsTokens":1,"compartmentTokens":1,"factTokens":1,"memoryTokens":1,"memoryBlockCount":1,"profileTokens":1,"conversationTokens":1,"toolCallTokens":1,"toolDefinitionTokens":1,"pendingOpsCount":1,"memoryCount":1})));
    fake.register("flush", |_| FakeReply::Ok(json!({"ok":true})));
}
fn waiting(h: &Harness, session: &str) {
    assert!(
        h.last_space(session)
            .unwrap()
            .to_string()
            .contains("Gathering context information")
    );
}
fn claims(h: &Harness, session: &str) -> Value {
    h.lines()
        .into_iter()
        .rev()
        .find(|line| line["type"] == "claims" && line["session"] == session)
        .unwrap()["claims"]
        .clone()
}
fn listen(h: &mut Harness) {
    h.tick();
    h.pump();
}

#[test]
fn two_chats_route_only_to_recognised_servers() {
    let f = Fixture::new();
    let a = f.fake("project");
    let b = f.fake("project");
    for fake in [&a, &b] {
        fake.set_owner("one", true);
        fake.set_owner("two", true);
    }
    configure(&a, 20);
    configure(&b, 40);
    let mut h = f.hub();
    h.attach("chat1", Some("one"));
    h.attach("chat2", Some("two"));
    listen(&mut h);
    a.push(Some("one"), "toast", json!({"message":"one"}));
    b.push(Some("two"), "toast", json!({"message":"two"}));
    h.pump();
    assert!(claims(&h, "chat1").to_string().contains("ctx-flush"));
    assert!(claims(&h, "chat2").to_string().contains("ctx-flush"));
    assert!(h.last_space("chat1").unwrap().to_string().contains("20.0%"));
    assert!(h.last_space("chat2").unwrap().to_string().contains("40.0%"));
    h.invoke_command("chat1", "ctx-flush", 1);
    h.invoke_command("chat2", "ctx-flush", 2);
    h.pump();
    for (fake, own, other) in [(&a, "one", "two"), (&b, "two", "one")] {
        assert!(
            fake.calls()
                .iter()
                .any(|c| c.method == "flush" && c.params["sessionId"] == own)
        );
        assert!(
            !fake
                .calls()
                .iter()
                .any(|c| c.method == "flush" && c.params["sessionId"] == other)
        );
    }
    assert!(
        h.results()
            .iter()
            .any(|r| r["request"] == 1 && r["ok"] == true)
    );
    assert!(
        h.results()
            .iter()
            .any(|r| r["request"] == 2 && r["ok"] == true)
    );
    b.push_misrouted("one", Some("two"), "toast", json!({"message":"wrong"}));
    b.push_misrouted("one", Some("two"), "action", json!({"action":"show-recomp-dialog"}));
    h.pump();
    assert!(claims(&h, "chat1").to_string().contains("ctx-flush"));
    b.push(Some("one"), "toast", json!({"message":"conflict"}));
    h.pump();
    waiting(&h, "chat1");
    assert!(!claims(&h, "chat1").to_string().contains("ctx-flush"));
}

#[test]
fn backlog_is_acknowledged_and_never_proves_ownership() {
    let f = Fixture::new();
    let fake = f.fake("project");
    let other = f.fake("project");
    for server in [&fake, &other] {
        server.set_owner("native", true);
        configure(server, 20);
    }
    let id = fake.queue_notification(Some("native"), "toast", json!({"message":"old secret"}));
    let mut h = f.hub();
    h.attach("chat", Some("native"));
    listen(&mut h);
    assert!(fake.acked().contains(&id));
    assert!(h.last_space("chat").unwrap().to_string().contains("20.0%"));
    assert!(
        !h.lines()
            .iter()
            .any(|v| v.to_string().contains("old secret"))
    );
    assert!(
        fake.calls()
            .iter()
            .all(|c| matches!(c.method.as_str(), "session-owner" | "sidebar-snapshot") && c.authed)
    );
    assert!(fake.hellos().iter().all(|s| s == "native"));
    assert!(!fake.hellos().is_empty());
    let calls = fake.calls().len();
    h.invoke_command("chat", "ctx-status", 9);
    h.pump();
    assert_eq!(fake.calls().len(), calls);
    assert!(
        h.results()
            .iter()
            .any(|r| r["request"] == 9 && r["ok"] == true)
    );
    assert!(!claims(&h, "chat").to_string().contains("ctx-recomp"));
}

#[test]
fn second_session_gets_its_own_replay_fence() {
    let f = Fixture::new();
    let fake = f.fake("project");
    let other = f.fake("project");
    for server in [&fake, &other] {
        server.set_owner("first", true);
        server.set_owner("second", true);
        configure(server, 20);
    }
    let id = fake.queue_notification(Some("second"), "toast", json!({"message":"second history"}));
    let mut h = f.hub();
    h.attach("first-chat", Some("first"));
    listen(&mut h);
    fake.push(Some("first"), "toast", json!({"message":"fresh"}));
    h.pump();
    h.attach("second-chat", Some("second"));
    h.pump();
    assert!(fake.acked().contains(&id));
    assert!(!claims(&h, "second-chat").to_string().contains("ctx-flush"));
    assert!(
        !h.lines()
            .iter()
            .any(|v| v.to_string().contains("second history"))
    );
    assert!(!fake.calls().iter().any(|c| {
        !matches!(c.method.as_str(), "session-owner" | "sidebar-snapshot") && c.params["sessionId"] == "second"
    }));
}

#[test]
fn diverted_recomp_notifies_without_starting_work() {
    let f = Fixture::new();
    let fake = f.fake("project");
    let other = f.fake("project");
    for server in [&fake, &other] {
        server.set_owner("native", true);
        configure(server, 20);
    }
    let mut h = f.hub();
    h.attach("chat", Some("native"));
    listen(&mut h);
    assert!(!claims(&h, "chat").to_string().contains("ctx-recomp"));
    fake.push(Some("native"), "action", json!({"action":"show-recomp-dialog"}));
    h.pump();
    assert!(
        h.lines()
            .iter()
            .any(|v| v["type"] == "notify" && v["body"].as_str().is_some_and(|s| s.contains("again")))
    );
    assert!(
        !fake
            .calls()
            .iter()
            .any(|c| c.method == "recomp" && c.params["sessionId"] == "native")
    );
}

#[test]
fn initialize_discovers_and_recognises_sole_or_unique_hygiene_candidate() {
    let f = Fixture::new();
    let first = f.fake("project");
    first.set_owner("sole", true);
    configure(&first, 25);
    let mut h = f.hub();
    h.feed(Event::Host(Incoming::Initialize { protocol: 1 }));
    h.attach("sole-chat", Some("sole"));
    h.pump();
    assert!(
        h.last_space("sole-chat")
            .unwrap()
            .to_string()
            .contains("25.0%")
    );
    assert!(claims(&h, "sole-chat").to_string().contains("ctx-flush"));

    let second = f.fake("project");
    for server in [&first, &second] {
        server.set_owner("multi", true);
    }
    second.register("sidebar-snapshot", |_| FakeReply::Ok(json!({"usagePercentage":35,"executeThreshold":90,"inputTokens":1,"contextLimit":100,"compartmentCount":1,"systemPromptTokens":1,"docsTokens":1,"compartmentTokens":1,"factTokens":1,"memoryTokens":1,"memoryBlockCount":1,"profileTokens":1,"conversationTokens":1,"toolCallTokens":1,"toolDefinitionTokens":1,"pendingOpsCount":1,"memoryCount":1,"tailHygiene":{"u":7,"t":10}})));
    second.register("flush", |_| FakeReply::Ok(json!({"ok":true})));
    h.attach("multi-chat", Some("multi"));
    listen(&mut h);
    assert!(
        h.last_space("multi-chat")
            .unwrap()
            .to_string()
            .contains("35.0%")
    );
    assert!(claims(&h, "multi-chat").to_string().contains("ctx-flush"));
    h.invoke_command("multi-chat", "ctx-flush", 42);
    h.pump();
    assert!(
        second
            .calls()
            .iter()
            .any(|c| c.method == "flush" && c.params["sessionId"] == "multi")
    );
    assert!(
        !first
            .calls()
            .iter()
            .any(|c| c.method == "flush" && c.params["sessionId"] == "multi")
    );
}

#[test]
fn no_sink_leaves_native_recomp_unclaimed() {
    let f = Fixture::new();
    let fake = f.fake("project");
    fake.set_owner("native", true);
    let mut h = f.hub();
    h.attach("chat", Some("native"));
    assert!(fake.hellos().is_empty());
    assert!(!claims(&h, "chat").to_string().contains("ctx-recomp"));
    assert!(fake.calls().is_empty());
}

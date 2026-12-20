//! Command scenarios.
use super::*;
use crate::fake::FakeReply;
use serde_json::json;

fn configure(fake: &FakeService, count: Option<u64>) {
    let mut snapshot = json!({"usagePercentage":20,"executeThreshold":90,"inputTokens":1,"contextLimit":100,"systemPromptTokens":1,"docsTokens":1,"compartmentTokens":1,"factTokens":1,"memoryTokens":1,"memoryBlockCount":1,"profileTokens":1,"conversationTokens":1,"toolCallTokens":1,"toolDefinitionTokens":1,"pendingOpsCount":1,"memoryCount":1});
    if let Some(count) = count {
        snapshot["compartmentCount"] = json!(count);
    }
    fake.register("sidebar-snapshot", move |_| FakeReply::Ok(snapshot.clone()));
    for method in ["recomp", "flush", "dream", "embed", "wrapup"] {
        fake.register(method, |_| FakeReply::Ok(json!({"ok":true})));
    }
}

fn recognise(h: &mut Harness, fake: &FakeService, native: &str) {
    h.tick();
    h.pump();
    fake.push(Some(native), "toast", json!({"message":"fresh"}));
    h.pump();
}

fn result(h: &Harness, request: u64, ok: bool) {
    let results = h.results();
    let found: Vec<_> = results.iter().filter(|v| v["request"] == request).collect();
    assert_eq!(found.len(), 1);
    assert_eq!(found[0]["ok"], ok);
}

#[test]
fn acting_commands_use_only_owner_and_correct_parameters() {
    let f = Fixture::new();
    let owner = f.fake("project");
    let other = f.fake("project");
    for fake in [&owner, &other] {
        fake.set_owner("native", true);
        configure(fake, Some(3));
    }
    let mut h = f.hub();
    h.attach("chat", Some("native"));
    recognise(&mut h, &owner, "native");
    for (request, command) in [(1, "ctx-flush"), (2, "ctx-dream"), (3, "ctx-wrapup")] {
        h.invoke_command("chat", command, request);
    }
    h.invoke_command("chat", "ctx-embed", 4);
    h.invoke_action("chat", "ctx-embed", &["start"], 5);
    h.invoke_command("chat", "ctx-recomp", 6);
    h.invoke_action("chat", "ctx-recomp", &["rebuild"], 7);
    h.pump();
    for request in 1..=7 {
        result(&h, request, true);
    }
    for (method, params) in [
        ("flush", json!({"sessionId":"native"})),
        ("dream", json!({"sessionId":"native"})),
        (
            "wrapup",
            json!({"sessionId":"native","messagesToKeep":20,"historyHandoff":true}),
        ),
        ("embed", json!({"sessionId":"native","action":"start"})),
        ("recomp", json!({"sessionId":"native","historyHandoff":true})),
    ] {
        assert_eq!(
            owner
                .calls()
                .iter()
                .filter(|c| c.method == method && c.params == params)
                .count(),
            1
        );
        assert!(
            !other
                .calls()
                .iter()
                .any(|c| c.method == method && c.params.get("sessionId").is_some())
        );
    }
    let probes: Vec<_> = owner
        .calls()
        .into_iter()
        .filter(|c| {
            ["recomp", "flush", "dream", "embed", "wrapup"].contains(&c.method.as_str())
                && c.params.get("sessionId").is_none()
        })
        .collect();
    assert_eq!(probes.len(), 5);
}

#[test]
fn unavailable_refused_and_cancelled_commands_do_not_act() {
    let f = Fixture::new();
    let fake = f.fake("project");
    fake.set_owner("native", true);
    configure(&fake, Some(2));
    fake.register("flush", |_| {
        FakeReply::Ok(json!({"ok":false,"error":"refused by service"}))
    });
    let mut h = f.hub();
    h.attach("chat", Some("native"));
    h.invoke_command("chat", "ctx-flush", 1);
    result(&h, 1, false);
    assert!(!fake.calls().iter().any(|c| c.method == "flush"));
    recognise(&mut h, &fake, "native");
    h.invoke_command("chat", "ctx-flush", 2);
    h.pump();
    result(&h, 2, false);
    assert!(
        h.results()
            .iter()
            .any(|v| v["request"] == 2 && v.to_string().contains("refused by service"))
    );
    h.invoke_command("chat", "ctx-recomp", 3);
    h.invoke_action("chat", "ctx-recomp", &["cancel"], 4);
    h.pump();
    result(&h, 3, true);
    result(&h, 4, true);
    assert!(
        !fake
            .calls()
            .iter()
            .any(|c| c.method == "recomp" && c.params.get("sessionId").is_some())
    );
}

#[test]
fn missing_method_is_neither_offered_nor_claimed() {
    let f = Fixture::new();
    let fake = f.fake("project");
    fake.set_owner("native", true);
    fake.register("flush", |_| FakeReply::Ok(json!({"ok":true})));
    let mut h = f.hub();
    h.attach("chat", Some("native"));
    recognise(&mut h, &fake, "native");
    for kind in ["commands", "claims"] {
        let line = h
            .lines()
            .into_iter()
            .rev()
            .find(|v| v["type"] == kind && v["session"] == "chat")
            .unwrap();
        assert!(line.to_string().contains("ctx-flush"));
        assert!(!line.to_string().contains("ctx-dream"));
    }
}

#[test]
fn missing_count_and_stale_picker_are_rejected() {
    let f = Fixture::new();
    let fake = f.fake("project");
    fake.set_owner("native", true);
    configure(&fake, None);
    let mut h = f.hub();
    h.attach("chat", Some("native"));
    recognise(&mut h, &fake, "native");
    h.invoke_command("chat", "ctx-recomp", 1);
    result(&h, 1, false);
    assert!(
        !fake
            .calls()
            .iter()
            .any(|c| c.method == "recomp" && c.params.get("sessionId").is_some())
    );
    configure(&fake, Some(2));
    h.refresh_tick();
    h.pump();
    h.invoke_command("chat", "ctx-recomp", 2);
    result(&h, 2, true);
    h.advance(Duration::from_secs(61));
    h.invoke_action("chat", "ctx-recomp", &["rebuild"], 3);
    result(&h, 3, false);
    h.invoke_command("chat", "ctx-recomp", 4);
    h.attach("chat", Some("new-native"));
    h.invoke_action("chat", "ctx-recomp", &["rebuild"], 5);
    result(&h, 5, false);
    assert!(
        !fake
            .calls()
            .iter()
            .any(|c| c.method == "recomp" && c.params.get("sessionId").is_some())
    );
}

#[test]
fn owner_change_rejects_open_picker() {
    let f = Fixture::new();
    let a = f.fake("project");
    let b = f.fake("project");
    for fake in [&a, &b] {
        fake.set_owner("native", true);
        configure(fake, Some(2));
    }
    let mut h = f.hub();
    h.attach("chat", Some("native"));
    recognise(&mut h, &a, "native");
    h.invoke_command("chat", "ctx-recomp", 1);
    result(&h, 1, true);
    b.push(Some("native"), "toast", json!({"message":"conflicting owner"}));
    h.pump();
    h.invoke_action("chat", "ctx-recomp", &["rebuild"], 2);
    result(&h, 2, false);
    for fake in [&a, &b] {
        assert!(
            !fake
                .calls()
                .iter()
                .any(|c| c.method == "recomp" && c.params.get("sessionId").is_some())
        );
    }
}

#[test]
fn timeout_and_recomp_refusal_are_immediate_errors() {
    let f = Fixture::new();
    let fake = f.fake("project");
    fake.set_owner("native", true);
    configure(&fake, Some(2));
    fake.register("flush", |_| {
        std::thread::sleep(Duration::from_millis(600));
        FakeReply::Ok(json!({"ok":true}))
    });
    fake.register("recomp", |_| {
        FakeReply::Ok(json!({"ok":false,"error":"rebuild refused"}))
    });
    let mut h = f.hub();
    h.attach("chat", Some("native"));
    recognise(&mut h, &fake, "native");
    h.invoke_command("chat", "ctx-flush", 1);
    h.pump();
    result(&h, 1, false);
    assert!(
        h.results()
            .iter()
            .any(|v| v["request"] == 1 && v.to_string().contains("did not answer"))
    );
    h.invoke_command("chat", "ctx-recomp", 2);
    h.invoke_action("chat", "ctx-recomp", &["rebuild"], 3);
    h.pump();
    result(&h, 3, false);
    assert!(
        h.results()
            .iter()
            .any(|v| v["request"] == 3 && v.to_string().contains("rebuild refused"))
    );
}

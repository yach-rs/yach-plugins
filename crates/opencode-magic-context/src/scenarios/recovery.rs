//! Recovery scenarios.
use super::*;
use crate::{fake::FakeReply, publish::HOLD_WINDOW};
use serde_json::json;

fn configure(fake: &FakeService, usage: u64) {
    fake.register("sidebar-snapshot", move |_| FakeReply::Ok(json!({"usagePercentage":usage,"executeThreshold":90,"inputTokens":1,"contextLimit":100,"compartmentCount":1,"systemPromptTokens":1,"docsTokens":1,"compartmentTokens":1,"factTokens":1,"memoryTokens":1,"memoryBlockCount":1,"profileTokens":1,"conversationTokens":1,"toolCallTokens":1,"toolDefinitionTokens":1,"pendingOpsCount":1,"memoryCount":1})));
    fake.register("flush", |_| FakeReply::Ok(json!({"ok":true})));
    fake.register("embed", |_| FakeReply::Ok(json!({"ok":true})));
}
fn claims(h: &Harness) -> String {
    h.lines()
        .into_iter()
        .rev()
        .find(|v| v["type"] == "claims" && v["session"] == "chat")
        .unwrap()
        .to_string()
}
fn publications(h: &Harness) -> usize {
    h.lines()
        .iter()
        .filter(|v| ["space", "claims", "commands"].contains(&v["type"].as_str().unwrap_or_default()))
        .count()
}
fn listen(h: &mut Harness) {
    h.tick();
    h.pump();
}
fn recognise(h: &mut Harness, fake: &FakeService) {
    fake.push(Some("native"), "toast", json!({"message":"fresh"}));
    h.pump();
}

#[test]
fn health_loss_and_new_owner_recover() {
    let f = Fixture::new();
    let first = f.fake("project");
    first.set_owner("native", true);
    configure(&first, 20);
    let mut h = f.hub();
    h.attach("chat", Some("native"));
    listen(&mut h);
    recognise(&mut h, &first);
    assert!(claims(&h).contains("ctx-flush"));
    assert!(h.last_space("chat").unwrap().to_string().contains("20.0%"));
    first.set_health_ok(false);
    listen(&mut h);
    assert!(
        h.lines()
            .iter()
            .any(|v| v["type"] == "space" && v.to_string().contains("Magic Context service stopped"))
    );
    assert!(!claims(&h).contains("ctx-flush"));
    let second = f.fake("project");
    second.set_owner("native", true);
    configure(&second, 40);
    listen(&mut h);
    recognise(&mut h, &second);
    assert!(claims(&h).contains("ctx-flush"));
    assert!(h.last_space("chat").unwrap().to_string().contains("40.0%"));
}

#[test]
fn missing_and_incompatible_handshake_are_distinct() {
    let f = Fixture::new();
    let fake = f.fake("project");
    let mut h = f.hub();
    h.attach("chat", Some("native"));
    listen(&mut h);
    assert!(
        h.last_space("chat")
            .unwrap()
            .to_string()
            .contains("not running")
    );
    fake.set_owner("native", true);
    fake.set_hello_ack_instance(false);
    listen(&mut h);
    assert!(
        h.last_space("chat")
            .unwrap()
            .to_string()
            .contains("replies cannot be read")
    );
    assert!(!claims(&h).contains("ctx-flush"));
    assert!(
        !fake
            .calls()
            .iter()
            .any(|call| call.method == "sidebar-snapshot")
    );
}

#[test]
fn incompatible_snapshot_after_recognition() {
    let f = Fixture::new();
    let mut h = f.hub();
    h.attach("chat", Some("native"));
    listen(&mut h);
    let replacement = f.fake("project");
    replacement.set_owner("native", true);
    replacement.register("sidebar-snapshot", |_| FakeReply::Ok(json!({})));
    listen(&mut h);
    assert!(
        replacement
            .hellos()
            .iter()
            .filter(|native| native.as_str() == "native")
            .count()
            >= 2
    );
    recognise(&mut h, &replacement);
    assert!(
        replacement
            .calls()
            .iter()
            .any(|call| call.method == "sidebar-snapshot" && call.params["sessionId"] == "native")
    );
    assert!(claims(&h).contains("ctx-status"));
    assert!(
        h.last_space("chat")
            .unwrap()
            .to_string()
            .contains("replies cannot be read")
    );
}

#[test]
fn picker_holds_updates_until_choice_or_expiry() {
    let f = Fixture::new();
    let fake = f.fake("project");
    fake.set_owner("native", true);
    configure(&fake, 20);
    let mut h = f.hub();
    h.attach("chat", Some("native"));
    listen(&mut h);
    recognise(&mut h, &fake);
    let before = publications(&h);
    h.refresh_tick();
    h.pump();
    assert_eq!(publications(&h), before);
    h.invoke_command("chat", "ctx-embed", 1);
    configure(&fake, 30);
    h.refresh_tick();
    h.pump();
    assert_eq!(publications(&h), before);
    h.invoke_action("chat", "ctx-embed", &["status"], 2);
    h.pump();
    assert!(h.last_space("chat").unwrap().to_string().contains("30.0%"));
    h.invoke_command("chat", "ctx-embed", 3);
    let before = publications(&h);
    configure(&fake, 40);
    h.refresh_tick();
    h.pump();
    assert_eq!(publications(&h), before);
    h.advance(HOLD_WINDOW);
    h.refresh_tick();
    h.pump();
    assert!(h.last_space("chat").unwrap().to_string().contains("40.0%"));
    let before = publications(&h);
    h.refresh_tick();
    h.pump();
    assert_eq!(publications(&h), before);
}

#[test]
fn failed_rehandshake_on_healthy_owner_withdraws_commands() {
    let f = Fixture::new();
    let fake = f.fake("project");
    fake.set_owner("native", true);
    configure(&fake, 20);
    let mut h = f.hub();
    h.attach("chat", Some("native"));
    listen(&mut h);
    recognise(&mut h, &fake);
    assert!(claims(&h).contains("ctx-flush"));
    fake.refuse_upgrades(true);
    fake.drop_sockets();
    let deadline = Instant::now() + Duration::from_secs(5);
    while claims(&h).contains("ctx-flush") && Instant::now() < deadline {
        h.pump();
    }
    assert!(!claims(&h).contains("ctx-flush"));
    assert!(
        h.last_space("chat")
            .unwrap()
            .to_string()
            .contains("service stopped")
    );
    let hellos = fake.hellos().len();
    fake.refuse_upgrades(false);
    let deadline = Instant::now() + Duration::from_secs(6);
    while fake.hellos().len() < hellos + 2 && Instant::now() < deadline {
        h.pump();
    }
    assert!(fake.hellos().len() >= hellos + 2);
    h.pump();
    recognise(&mut h, &fake);
    assert!(claims(&h).contains("ctx-flush"));
}

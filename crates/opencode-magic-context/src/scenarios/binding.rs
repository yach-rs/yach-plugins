//! Binding scenarios.
use super::*;
use crate::fake::FakeReply;
use serde_json::json;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    mpsc,
};

#[test]
fn attachment_updates_binding_and_detach_invalidates_it() {
    let f = Fixture::new();
    let fake = f.fake("project");
    fake.set_owner("one", true);
    fake.set_owner("two", true);
    let mut h = f.hub();
    h.attach("chat", None);
    h.tick();
    h.pump();
    assert!(fake.hellos().is_empty());
    assert!(fake.calls().is_empty());
    assert!(
        h.last_space("chat")
            .unwrap()
            .to_string()
            .contains("Gathering context information")
    );
    h.attach("chat", Some("one"));
    h.tick();
    h.pump();
    assert!(fake.hellos().iter().any(|s| s == "one"));
    h.attach("chat", Some("two"));
    h.tick();
    h.pump();
    assert!(fake.hellos().iter().any(|s| s == "two"));
    fake.push(Some("one"), "toast", json!({"message":"stale binding"}));
    h.pump();
    assert!(
        !h.lines()
            .iter()
            .any(|line| line.to_string().contains("stale binding"))
    );
    h.detach("chat");
    fake.push(Some("two"), "toast", json!({"message":"detached binding"}));
    h.pump();
    assert!(
        !h.lines()
            .iter()
            .any(|line| line.to_string().contains("detached binding"))
    );
}

#[test]
fn unattached_messages_only_return_errors() {
    let f = Fixture::new();
    let mut h = f.hub();
    h.invoke_command("missing", "ctx-status", 1);
    h.invoke_action("missing", "ctx-recomp", &["rebuild"], 2);
    let lines = h.lines();
    assert_eq!(lines.len(), 2);
    for request in [1, 2] {
        assert_eq!(
            lines
                .iter()
                .filter(|v| v["type"] == "result" && v["request"] == request && v["ok"] == false)
                .count(),
            1
        );
    }
}

#[test]
fn in_flight_rebind_and_detach_answer_once_and_ignore_late_replies() {
    for detach in [false, true] {
        let f = Fixture::new();
        let old = f.fake("project");
        let new = f.fake("project");
        old.set_owner("one", true);
        new.set_owner("two", true);
        let (tx, rx) = mpsc::channel();
        let release = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&release);
        old.register("flush", move |_| {
            let _ = tx.send(());
            while !flag.load(Ordering::Acquire) {
                std::thread::sleep(Duration::from_millis(5));
            }
            FakeReply::Ok(json!({"ok":true}))
        });
        new.register("flush", |_| FakeReply::Ok(json!({"ok":true})));
        let mut h = f.hub();
        h.attach("chat", Some("one"));
        h.tick();
        h.pump();
        old.push(Some("one"), "toast", json!({"message":"fresh"}));
        h.pump();
        h.invoke_command("chat", "ctx-flush", 10);
        rx.recv_timeout(Duration::from_secs(2))
            .expect("old call started");
        if detach {
            h.detach("chat");
        } else {
            h.attach("chat", Some("two"));
        }
        assert_eq!(
            h.results()
                .iter()
                .filter(|v| v["request"] == 10 && v["ok"] == false)
                .count(),
            1
        );
        release.store(true, Ordering::Release);
        h.pump();
        assert_eq!(h.results().iter().filter(|v| v["request"] == 10).count(), 1);
        assert!(
            !new.calls()
                .iter()
                .any(|c| c.method == "flush" && c.params.get("sessionId").is_some())
        );
    }
}

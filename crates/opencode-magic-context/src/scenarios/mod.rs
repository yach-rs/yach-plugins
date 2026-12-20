//! Integration scenarios.
#![allow(dead_code)]

mod binding;
mod commands;
mod notifications;
mod recognition;
mod recovery;

use crate::{
    events::{Event, Handler},
    fake::FakeService,
    presenter::MagicPresenter,
    session::{Hub, Timeouts},
    wire::Incoming,
};
use serde_json::Value;
use std::{
    fmt::Write as _,
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
        mpsc::{self, Receiver},
    },
    time::{Duration, Instant},
};

static NEXT_FIXTURE: AtomicU64 = AtomicU64::new(1);

struct Fixture {
    storage: PathBuf,
}
impl Fixture {
    fn new() -> Self {
        let mut name = String::from("magic-scenario-");
        write!(
            &mut name,
            "{}-{}",
            std::process::id(),
            NEXT_FIXTURE.fetch_add(1, Ordering::Relaxed)
        )
        .unwrap();
        let storage = std::env::temp_dir().join(name);
        std::fs::create_dir(&storage).unwrap();
        Self { storage }
    }
    fn fake(&self, project: &str) -> FakeService {
        FakeService::start(&self.storage, project)
    }
    fn hub(&self) -> Harness {
        let (tx, rx) = mpsc::channel();
        let clock = Arc::new(Mutex::new(Instant::now()));
        let current = Arc::clone(&clock);
        let hub = Hub::new(MagicPresenter, Some(self.storage.clone()), tx, Timeouts::for_tests())
            .with_clock(Box::new(move || *current.lock().unwrap()));
        Harness {
            hub,
            rx,
            clock,
            output: Vec::new(),
        }
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.storage);
    }
}

struct Harness {
    hub: Hub<MagicPresenter>,
    rx: Receiver<Event>,
    clock: Arc<Mutex<Instant>>,
    output: Vec<u8>,
}
impl Harness {
    fn feed(&mut self, event: Event) {
        self.hub.handle(event, &mut self.output).unwrap();
    }
    fn attach(&mut self, session: &str, native: Option<&str>) {
        self.feed(Event::Host(Incoming::AttachSession {
            session: session.into(),
            harness: "opencode".into(),
            acp_session_id: native.map(str::to_owned),
        }));
    }
    fn detach(&mut self, session: &str) {
        self.feed(Event::Host(Incoming::DetachSession {
            session: session.into(),
        }));
    }
    fn invoke_command(&mut self, session: &str, command: &str, request: u64) {
        self.feed(Event::Host(Incoming::InvokeCommand {
            session: session.into(),
            command: command.into(),
            request,
        }));
    }
    fn invoke_action(&mut self, session: &str, action: &str, path: &[&str], request: u64) {
        self.feed(Event::Host(Incoming::InvokeAction {
            session: session.into(),
            action: action.into(),
            path: path.iter().map(|s| (*s).to_owned()).collect(),
            request,
        }));
    }
    fn tick(&mut self) {
        self.feed(Event::DiscoveryTick);
    }
    fn refresh_tick(&mut self) {
        self.feed(Event::RefreshTick);
    }
    fn pump(&mut self) {
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline {
            match self.rx.recv_timeout(Duration::from_millis(350)) {
                Ok(event) => self.feed(event),
                Err(_) => break,
            }
        }
    }
    fn advance(&mut self, d: Duration) {
        *self.clock.lock().unwrap() += d;
    }
    fn lines(&self) -> Vec<Value> {
        std::str::from_utf8(&self.output)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }
    fn last_space(&self, session: &str) -> Option<Value> {
        self.lines()
            .into_iter()
            .rev()
            .find(|line| line["type"] == "space" && line["session"] == session)
    }
    fn results(&self) -> Vec<Value> {
        self.lines()
            .into_iter()
            .filter(|line| line["type"] == "result")
            .collect()
    }
}

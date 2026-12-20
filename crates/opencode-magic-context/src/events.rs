//! Shared events and the single stdout-writing loop.
use crate::{
    discovery::ServerRecord,
    rpc::{OwnerAnswer, RpcOutcome},
    wire::{self, Incoming},
};
use std::{
    io::{self, Write},
    sync::mpsc::Sender,
    thread,
    time::Duration,
};

#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ServerId {
    pub instance: String,
    pub pid: u32,
    pub port: u16,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct StreamId {
    pub server: ServerId,
    pub native: String,
    pub epoch: u64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Notification {
    pub id: u64,
    pub session: Option<String>,
    pub kind: String,
    pub payload: serde_json::Value,
}

pub enum ServiceEvent {
    Handshaken {
        stream: StreamId,
    },
    Incompatible {
        stream: StreamId,
    },
    Notification {
        stream: StreamId,
        notification: Notification,
        fresh: bool,
    },
    SocketDown {
        stream: StreamId,
    },
    HandshakeFailed {
        stream: StreamId,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JobMeta {
    pub job: u64,
}
pub enum JobResult {
    Rpc(RpcOutcome),
    Owner(OwnerAnswer),
    Discovery(Vec<ServerRecord>),
}
pub struct Completion {
    pub meta: JobMeta,
    pub result: JobResult,
}
pub enum Event {
    Host(Incoming),
    HostClosed,
    DiscoveryTick,
    RefreshTick,
    Service(ServiceEvent),
    Completed(Completion),
}
pub type EventTx = Sender<Event>;
pub enum Flow {
    Continue,
    Stop,
}
pub trait Handler {
    fn handle(&mut self, event: Event, out: &mut dyn Write) -> io::Result<Flow>;
}

pub fn spawn_ticks(tx: EventTx, discovery: Duration, refresh: Duration) {
    for (interval, discovery_tick) in [(discovery, true), (refresh, false)] {
        let tx = tx.clone();
        thread::spawn(move || {
            loop {
                thread::sleep(interval);
                let event = if discovery_tick {
                    Event::DiscoveryTick
                } else {
                    Event::RefreshTick
                };
                if tx.send(event).is_err() {
                    break;
                }
            }
        });
    }
}

pub fn spawn_job(tx: EventTx, meta: JobMeta, work: impl FnOnce() -> JobResult + Send + 'static) {
    thread::spawn(move || {
        let result = work();
        let _ = tx.send(Event::Completed(Completion { meta, result }));
    });
}

pub fn run_events<H: Handler>(
    handler: &mut H,
    out: &mut impl Write,
    events: impl IntoIterator<Item = Event>,
) -> io::Result<()> {
    out.write_all(wire::ready("opencode.magic-context", "Magic Context", &["opencode".into()]).as_bytes())?;
    out.flush()?;
    for event in events {
        if matches!(
            event,
            Event::HostClosed | Event::Host(Incoming::Initialize { protocol: 0 | 2.. })
        ) {
            break;
        }
        if matches!(handler.handle(event, out)?, Flow::Stop) {
            break;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    struct TestHandler {
        count: usize,
        stop: bool,
    }
    impl Handler for TestHandler {
        fn handle(&mut self, _: Event, out: &mut dyn Write) -> io::Result<Flow> {
            self.count += 1;
            out.write_all(b"handled\n")?;
            Ok(if self.stop { Flow::Stop } else { Flow::Continue })
        }
    }
    #[test]
    fn ready_first_and_stop() {
        let mut handler = TestHandler { count: 0, stop: true };
        let mut out = Vec::new();
        run_events(&mut handler, &mut out, [Event::DiscoveryTick, Event::RefreshTick]).unwrap();
        let text = String::from_utf8(out).unwrap();
        let mut lines = text.lines();
        let ready: serde_json::Value = serde_json::from_str(lines.next().unwrap()).unwrap();
        assert_eq!(ready["type"], "ready");
        assert_eq!(ready["harnesses"], serde_json::json!(["opencode"]));
        assert_eq!(lines.next(), Some("handled"));
        assert_eq!(handler.count, 1);
    }
    #[test]
    fn mismatch_and_host_close_stop() {
        for event in [Event::Host(Incoming::Initialize { protocol: 2 }), Event::HostClosed] {
            let mut handler = TestHandler { count: 0, stop: false };
            run_events(&mut handler, &mut Vec::new(), [event, Event::DiscoveryTick]).unwrap();
            assert_eq!(handler.count, 0);
        }
    }
    #[test]
    fn write_failure_stops() {
        struct Broken;
        impl Write for Broken {
            fn write(&mut self, _: &[u8]) -> io::Result<usize> {
                Err(io::ErrorKind::BrokenPipe.into())
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        let mut handler = TestHandler { count: 0, stop: false };
        assert!(run_events(&mut handler, &mut Broken, [Event::DiscoveryTick]).is_err());
        assert_eq!(handler.count, 0);
    }
    #[test]
    fn job_delivers_one_completion() {
        let (tx, rx) = mpsc::channel();
        let meta = JobMeta { job: 1 };
        spawn_job(tx, meta.clone(), || JobResult::Owner(OwnerAnswer::Owner(true)));
        let Event::Completed(completion) = rx.recv().unwrap() else {
            panic!("expected completion")
        };
        assert_eq!(completion.meta, meta);
        assert!(matches!(completion.result, JobResult::Owner(OwnerAnswer::Owner(true))));
        assert!(rx.recv().is_err());
    }
}

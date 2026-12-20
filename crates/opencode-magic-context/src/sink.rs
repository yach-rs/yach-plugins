//! Authenticated notification streams and their per-listener replay fences.
use std::{
    collections::HashSet,
    io,
    net::{SocketAddr, TcpStream},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use crate::{
    discovery::ServerRecord,
    events::{Event, EventTx, Notification, ServerId, ServiceEvent, StreamId},
};
use serde_json::{Value, json};
use tungstenite::{Message, WebSocket, client::IntoClientRequest};

const POLL: Duration = Duration::from_millis(200);
const HANDSHAKE: Duration = Duration::from_secs(3);

pub struct SinkHandle {
    stop: Arc<AtomicBool>,
    #[cfg(test)]
    thread: thread::JoinHandle<()>,
}
impl SinkHandle {
    pub fn close(&self) {
        self.stop.store(true, Ordering::Release);
    }
    #[cfg(test)]
    pub fn is_finished(&self) -> bool {
        self.thread.is_finished()
    }
}

pub fn spawn_sink(server: &ServerRecord, native: &str, epoch: u64, tx: EventTx) -> SinkHandle {
    let server = server.clone();
    let stream = StreamId {
        server: ServerId {
            instance: server.instance.clone(),
            pid: server.pid,
            port: server.port,
        },
        native: native.to_owned(),
        epoch,
    };
    let stop = Arc::new(AtomicBool::new(false));
    let signal = Arc::clone(&stop);
    let thread = thread::spawn(move || run(&server, &stream, &tx, &signal));
    #[cfg(not(test))]
    drop(thread);
    SinkHandle {
        stop,
        #[cfg(test)]
        thread,
    }
}

fn emit(tx: &EventTx, event: ServiceEvent) -> bool {
    tx.send(Event::Service(event)).is_ok()
}

fn run(server: &ServerRecord, stream: &StreamId, tx: &EventTx, stop: &AtomicBool) {
    let mut baseline = None;
    let mut seen = HashSet::new();
    let mut delay = Duration::from_millis(500);
    while !stop.load(Ordering::Acquire) {
        let mut handshaken = false;
        let result = connect(server).and_then(|mut socket| {
            let result = session(
                &mut socket,
                server,
                stream,
                tx,
                stop,
                &mut baseline,
                &mut seen,
                &mut handshaken,
            );
            let _ = socket.close(None);
            result
        });
        if handshaken {
            delay = Duration::from_millis(500);
        }
        if stop.load(Ordering::Acquire) {
            break;
        }
        if result.is_err() && !emit(tx, ServiceEvent::HandshakeFailed { stream: stream.clone() }) {
            break;
        }
        let until = Instant::now() + delay;
        while !stop.load(Ordering::Acquire) && Instant::now() < until {
            thread::sleep(POLL.min(until.saturating_duration_since(Instant::now())));
        }
        delay = (delay * 2).min(Duration::from_secs(10));
    }
}

fn connect(server: &ServerRecord) -> Result<WebSocket<TcpStream>, ()> {
    let address = SocketAddr::from(([127, 0, 0, 1], server.port));
    let tcp = TcpStream::connect_timeout(&address, Duration::from_secs(2)).map_err(|_| ())?;
    tcp.set_read_timeout(Some(Duration::from_secs(2)))
        .map_err(|_| ())?;
    tcp.set_write_timeout(Some(Duration::from_secs(2)))
        .map_err(|_| ())?;
    let url = ["ws://127.0.0.1:", &server.port.to_string(), "/ws"].concat();
    let mut request = url.into_client_request().map_err(|_| ())?;
    let auth = ["Bearer ", &server.token].concat();
    request
        .headers_mut()
        .insert("Authorization", auth.parse().map_err(|_| ())?);
    let (socket, _) = tungstenite::client(request, tcp).map_err(|_| ())?;
    socket
        .get_ref()
        .set_read_timeout(Some(POLL))
        .map_err(|_| ())?;
    Ok(socket)
}

fn send(socket: &mut WebSocket<TcpStream>, value: Value) -> Result<(), ()> {
    socket
        .send(Message::Text(value.to_string().into()))
        .map_err(|_| ())
}

fn parse_notification(frame: &Value) -> Option<Notification> {
    if frame.get("type")?.as_str()? != "notification" {
        return None;
    }
    let item = frame.get("notification")?;
    let payload = item.get("payload")?;
    if !payload.is_object() {
        return None;
    }
    let session = match item.get("sessionId") {
        None => None,
        Some(value) => Some(value.as_str()?.to_owned()),
    };
    Some(Notification {
        id: item.get("id")?.as_u64()?,
        session,
        kind: item.get("type")?.as_str()?.to_owned(),
        payload: payload.clone(),
    })
}

#[allow(clippy::too_many_arguments)]
fn session(
    socket: &mut WebSocket<TcpStream>,
    server: &ServerRecord,
    stream: &StreamId,
    tx: &EventTx,
    stop: &AtomicBool,
    baseline: &mut Option<u64>,
    seen: &mut HashSet<(String, Option<String>, u64)>,
    handshaken: &mut bool,
) -> Result<(), ()> {
    let hello = json!({"type":"hello", "token":server.token, "sessionId":stream.native, "protocol":2});
    send(socket, hello.clone())?;
    let mut phase = 0;
    let mut deadline = Instant::now() + HANDSHAKE;
    let mut instance = String::new();
    let mut pending = Vec::new();
    let mut highest = 0;
    loop {
        if stop.load(Ordering::Acquire) {
            return Ok(());
        }
        if phase < 2 && Instant::now() >= deadline {
            return Err(());
        }
        let message = match socket.read() {
            Ok(message) => message,
            Err(tungstenite::Error::Io(error))
                if matches!(error.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut) =>
            {
                continue;
            }
            Err(_) => {
                if phase == 2 {
                    let _ = emit(tx, ServiceEvent::SocketDown { stream: stream.clone() });
                    return Ok(());
                }
                return Err(());
            }
        };
        if matches!(message, Message::Close(_)) {
            if phase == 2 {
                let _ = emit(tx, ServiceEvent::SocketDown { stream: stream.clone() });
                return Ok(());
            }
            return Err(());
        }
        let Message::Text(text) = message else { continue };
        let Ok(frame) = serde_json::from_str::<Value>(&text) else {
            continue;
        };
        if frame.get("type").and_then(Value::as_str) == Some("hello-ack") && phase < 2 {
            let Some(id) = frame
                .get("instanceId")
                .and_then(Value::as_str)
                .filter(|id| !id.is_empty())
            else {
                let _ = emit(tx, ServiceEvent::Incompatible { stream: stream.clone() });
                return Err(());
            };
            if frame.get("protocol").and_then(Value::as_u64) != Some(2) {
                let _ = emit(tx, ServiceEvent::Incompatible { stream: stream.clone() });
                return Err(());
            }
            if phase == 1 && instance != id {
                return Err(());
            }
            instance = id.to_owned();
            if phase == 0 {
                phase = 1;
                send(socket, hello.clone())?;
                deadline = Instant::now() + HANDSHAKE;
            } else {
                phase = 2;
                let fence = *baseline.get_or_insert(highest);
                if !emit(tx, ServiceEvent::Handshaken { stream: stream.clone() }) {
                    return Err(());
                }
                *handshaken = true;
                for notification in pending.drain(..) {
                    deliver(socket, tx, stream, &instance, notification, fence, seen)?;
                }
            }
            continue;
        }
        if let Some(notification) = parse_notification(&frame) {
            if phase < 2 {
                highest = highest.max(notification.id);
                pending.push(notification);
            } else {
                deliver(socket, tx, stream, &instance, notification, baseline.unwrap_or(0), seen)?;
            }
        }
    }
}

fn deliver(
    socket: &mut WebSocket<TcpStream>,
    tx: &EventTx,
    stream: &StreamId,
    instance: &str,
    notification: Notification,
    baseline: u64,
    seen: &mut HashSet<(String, Option<String>, u64)>,
) -> Result<(), ()> {
    let id = notification.id;
    let key = (instance.to_owned(), notification.session.clone(), id);
    if seen.insert(key)
        && !emit(
            tx,
            ServiceEvent::Notification {
                stream: stream.clone(),
                fresh: id > baseline,
                notification,
            },
        )
    {
        return Err(());
    }
    send(socket, json!({"type":"ack", "ids":[id]}))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{discovery::list_records, fake::FakeService};
    use std::{
        path::PathBuf,
        sync::{atomic::AtomicU64, mpsc},
        time::Instant,
    };

    static NEXT: AtomicU64 = AtomicU64::new(0);
    fn fixture() -> (PathBuf, FakeService, ServerRecord) {
        let path = std::env::temp_dir().join(
            [
                "sink-",
                &std::process::id().to_string(),
                "-",
                &NEXT.fetch_add(1, Ordering::Relaxed).to_string(),
            ]
            .concat(),
        );
        let fake = FakeService::start(&path, "/isolated");
        let record = list_records(&path).pop().unwrap();
        (path, fake, record)
    }
    fn wait_for(rx: &mpsc::Receiver<Event>, predicate: impl Fn(&ServiceEvent) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let event = rx
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .expect("event");
            if let Event::Service(event) = event {
                if predicate(&event) {
                    return;
                }
            }
        }
    }
    fn wait_ack(fake: &FakeService, id: u64) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while !fake.acked().contains(&id) {
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(10));
        }
    }
    #[test]
    fn fence_and_ack_all_valid_frames() {
        let (path, fake, record) = fixture();
        let old = fake.queue_notification(Some("native"), "old", json!({}));
        let (tx, rx) = mpsc::channel();
        let handle = spawn_sink(&record, "native", 1, tx);
        wait_for(&rx, |event| matches!(event, ServiceEvent::Handshaken { .. }));
        wait_for(
            &rx,
            |event| matches!(event, ServiceEvent::Notification { notification, fresh: false, .. } if notification.id == old),
        );
        let live = fake.push(Some("native"), "unknown", json!({}));
        wait_for(
            &rx,
            |event| matches!(event, ServiceEvent::Notification { notification, fresh: true, .. } if notification.id == live),
        );
        let other = fake.push_misrouted("native", Some("other"), "action", json!({}));
        wait_for(
            &rx,
            |event| matches!(event, ServiceEvent::Notification { notification, .. } if notification.id == other && notification.session.as_deref() == Some("other")),
        );
        let global = fake.push_misrouted("native", None, "action", json!({}));
        wait_for(
            &rx,
            |event| matches!(event, ServiceEvent::Notification { notification, .. } if notification.id == global && notification.session.is_none()),
        );
        fake.inject_raw(
            "native",
            r#"{"type":"notification","notification":{"id":999999,"type":"bad","payload":null}}"#,
        );
        for id in [old, live, other, global] {
            wait_ack(&fake, id);
        }
        assert!(!fake.acked().contains(&999999));
        assert!(fake.hellos().iter().filter(|s| *s == "native").count() >= 2);
        handle.close();
        drop(fake);
        let _ = std::fs::remove_dir_all(path);
    }
    #[test]
    fn each_native_has_its_own_fence_and_missing_instance_fails_closed() {
        let (path, fake, record) = fixture();
        let (tx, rx) = mpsc::channel();
        let first = spawn_sink(&record, "first", 1, tx.clone());
        wait_for(&rx, |event| matches!(event, ServiceEvent::Handshaken { .. }));
        let old = fake.queue_notification(Some("second"), "old", json!({}));
        let second = spawn_sink(&record, "second", 2, tx.clone());
        wait_for(
            &rx,
            |event| matches!(event, ServiceEvent::Notification { notification, fresh: false, .. } if notification.id == old),
        );
        fake.set_hello_ack_instance(false);
        let third = spawn_sink(&record, "third", 3, tx);
        wait_for(
            &rx,
            |event| matches!(event, ServiceEvent::Incompatible { stream } if stream.native == "third"),
        );
        first.close();
        second.close();
        third.close();
        drop(fake);
        let _ = std::fs::remove_dir_all(path);
    }
    #[test]
    fn disconnect_reports_failed_rehandshake_and_closes() {
        let (path, fake, record) = fixture();
        let (tx, rx) = mpsc::channel();
        let handle = spawn_sink(&record, "native", 42, tx);
        wait_for(
            &rx,
            |event| matches!(event, ServiceEvent::Handshaken { stream } if stream.native == "native" && stream.epoch == 42),
        );
        fake.stop();
        wait_for(
            &rx,
            |event| matches!(event, ServiceEvent::SocketDown { stream } if stream.native == "native" && stream.epoch == 42),
        );
        wait_for(
            &rx,
            |event| matches!(event, ServiceEvent::HandshakeFailed { stream } if stream.native == "native" && stream.epoch == 42),
        );
        handle.close();
        let deadline = Instant::now() + Duration::from_secs(5);
        while !handle.is_finished() {
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(10));
        }
        drop(fake);
        let _ = std::fs::remove_dir_all(path);
    }
    #[test]
    fn reconnect_delivers_disconnected_notification_after_handshake() {
        let (path, fake, record) = fixture();
        let (tx, rx) = mpsc::channel();
        let handle = spawn_sink(&record, "native", 1, tx);
        wait_for(&rx, |event| matches!(event, ServiceEvent::Handshaken { .. }));
        fake.refuse_upgrades(true);
        fake.drop_sockets();
        wait_for(&rx, |event| matches!(event, ServiceEvent::SocketDown { .. }));
        wait_for(&rx, |event| matches!(event, ServiceEvent::HandshakeFailed { .. }));
        let queued = fake.queue_notification(Some("native"), "queued", json!({}));
        fake.refuse_upgrades(false);
        loop {
            match rx
                .recv_timeout(Duration::from_secs(5))
                .expect("reconnect event")
            {
                Event::Service(ServiceEvent::Handshaken { .. }) => break,
                Event::Service(ServiceEvent::Notification { .. }) => panic!("notification before handshake"),
                _ => {}
            }
        }
        wait_for(
            &rx,
            |event| matches!(event, ServiceEvent::Notification { notification, fresh: true, .. } if notification.id == queued),
        );
        wait_ack(&fake, queued);
        handle.close();
        drop(fake);
        let _ = std::fs::remove_dir_all(path);
    }
    #[test]
    fn wrong_protocol_ack_is_incompatible() {
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = thread::spawn(move || {
            let (tcp, _) = listener.accept().unwrap();
            let mut socket = tungstenite::accept(tcp).unwrap();
            socket.read().unwrap();
            socket
                .send(Message::Text(
                    json!({"type":"hello-ack", "instanceId":"server", "protocol":1})
                        .to_string()
                        .into(),
                ))
                .unwrap();
        });
        let record = ServerRecord {
            instance: "server".into(),
            pid: 1,
            port,
            token: "token".into(),
            started_at: None,
            kind: None,
            port_file: PathBuf::new(),
        };
        let (tx, rx) = mpsc::channel();
        let handle = spawn_sink(&record, "native", 1, tx);
        wait_for(&rx, |event| matches!(event, ServiceEvent::Incompatible { .. }));
        wait_for(&rx, |event| matches!(event, ServiceEvent::HandshakeFailed { .. }));
        handle.close();
        server.join().unwrap();
    }
}

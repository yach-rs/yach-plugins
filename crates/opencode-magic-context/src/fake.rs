//! Isolated, in-process implementation of the Magic Context test transport.
#![allow(dead_code)]

use std::collections::{HashMap, hash_map::DefaultHasher};
use std::fmt::Write as _;
use std::hash::{Hash, Hasher};
use std::io::{Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};
use tungstenite::{Message, accept};

static NEXT_INSTANCE: AtomicU64 = AtomicU64::new(1);
const MAX_BODY: usize = 1_048_576;
type Handler = Arc<dyn Fn(&Value) -> FakeReply + Send + Sync>;

pub(crate) enum FakeReply {
    Ok(Value),
    Error(String),
    Raw { status: u16, body: Value },
}

#[derive(Clone, Debug)]
pub(crate) struct FakeCall {
    pub(crate) method: String,
    pub(crate) params: Value,
    pub(crate) authed: bool,
}

struct Sink {
    id: u64,
    session: Option<String>,
    tx: mpsc::Sender<String>,
}

struct State {
    handlers: HashMap<String, Handler>,
    owners: HashMap<String, bool>,
    calls: Vec<FakeCall>,
    hellos: Vec<String>,
    acked: Vec<u64>,
    queue: Vec<Value>,
    sinks: Vec<Sink>,
    next_id: u64,
    next_sink: u64,
    health_ok: bool,
    hello_instance: bool,
    refuse_upgrade: bool,
    kick: u64,
}

pub(crate) struct FakeService {
    state: Arc<Mutex<State>>,
    stopped: Arc<AtomicBool>,
    path: PathBuf,
    instance: String,
    token: String,
    port: u16,
    pid: u32,
}

impl FakeService {
    pub(crate) fn start(storage: &Path, project_dir: &str) -> Self {
        let listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind fake");
        listener.set_nonblocking(true).expect("nonblocking fake");
        let port = listener.local_addr().expect("fake address").port();
        let serial = NEXT_INSTANCE.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id();
        let instance = serial.to_string();
        let mut token = String::from("fake-token-");
        token.push_str(&instance);
        let mut hash = DefaultHasher::new();
        project_dir.hash(&mut hash);
        let mut directory = String::new();
        write!(&mut directory, "{:016x}", hash.finish()).expect("hash directory");
        let dir = storage.join("rpc").join(directory);
        std::fs::create_dir_all(&dir).expect("create fake directory");
        let mut filename = String::from("port-");
        write!(&mut filename, "{pid}-{instance}.json").expect("port filename");
        let path = dir.join(filename);
        let started_at = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock")
            .as_millis();
        std::fs::write(&path, json!({"port":port,"pid":pid,"started_at":started_at,"kind":"OpenCode server","token":token,"instance_id":instance}).to_string()).expect("write port file");
        let state = Arc::new(Mutex::new(State {
            handlers: HashMap::new(),
            owners: HashMap::new(),
            calls: Vec::new(),
            hellos: Vec::new(),
            acked: Vec::new(),
            queue: Vec::new(),
            sinks: Vec::new(),
            next_id: 1,
            next_sink: 1,
            health_ok: true,
            hello_instance: true,
            refuse_upgrade: false,
            kick: 0,
        }));
        let stopped = Arc::new(AtomicBool::new(false));
        let server_state = Arc::clone(&state);
        let server_stop = Arc::clone(&stopped);
        let server_token = token.clone();
        let server_instance = instance.clone();
        thread::spawn(move || {
            while !server_stop.load(Ordering::Acquire) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        let state = Arc::clone(&server_state);
                        let stop = Arc::clone(&server_stop);
                        let token = server_token.clone();
                        let instance = server_instance.clone();
                        thread::spawn(move || handle_connection(stream, state, stop, &token, &instance, pid));
                    }
                    Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => thread::sleep(Duration::from_millis(5)),
                    Err(_) => break,
                }
            }
        });
        Self {
            state,
            stopped,
            path,
            instance,
            token,
            port,
            pid,
        }
    }

    pub(crate) fn instance(&self) -> String {
        self.instance.clone()
    }
    pub(crate) fn pid(&self) -> u32 {
        self.pid
    }
    pub(crate) fn port(&self) -> u16 {
        self.port
    }
    pub(crate) fn token(&self) -> String {
        self.token.clone()
    }
    pub(crate) fn register(&self, method: &str, handler: impl Fn(&Value) -> FakeReply + Send + Sync + 'static) {
        self.state
            .lock()
            .expect("state")
            .handlers
            .insert(method.into(), Arc::new(handler));
    }
    pub(crate) fn set_owner(&self, native: &str, owner: bool) {
        self.state
            .lock()
            .expect("state")
            .owners
            .insert(native.into(), owner);
    }
    pub(crate) fn calls(&self) -> Vec<FakeCall> {
        self.state.lock().expect("state").calls.clone()
    }
    pub(crate) fn hellos(&self) -> Vec<String> {
        self.state.lock().expect("state").hellos.clone()
    }
    pub(crate) fn acked(&self) -> Vec<u64> {
        self.state.lock().expect("state").acked.clone()
    }
    pub(crate) fn set_health_ok(&self, value: bool) {
        self.state.lock().expect("state").health_ok = value;
    }
    pub(crate) fn set_hello_ack_instance(&self, value: bool) {
        self.state.lock().expect("state").hello_instance = value;
    }
    pub(crate) fn refuse_upgrades(&self, value: bool) {
        self.state.lock().expect("state").refuse_upgrade = value;
    }
    pub(crate) fn drop_sockets(&self) {
        self.state.lock().expect("state").kick += 1;
    }
    pub(crate) fn stop(&self) {
        self.stopped.store(true, Ordering::Release);
        let _ = std::fs::remove_file(&self.path);
    }
    pub(crate) fn queue_notification(&self, session: Option<&str>, kind: &str, payload: Value) -> u64 {
        self.notification(session, kind, payload, None, false)
    }
    pub(crate) fn push(&self, session: Option<&str>, kind: &str, payload: Value) -> u64 {
        self.notification(session, kind, payload, None, true)
    }
    pub(crate) fn push_misrouted(
        &self,
        to_native: &str,
        tagged_session: Option<&str>,
        kind: &str,
        payload: Value,
    ) -> u64 {
        self.notification(tagged_session, kind, payload, Some(to_native), true)
    }
    pub(crate) fn inject_raw(&self, native: &str, text: &str) {
        let state = self.state.lock().expect("state");
        for sink in &state.sinks {
            if sink.session.as_deref() == Some(native) {
                let _ = sink.tx.send(text.into());
            }
        }
    }
    fn notification(&self, session: Option<&str>, kind: &str, payload: Value, target: Option<&str>, live: bool) -> u64 {
        let mut state = self.state.lock().expect("state");
        let id = state.next_id;
        state.next_id += 1;
        let mut item = json!({"id":id,"type":kind,"payload":payload});
        if let Some(session) = session {
            item["sessionId"] = json!(session);
        }
        state.queue.push(item.clone());
        if live {
            let frame = json!({"type":"notification","notification":item}).to_string();
            for sink in &state.sinks {
                let matches = if let Some(target) = target {
                    sink.session.as_deref() == Some(target)
                } else {
                    session.is_none() || sink.session.as_deref() == session
                };
                if matches {
                    let _ = sink.tx.send(frame.clone());
                }
            }
        }
        id
    }
}

impl Drop for FakeService {
    fn drop(&mut self) {
        self.stop();
    }
}

fn response(stream: &mut TcpStream, status: u16, body: &str, content_type: &str) {
    let reason = match status {
        200 => "OK",
        400 => "Bad Request",
        401 => "Unauthorized",
        404 => "Not Found",
        413 => "Payload Too Large",
        _ => "Internal Server Error",
    };
    let _ = write!(
        stream,
        "HTTP/1.1 {status} {reason}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
}

fn handle_connection(
    mut stream: TcpStream,
    state: Arc<Mutex<State>>,
    stopped: Arc<AtomicBool>,
    token: &str,
    instance: &str,
    pid: u32,
) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
    let mut peek = [0u8; 16384];
    let start = std::time::Instant::now();
    let size = loop {
        match stream.peek(&mut peek) {
            Ok(n) if n > 0 && peek[..n].windows(4).any(|w| w == b"\r\n\r\n") => break n,
            Ok(n) if n < peek.len() && start.elapsed() < Duration::from_secs(2) => {
                thread::sleep(Duration::from_millis(1))
            }
            _ => return,
        }
    };
    let header = String::from_utf8_lossy(&peek[..size]);
    let mut lines = header.lines();
    let first = lines.next().unwrap_or_default();
    let mut parts = first.split_whitespace();
    let verb = parts.next().unwrap_or_default();
    let route = parts.next().unwrap_or_default();
    let authed = lines.clone().any(|line| {
        line.split_once(':').is_some_and(|(key, value)| {
            key.eq_ignore_ascii_case("authorization") && value.trim().strip_prefix("Bearer ") == Some(token)
        })
    });
    if route.split('?').next() == Some("/ws") {
        let query_auth = route.split_once('?').is_some_and(|(_, q)| {
            q.split('&')
                .any(|p| p.strip_prefix("token=") == Some(token))
        });
        if !authed && !query_auth {
            response(&mut stream, 401, "Unauthorized", "text/plain");
            return;
        }
        if state.lock().expect("state").refuse_upgrade {
            response(&mut stream, 500, "Refused", "text/plain");
            return;
        }
        websocket(stream, state, stopped, token, instance);
        return;
    }
    let route = route.to_owned();
    let verb = verb.to_owned();
    let mut data = Vec::new();
    let header_end = loop {
        let mut chunk = [0u8; 4096];
        match stream.read(&mut chunk) {
            Ok(0) | Err(_) => return,
            Ok(n) => data.extend_from_slice(&chunk[..n]),
        }
        if let Some(pos) = data.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos + 4;
        }
        if data.len() > 65536 {
            return;
        }
    };
    let headers = String::from_utf8_lossy(&data[..header_end]);
    let length = headers
        .lines()
        .filter_map(|line| line.split_once(':'))
        .find(|(key, _)| key.eq_ignore_ascii_case("content-length"))
        .and_then(|(_, value)| value.trim().parse::<usize>().ok())
        .unwrap_or(0);
    if verb == "GET" && route == "/health" {
        if state.lock().expect("state").health_ok {
            response(
                &mut stream,
                200,
                &json!({"ok":true,"pid":pid,"instance_id":instance}).to_string(),
                "application/json",
            );
        } else {
            response(&mut stream, 500, "{}", "application/json");
        }
        return;
    }
    let Some(method) = route.strip_prefix("/rpc/") else {
        response(&mut stream, 404, "{}", "application/json");
        return;
    };
    if length > MAX_BODY {
        response(&mut stream, 413, "Request too large", "text/plain");
        return;
    }
    while data.len() < header_end + length {
        let mut chunk = [0u8; 4096];
        match stream.read(&mut chunk) {
            Ok(0) | Err(_) => return,
            Ok(n) => data.extend_from_slice(&chunk[..n]),
        }
    }
    let parsed = serde_json::from_slice::<Value>(&data[header_end..header_end + length]);
    let params = parsed.as_ref().cloned().unwrap_or(Value::Null);
    let (handler, owner) = {
        let mut state = state.lock().expect("state");
        state.calls.push(FakeCall {
            method: method.into(),
            params: params.clone(),
            authed,
        });
        let owner = params
            .get("sessionId")
            .and_then(Value::as_str)
            .and_then(|s| state.owners.get(s))
            .copied()
            .unwrap_or(false);
        (state.handlers.get(method).cloned(), owner)
    };
    let (status, body) = if !authed {
        (401, json!({"error":"Unauthorized"}))
    } else if parsed.is_err() {
        (400, json!({"error":"Invalid JSON"}))
    } else if method == "session-owner" {
        (200, json!({"owner":owner}))
    } else if let Some(handler) = handler {
        if ["recomp", "flush", "dream", "embed", "wrapup"].contains(&method)
            && params.get("sessionId").and_then(Value::as_str).is_none()
        {
            (500, json!({"error":"no session"}))
        } else {
            match handler(&params) {
                FakeReply::Ok(body) => (200, body),
                FakeReply::Error(error) => (500, json!({"error":error})),
                FakeReply::Raw { status, body } => (status, body),
            }
        }
    } else {
        let mut error = String::from("Unknown method: ");
        error.push_str(method);
        (404, json!({"error":error}))
    };
    response(&mut stream, status, &body.to_string(), "application/json");
}

fn websocket(stream: TcpStream, state: Arc<Mutex<State>>, stopped: Arc<AtomicBool>, token: &str, instance: &str) {
    let mut socket = match accept(stream) {
        Ok(socket) => socket,
        Err(_) => return,
    };
    let _ = socket
        .get_mut()
        .set_read_timeout(Some(Duration::from_millis(20)));
    let (tx, rx) = mpsc::channel::<String>();
    let id = {
        let mut state = state.lock().expect("state");
        let id = state.next_sink;
        state.next_sink += 1;
        id
    };
    let mut authenticated = false;
    let kick = state.lock().expect("state").kick;
    while !stopped.load(Ordering::Acquire) {
        if state.lock().expect("state").kick != kick {
            break;
        }
        while let Ok(text) = rx.try_recv() {
            if socket.send(Message::Text(text.into())).is_err() {
                break;
            }
        }
        match socket.read() {
            Ok(Message::Text(text)) => {
                let Ok(message) = serde_json::from_str::<Value>(&text) else {
                    continue;
                };
                match message.get("type").and_then(Value::as_str) {
                    Some("hello") => {
                        if message.get("token").and_then(Value::as_str) != Some(token) {
                            let _ = socket.send(Message::Text(
                                json!({"type":"error","error":"unauthorized"})
                                    .to_string()
                                    .into(),
                            ));
                            let _ = socket.close(Some(tungstenite::protocol::CloseFrame {
                                code: tungstenite::protocol::frame::coding::CloseCode::Library(4401),
                                reason: "unauthorized".into(),
                            }));
                            break;
                        }
                        if message.get("protocol").and_then(Value::as_u64) != Some(2) {
                            continue;
                        }
                        authenticated = true;
                        let session = message
                            .get("sessionId")
                            .and_then(Value::as_str)
                            .map(str::to_owned);
                        let mut state = state.lock().expect("state");
                        state.sinks.retain(|sink| sink.id != id);
                        if let Some(ref session) = session {
                            state.hellos.push(session.clone());
                        }
                        state.sinks.push(Sink {
                            id,
                            session: session.clone(),
                            tx: tx.clone(),
                        });
                        let mut ack = json!({"type":"hello-ack","protocol":2});
                        if state.hello_instance {
                            ack["instanceId"] = json!(instance);
                        }
                        if socket.send(Message::Text(ack.to_string().into())).is_err() {
                            break;
                        }
                        for item in &state.queue {
                            let tagged = item.get("sessionId").and_then(Value::as_str);
                            if tagged.is_none() || tagged == session.as_deref() {
                                if socket
                                    .send(Message::Text(
                                        json!({"type":"notification","notification":item})
                                            .to_string()
                                            .into(),
                                    ))
                                    .is_err()
                                {
                                    break;
                                }
                            }
                        }
                    }
                    Some("ack") if authenticated => {
                        if let Some(ids) = message.get("ids").and_then(Value::as_array) {
                            let ids: Vec<u64> = ids.iter().filter_map(Value::as_u64).collect();
                            let mut state = state.lock().expect("state");
                            state.acked.extend(ids.iter().copied());
                            state.queue.retain(|item| {
                                !item
                                    .get("id")
                                    .and_then(Value::as_u64)
                                    .is_some_and(|id| ids.contains(&id))
                            });
                        }
                    }
                    _ => {}
                }
            }
            Ok(Message::Close(_)) => break,
            Ok(_) => {}
            Err(tungstenite::Error::Io(err))
                if matches!(
                    err.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) => {}
            Err(_) => break,
        }
    }
    state
        .lock()
        .expect("state")
        .sinks
        .retain(|sink| sink.id != id);
    let _ = socket.get_mut().shutdown(Shutdown::Both);
}

#[cfg(test)]
mod tests {
    use super::*;
    use tungstenite::client::IntoClientRequest;

    fn fixture() -> (PathBuf, FakeService) {
        let mut name = String::from("magic-fake-");
        write!(
            &mut name,
            "{}-{}",
            std::process::id(),
            NEXT_INSTANCE.fetch_add(1, Ordering::Relaxed)
        )
        .expect("name");
        let path = std::env::temp_dir().join(name);
        let fake = FakeService::start(&path, "/isolated/project");
        (path, fake)
    }

    fn http(fake: &FakeService, request: &str) -> String {
        let mut stream = TcpStream::connect(("127.0.0.1", fake.port())).expect("connect");
        stream.write_all(request.as_bytes()).expect("request");
        let mut reply = String::new();
        stream.read_to_string(&mut reply).expect("reply");
        reply
    }

    #[test]
    fn http_health_auth_and_missing_method() {
        let (path, fake) = fixture();
        assert!(http(&fake, "GET /health HTTP/1.1\r\nHost: localhost\r\n\r\n").contains("\"instance_id\""));
        assert!(
            http(
                &fake,
                "POST /rpc/missing HTTP/1.1\r\nHost: localhost\r\nContent-Length: 2\r\n\r\n{}"
            )
            .starts_with("HTTP/1.1 401")
        );
        let mut request = String::new();
        write!(&mut request, "POST /rpc/missing HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer {}\r\nContent-Length: 2\r\n\r\n{{}}", fake.token()).expect("request");
        let response = http(&fake, &request);
        assert!(response.starts_with("HTTP/1.1 404"));
        assert!(response.contains("Unknown method: missing"));
        drop(fake);
        std::fs::remove_dir_all(path).expect("cleanup");
    }

    #[test]
    fn replay_live_ack_and_injection() {
        let (path, fake) = fixture();
        let first = fake.queue_notification(Some("native"), "backlog", json!({}));
        let mut url = String::from("ws://127.0.0.1:");
        write!(&mut url, "{}/ws", fake.port()).expect("url");
        let mut request = url.into_client_request().expect("request");
        let mut auth = String::from("Bearer ");
        auth.push_str(&fake.token());
        request
            .headers_mut()
            .insert("Authorization", auth.parse().expect("header"));
        let (mut socket, _) = tungstenite::connect(request).expect("websocket");
        socket
            .send(Message::Text(
                json!({"type":"hello","token":fake.token(),"sessionId":"native","protocol":2})
                    .to_string()
                    .into(),
            ))
            .expect("hello");
        let ack: Value =
            serde_json::from_str(socket.read().expect("hello ack").to_text().expect("text")).expect("json");
        assert_eq!(ack["type"], "hello-ack");
        let replay: Value =
            serde_json::from_str(socket.read().expect("replay").to_text().expect("text")).expect("json");
        assert_eq!(replay["notification"]["id"], first);
        let live = fake.push(Some("native"), "live", json!({}));
        let frame: Value = serde_json::from_str(socket.read().expect("live").to_text().expect("text")).expect("json");
        assert_eq!(frame["notification"]["id"], live);
        fake.inject_raw("native", "raw");
        assert_eq!(socket.read().expect("raw").to_text().expect("text"), "raw");
        let misrouted = fake.push_misrouted("native", Some("other"), "edge", json!({}));
        let frame: Value =
            serde_json::from_str(socket.read().expect("misroute").to_text().expect("text")).expect("json");
        assert_eq!(frame["notification"]["id"], misrouted);
        assert_eq!(frame["notification"]["sessionId"], "other");
        socket
            .send(Message::Text(
                json!({"type":"ack","ids":[first,live]}).to_string().into(),
            ))
            .expect("ack");
        socket
            .send(Message::Text(
                json!({"type":"hello","token":fake.token(),"sessionId":"native","protocol":2})
                    .to_string()
                    .into(),
            ))
            .expect("second hello");
        let ack: Value =
            serde_json::from_str(socket.read().expect("second ack").to_text().expect("text")).expect("json");
        assert_eq!(ack["type"], "hello-ack");
        assert_eq!(fake.acked(), vec![first, live]);
        assert!(
            fake.state
                .lock()
                .expect("state")
                .queue
                .iter()
                .all(|v| v["id"] != first && v["id"] != live)
        );
        drop(socket);
        drop(fake);
        std::fs::remove_dir_all(path).expect("cleanup");
    }
}

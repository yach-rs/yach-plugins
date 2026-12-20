//! Blocking service RPC; all network calls must run on worker threads.
use crate::discovery::{ServerRecord, agent};
use serde_json::{Value, json};
use std::time::Duration;

#[derive(Debug)]
pub enum RpcOutcome {
    Ok(Value),
    Error { message: String, not_found: bool },
    Unauthorized,
    Unavailable(String),
    Invalid(String),
}
impl RpcOutcome {
    pub fn is_handler_answer(&self) -> bool {
        matches!(self, Self::Ok(_) | Self::Error { not_found: false, .. })
    }
}

/// Makes one blocking authenticated request; call only from a worker thread.
pub fn call(record: &ServerRecord, method: &str, params: &Value, timeout: Duration) -> RpcOutcome {
    // Do not allow a method name to alter the request URL or authority.
    if method.is_empty()
        || !method
            .bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
    {
        return RpcOutcome::Unavailable("Invalid method".into());
    }
    let url = ["http://127.0.0.1:", &record.port.to_string(), "/rpc/", method].concat();
    let authorization = ["Bearer ", &record.token].concat();
    let Ok(mut response) = agent(timeout)
        .post(&url)
        .header("Authorization", &authorization)
        .send_json(params)
    else {
        return RpcOutcome::Unavailable("Service request failed".into());
    };
    let status = response.status().as_u16();
    if status == 401 || status == 403 {
        return RpcOutcome::Unauthorized;
    }
    if status == 404 {
        return RpcOutcome::Error {
            message: ["Method not found: ", method].concat(),
            not_found: true,
        };
    }
    let Ok(text) = response.body_mut().read_to_string() else {
        return RpcOutcome::Unavailable("Service response read failed".into());
    };
    let Ok(body) = serde_json::from_str::<Value>(&text) else {
        return if status == 200 || status == 500 {
            RpcOutcome::Invalid("Invalid service response".into())
        } else {
            RpcOutcome::Unavailable("Unexpected service response".into())
        };
    };
    if status == 200 && method == "sidebar-snapshot" {
        return RpcOutcome::Ok(body);
    }
    if status == 500 || body.get("error").and_then(Value::as_str).is_some() {
        return RpcOutcome::Error {
            message: body
                .get("error")
                .and_then(Value::as_str)
                .unwrap_or("Service handler failed")
                .replace(&record.token, "[REDACTED]"),
            not_found: false,
        };
    }
    if status == 200 {
        RpcOutcome::Ok(body)
    } else {
        RpcOutcome::Unavailable("Unexpected service response".into())
    }
}

#[derive(Debug)]
pub enum OwnerAnswer {
    Owner(bool),
    Unauthorized,
    Unavailable(String),
    Incompatible(String),
}

/// Makes a blocking read-only ownership query; call only from a worker thread.
pub fn owner_query(record: &ServerRecord, native: &str, timeout: Duration) -> OwnerAnswer {
    match call(record, "session-owner", &json!({"sessionId": native}), timeout) {
        RpcOutcome::Ok(body) => match body.get("owner").and_then(Value::as_bool) {
            Some(owner) => OwnerAnswer::Owner(owner),
            None => OwnerAnswer::Incompatible("Invalid ownership response".into()),
        },
        RpcOutcome::Unauthorized => OwnerAnswer::Unauthorized,
        RpcOutcome::Invalid(message) => OwnerAnswer::Incompatible(message),
        RpcOutcome::Unavailable(message) => OwnerAnswer::Unavailable(message),
        RpcOutcome::Error { message, .. } => OwnerAnswer::Incompatible(message),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::{Read, Write},
        net::TcpListener,
        path::PathBuf,
        thread,
    };

    fn answer(status: u16, body: &'static str, method: &str) -> RpcOutcome {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut buf = [0; 4096];
            let _ = stream.read(&mut buf);
            let reply = [
                "HTTP/1.1 ",
                &status.to_string(),
                " Test\r\nContent-Length: ",
                &body.len().to_string(),
                "\r\nConnection: close\r\nLocation: http://127.0.0.1:1/\r\n\r\n",
                body,
            ]
            .concat();
            stream.write_all(reply.as_bytes()).unwrap();
        });
        let record = ServerRecord {
            instance: "instance".into(),
            pid: 1,
            port,
            token: "private".into(),
            started_at: None,
            kind: None,
            port_file: PathBuf::new(),
        };
        let result = call(&record, method, &json!({}), Duration::from_secs(2));
        server.join().unwrap();
        result
    }

    #[test]
    fn classifies_unwrapped_responses() {
        assert!(matches!(
            answer(200, r#"{"owner":true}"#, "session-owner"),
            RpcOutcome::Ok(_)
        ));
        assert!(matches!(
            answer(200, r#"{"usage":1}"#, "sidebar-snapshot"),
            RpcOutcome::Ok(_)
        ));
        assert!(matches!(
            answer(200, r#"{"error":"paused"}"#, "sidebar-snapshot"),
            RpcOutcome::Ok(_)
        ));
        assert!(matches!(
            answer(200, r#"{"error":"no session"}"#, "flush"),
            RpcOutcome::Error { not_found: false, .. }
        ));
        assert!(matches!(
            answer(500, "{}", "flush"),
            RpcOutcome::Error { not_found: false, .. }
        ));
        assert!(matches!(
            answer(404, "{}", "flush"),
            RpcOutcome::Error { not_found: true, .. }
        ));
        assert!(matches!(answer(401, "{}", "flush"), RpcOutcome::Unauthorized));
        assert!(matches!(answer(200, "not json", "flush"), RpcOutcome::Invalid(_)));
        assert!(matches!(answer(500, "not json", "flush"), RpcOutcome::Invalid(_)));
        assert!(matches!(answer(302, "{}", "flush"), RpcOutcome::Unavailable(_)));
    }

    #[test]
    fn truncated_response_is_unavailable() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut buf = [0; 4096];
            let _ = stream.read(&mut buf);
            stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\nConnection: close\r\n\r\n{}")
                .unwrap();
        });
        let record = ServerRecord {
            instance: "instance".into(),
            pid: 1,
            port,
            token: "private".into(),
            started_at: None,
            kind: None,
            port_file: PathBuf::new(),
        };
        let result = call(&record, "flush", &json!({}), Duration::from_secs(2));
        server.join().unwrap();
        assert!(matches!(result, RpcOutcome::Unavailable(_)));
    }
}

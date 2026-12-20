//! Discovery of Magic Context endpoints. Blocking operations belong on worker threads.

use serde::Deserialize;
use std::{
    fmt, fs,
    path::{Path, PathBuf},
    time::Duration,
};

#[derive(Default)]
pub struct Env {
    pub override_dir: Option<PathBuf>,
    pub xdg_data_home: Option<PathBuf>,
    pub home: Option<PathBuf>,
}

/// Resolves explicit MAGIC_CONTEXT_STORAGE_DIR, XDG_DATA_HOME, then home.
pub fn storage_dir(env: &Env) -> Option<PathBuf> {
    fn trimmed(path: &Path) -> Option<PathBuf> {
        let value = path.to_str()?.trim();
        (!value.is_empty()).then(|| PathBuf::from(value))
    }
    if let Some(path) = env.override_dir.as_deref().and_then(trimmed) {
        // Upstream rejects a relative override rather than silently choosing another store.
        return path.is_absolute().then_some(path);
    }
    if let Some(path) = env.xdg_data_home.as_deref().and_then(trimmed) {
        return Some(path.join("cortexkit/magic-context"));
    }
    env.home
        .as_ref()
        .map(|path| path.join(".local/share/cortexkit/magic-context"))
}

#[derive(Clone)]
pub struct ServerRecord {
    pub instance: String,
    pub pid: u32,
    pub port: u16,
    pub token: String,
    pub started_at: Option<u64>,
    pub kind: Option<String>,
    pub port_file: PathBuf,
}

impl fmt::Debug for ServerRecord {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ServerRecord")
            .field("instance", &self.instance)
            .field("pid", &self.pid)
            .field("port", &self.port)
            .field("token", &"[REDACTED]")
            .field("started_at", &self.started_at)
            .field("kind", &self.kind)
            .field("port_file", &self.port_file)
            .finish()
    }
}

#[cfg(test)]
impl ServerRecord {
    fn id(&self) -> (String, u32, u16) {
        (self.instance.clone(), self.pid, self.port)
    }
}

#[derive(Deserialize)]
struct PortFile {
    instance_id: Option<String>,
    pid: u32,
    port: u16,
    token: String,
    started_at: Option<u64>,
    kind: Option<String>,
}

/// Scans discovery files; filesystem access must run on a worker thread.
pub fn list_records(storage: &Path) -> Vec<ServerRecord> {
    let mut records = Vec::new();
    let Ok(projects) = fs::read_dir(storage.join("rpc")) else {
        return records;
    };
    for project in projects.flatten() {
        let Ok(files) = fs::read_dir(project.path()) else {
            continue;
        };
        for file in files.flatten() {
            let name = file.file_name();
            let name = name.to_string_lossy();
            if !name.starts_with("port-") || !name.ends_with(".json") {
                continue;
            }
            let path = file.path();
            let Some(parsed) = fs::read(&path)
                .ok()
                .and_then(|data| serde_json::from_slice::<PortFile>(&data).ok())
            else {
                continue;
            };
            if parsed.pid == 0 || parsed.port == 0 || parsed.token.is_empty() {
                continue;
            }
            records.push(ServerRecord {
                instance: parsed.instance_id.unwrap_or_default(),
                pid: parsed.pid,
                port: parsed.port,
                token: parsed.token,
                started_at: parsed.started_at,
                kind: parsed.kind,
                port_file: path,
            });
        }
    }
    records
}

pub(crate) fn agent(timeout: Duration) -> ureq::Agent {
    ureq::Agent::config_builder()
        .proxy(None)
        .max_redirects(0)
        .http_status_as_error(false)
        .timeout_global(Some(timeout))
        .build()
        .into()
}

/// Blocking network health check; call only from a worker thread.
pub fn health(record: &ServerRecord, timeout: Duration) -> bool {
    let url = ["http://127.0.0.1:", &record.port.to_string(), "/health"].concat();
    let Ok(mut response) = agent(timeout).get(&url).call() else {
        return false;
    };
    if response.status().as_u16() != 200 {
        return false;
    }
    let Ok(body) = response.body_mut().read_json::<serde_json::Value>() else {
        return false;
    };
    if body.get("pid").and_then(serde_json::Value::as_u64) != Some(u64::from(record.pid)) {
        return false;
    }
    record.instance.is_empty()
        || body.get("instance_id").and_then(serde_json::Value::as_str) == Some(record.instance.as_str())
}

/// Blocking discovery and health checks; call only from a worker thread.
pub fn live_servers(storage: &Path, timeout: Duration) -> Vec<ServerRecord> {
    list_records(storage)
        .into_iter()
        .filter(|record| health(record, timeout))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::{Read, Write},
        net::TcpListener,
        sync::atomic::{AtomicU64, Ordering},
        thread,
    };

    static NEXT: AtomicU64 = AtomicU64::new(0);
    struct Temp(PathBuf);
    impl Temp {
        fn new() -> Self {
            let name = [
                "mc-discovery-",
                &std::process::id().to_string(),
                "-",
                &NEXT.fetch_add(1, Ordering::Relaxed).to_string(),
            ]
            .concat();
            let path = std::env::temp_dir().join(name);
            fs::create_dir(&path).unwrap();
            Self(path)
        }
    }
    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn storage_precedence_and_invalid_override() {
        let mut env = Env {
            override_dir: Some(" /override ".into()),
            xdg_data_home: Some("/xdg".into()),
            home: Some("/home".into()),
        };
        assert_eq!(storage_dir(&env), Some("/override".into()));
        env.override_dir = Some("relative".into());
        assert_eq!(storage_dir(&env), None);
        env.override_dir = None;
        assert_eq!(storage_dir(&env), Some("/xdg/cortexkit/magic-context".into()));
        env.xdg_data_home = None;
        assert_eq!(
            storage_dir(&env),
            Some("/home/.local/share/cortexkit/magic-context".into())
        );
        env.home = None;
        assert_eq!(storage_dir(&env), None);
    }

    #[test]
    fn scans_only_valid_records() {
        let temp = Temp::new();
        assert!(list_records(&temp.0).is_empty());
        let project = temp.0.join("rpc/project");
        fs::create_dir_all(&project).unwrap();
        fs::write(project.join("port-bad.json"), b"{").unwrap();
        fs::write(project.join("legacy.json"), b"{}").unwrap();
        fs::write(
            project.join("port-good.json"),
            br#"{"port":1234,"pid":42,"token":"private","instance_id":"abc"}"#,
        )
        .unwrap();
        let records = list_records(&temp.0);
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].id(), ("abc".into(), 42, 1234));
        assert!(
            !format_args!("{:?}", records[0])
                .to_string()
                .contains("private")
        );
    }

    #[test]
    fn health_requires_matching_identity() {
        for (body, expected) in [
            (r#"{"pid":42,"instance_id":"abc"}"#, true),
            (r#"{"pid":43,"instance_id":"abc"}"#, false),
            (r#"{"pid":42,"instance_id":"other"}"#, false),
            (r#"{"pid":42}"#, false),
            (r#"{"pid":42,"instance_id":42}"#, false),
        ] {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let port = listener.local_addr().unwrap().port();
            let server = thread::spawn(move || {
                let (mut stream, _) = listener.accept().unwrap();
                let mut buf = [0; 1024];
                let _ = stream.read(&mut buf);
                let reply = [
                    "HTTP/1.1 200 OK\r\nContent-Length: ",
                    &body.len().to_string(),
                    "\r\nConnection: close\r\n\r\n",
                    body,
                ]
                .concat();
                stream.write_all(reply.as_bytes()).unwrap();
            });
            let record = ServerRecord {
                instance: "abc".into(),
                pid: 42,
                port,
                token: "private".into(),
                started_at: None,
                kind: None,
                port_file: PathBuf::new(),
            };
            assert_eq!(health(&record, Duration::from_secs(2)), expected);
            server.join().unwrap();
        }
    }
}

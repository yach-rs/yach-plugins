//! Local translation of the ticket plan's Plugin wire interface.

use serde::{Deserialize, Serialize};
use serde_json::json;
use std::fmt;

pub const PROTOCOL_VERSION: u32 = 1;
pub const MAX_LINE: usize = 256 * 1024;

#[derive(Debug, PartialEq, Eq, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum Incoming {
    Initialize {
        protocol: u32,
    },
    AttachSession {
        session: String,
        harness: String,
    },
    DetachSession {
        session: String,
    },
    InvokeCommand {
        session: String,
        command: String,
        request: u64,
    },
    InvokeAction {
        session: String,
        action: String,
        path: Vec<String>,
        request: u64,
    },
}

#[derive(Debug, PartialEq, Eq)]
pub enum WireError {
    Oversized,
    Invalid,
}

impl fmt::Display for WireError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Oversized => f.write_str("protocol line exceeds the limit"),
            Self::Invalid => f.write_str("invalid protocol line"),
        }
    }
}

impl std::error::Error for WireError {}

pub fn parse_line(line: &str) -> Result<Incoming, WireError> {
    if line.len() > MAX_LINE {
        return Err(WireError::Oversized);
    }
    serde_json::from_str(line).map_err(|_| WireError::Invalid)
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum Node {
    Section {
        title: String,
        collapsible: bool,
        collapsed: bool,
        children: Vec<Node>,
    },
    Text {
        text: String,
        tone: Tone,
    },
    Row {
        label: String,
        detail: Option<String>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Tone {
    Muted,
    Error,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Command {
    pub id: String,
    pub label: String,
    pub slash: String,
    pub choice: Option<Layer>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Layer {
    pub title: String,
    pub options: Vec<Opt>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Opt {
    pub id: String,
    pub label: String,
    pub detail: Option<String>,
    pub marked: bool,
    pub next: Option<Layer>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Claim {
    pub command: String,
    pub harness_command: String,
}

fn line(value: serde_json::Value) -> String {
    let mut output = value.to_string();
    output.push('\n');
    output
}

pub fn ready(id: &str, name: &str, harnesses: &[String]) -> String {
    line(json!({"type": "ready", "protocol": PROTOCOL_VERSION, "id": id, "name": name, "harnesses": harnesses}))
}

pub fn space(session: &str, nodes: &[Node]) -> String {
    line(json!({"type": "space", "session": session, "nodes": nodes}))
}

pub fn commands(session: &str, commands: &[Command]) -> String {
    line(json!({"type": "commands", "session": session, "commands": commands}))
}

pub fn claims(session: &str, claims: &[Claim]) -> String {
    line(json!({"type": "claims", "session": session, "claims": claims}))
}

pub fn result(request: u64, ok: bool, message: Option<&str>, forward: Option<&str>) -> String {
    line(
        json!({"type": "result", "request": request, "ok": ok, "message": message,
        "forward": forward.map(|command| json!({"harnessCommand": command}))}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    #[test]
    fn parses_host_messages_and_rejects_bad_lines() {
        let cases = [
            (
                r#"{"type":"initialize","protocol":1,"host":"yach"}"#,
                Incoming::Initialize { protocol: 1 },
            ),
            (
                r#"{"type":"attachSession","session":"s","harness":"h"}"#,
                Incoming::AttachSession {
                    session: "s".into(),
                    harness: "h".into(),
                },
            ),
            (
                r#"{"type":"detachSession","session":"s"}"#,
                Incoming::DetachSession { session: "s".into() },
            ),
            (
                r#"{"type":"invokeCommand","session":"s","command":"c","origin":"menu","request":2}"#,
                Incoming::InvokeCommand {
                    session: "s".into(),
                    command: "c".into(),
                    request: 2,
                },
            ),
            (
                r#"{"type":"invokeAction","session":"s","action":"a","path":["x"],"request":3}"#,
                Incoming::InvokeAction {
                    session: "s".into(),
                    action: "a".into(),
                    path: vec!["x".into()],
                    request: 3,
                },
            ),
        ];
        for (input, expected) in cases {
            assert_eq!(parse_line(input), Ok(expected));
        }
        assert_eq!(parse_line(&" ".repeat(MAX_LINE + 1)), Err(WireError::Oversized));
        assert_eq!(parse_line("{"), Err(WireError::Invalid));
        assert_eq!(parse_line(r#"{"type":"notify"}"#), Err(WireError::Invalid));
    }

    fn decode(output: String) -> Value {
        assert!(output.ends_with('\n'));
        assert_eq!(output.matches('\n').count(), 1);
        serde_json::from_str(&output).unwrap()
    }

    #[test]
    fn builders_emit_host_keys() {
        let ready = decode(ready("id", "name", &["h".into()]));
        assert_eq!(
            ready,
            json!({"type":"ready","protocol":1,"id":"id","name":"name","harnesses":["h"]})
        );
        let nodes = [Node::Section {
            title: "T".into(),
            collapsible: true,
            collapsed: false,
            children: vec![
                Node::Text {
                    text: "x".into(),
                    tone: Tone::Muted,
                },
                Node::Row {
                    label: "l".into(),
                    detail: None,
                },
            ],
        }];
        let space = decode(space("s", &nodes));
        assert_eq!(space["type"], "space");
        assert_eq!(space["nodes"][0]["children"][0]["tone"], "muted");
        let command = Command {
            id: "c".into(),
            label: "C".into(),
            slash: "/c".into(),
            choice: Some(Layer {
                title: "T".into(),
                options: vec![Opt {
                    id: "o".into(),
                    label: "O".into(),
                    detail: None,
                    marked: true,
                    next: None,
                }],
            }),
        };
        let commands = decode(commands("s", &[command]));
        assert_eq!(commands["type"], "commands");
        assert_eq!(commands["commands"][0]["choice"]["options"][0]["marked"], true);
        let claims = decode(claims(
            "s",
            &[Claim {
                command: "c".into(),
                harness_command: "/c".into(),
            }],
        ));
        assert_eq!(claims["type"], "claims");
        assert_eq!(claims["claims"][0]["harnessCommand"], "/c");
        let result = decode(result(3, true, None, Some("/c")));
        assert_eq!(
            result,
            json!({"type":"result","request":3,"ok":true,"message":null,"forward":{"harnessCommand":"/c"}})
        );
        assert!(decode(super::result(4, false, Some("error"), None))["forward"].is_null());
    }
}

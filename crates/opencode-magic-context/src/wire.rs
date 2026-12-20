//! Yach's newline-delimited plugin protocol.
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::fmt;

pub const PROTOCOL_VERSION: u32 = 1;
pub const MAX_LINE: usize = 256 * 1024;

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum Incoming {
    Initialize {
        protocol: u32,
    },
    AttachSession {
        session: String,
        harness: String,
        #[serde(default, rename = "acpSessionId")]
        acp_session_id: Option<String>,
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

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WireError {
    Oversized,
    Invalid,
}
impl fmt::Display for WireError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Oversized => "protocol line exceeds the limit",
            Self::Invalid => "invalid protocol line",
        })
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
#[serde(rename_all = "camelCase")]
pub enum Tone {
    Normal,
    Muted,
    Error,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Color {
    Cyan,
    Violet,
    Yellow,
    Blue,
    Orange,
    Magenta,
    Red,
    Sky,
    Text,
    Muted,
    Green,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "type", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum Node {
    Section {
        title: String,
        collapsible: bool,
        collapsed: bool,
        children: Vec<Node>,
        #[serde(skip_serializing_if = "Option::is_none")]
        color: Option<Color>,
        #[serde(skip_serializing_if = "Option::is_none")]
        icon_color: Option<Color>,
    },
    Text {
        text: String,
        tone: Tone,
        #[serde(skip_serializing_if = "Option::is_none")]
        color: Option<Color>,
    },
    Row {
        label: String,
        detail: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        color: Option<Color>,
        #[serde(skip_serializing_if = "Option::is_none")]
        detail_color: Option<Color>,
    },
    #[cfg(test)]
    Action {
        id: String,
        label: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        color: Option<Color>,
    },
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

fn line(value: &Value) -> String {
    let mut output = value.to_string();
    output.push('\n');
    output
}

// Binary-search a UTF-8 prefix against the serialized size, including escaping.
fn shorten(value: &mut Value, field: &str) {
    let Some(original) = value.get(field).and_then(Value::as_str).map(str::to_owned) else {
        return;
    };
    if line(value).len() <= MAX_LINE {
        return;
    }
    let boundaries: Vec<usize> = original
        .char_indices()
        .map(|(i, _)| i)
        .chain(std::iter::once(original.len()))
        .collect();
    let (mut low, mut high) = (0, boundaries.len() - 1);
    while low < high {
        let mid = (low + high).div_ceil(2);
        let mut text = original[..boundaries[mid]].to_string();
        text.push('…');
        value[field] = json!(text);
        if line(value).len() <= MAX_LINE {
            low = mid;
        } else {
            high = mid - 1;
        }
    }
    let mut text = original[..boundaries[low]].to_string();
    text.push('…');
    value[field] = json!(text);
}

// Input identifiers are bounded by the host's own incoming line, but a combined
// outgoing message can still exceed the limit. Preserve JSON even in that case.
fn finish(mut value: Value, fields: &[&str]) -> String {
    for field in fields {
        shorten(&mut value, field);
    }
    line(&value)
}
fn collection(mut value: Value, key: &str, fallback_fields: &[&str]) -> String {
    while line(&value).len() > MAX_LINE {
        let Some(items) = value[key].as_array_mut() else {
            break;
        };
        if items.pop().is_none() {
            break;
        }
    }
    finish(value, fallback_fields)
}
pub fn ready(id: &str, name: &str, harnesses: &[String]) -> String {
    collection(
        json!({"type":"ready","protocol":PROTOCOL_VERSION,"id":id,"name":name,"harnesses":harnesses}),
        "harnesses",
        &["name", "id"],
    )
}
pub fn space(session: &str, nodes: &[Node]) -> String {
    collection(
        json!({"type":"space","session":session,"nodes":nodes}),
        "nodes",
        &["session"],
    )
}
pub fn commands(session: &str, commands: &[Command]) -> String {
    collection(
        json!({"type":"commands","session":session,"commands":commands}),
        "commands",
        &["session"],
    )
}
pub fn claims(session: &str, claims: &[Claim]) -> String {
    collection(
        json!({"type":"claims","session":session,"claims":claims}),
        "claims",
        &["session"],
    )
}
pub fn notify(session: Option<&str>, title: &str, body: &str) -> String {
    finish(
        json!({"type":"notify","session":session,"title":title,"body":body}),
        &["body", "title", "session"],
    )
}
pub fn result(request: u64, ok: bool, message: Option<&str>, forward: Option<&str>) -> String {
    let mut value = json!({"type":"result","request":request,"ok":ok,"message":message,"forward":forward.map(|s| json!({"harnessCommand":s}))});
    shorten(&mut value, "message");
    // Forwarded command identifiers also originate in bounded input, but can
    // leave insufficient room for the result envelope.
    if line(&value).len() > MAX_LINE {
        value["forward"] = Value::Null;
    }
    line(&value)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn decode(output: String) -> Value {
        assert!(output.len() <= MAX_LINE && output.ends_with('\n'));
        assert_eq!(output.matches('\n').count(), 1);
        serde_json::from_str(&output).unwrap()
    }
    #[test]
    fn parses_messages() {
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
                    acp_session_id: None,
                },
            ),
            (
                r#"{"type":"attachSession","session":"s","harness":"h","acpSessionId":"native","extra":1}"#,
                Incoming::AttachSession {
                    session: "s".into(),
                    harness: "h".into(),
                    acp_session_id: Some("native".into()),
                },
            ),
            (
                r#"{"type":"detachSession","session":"s"}"#,
                Incoming::DetachSession { session: "s".into() },
            ),
            (
                r#"{"type":"invokeCommand","session":"s","command":"c","origin":"slash","request":2}"#,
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
        assert_eq!(parse_line("{"), Err(WireError::Invalid));
        assert_eq!(parse_line(&" ".repeat(MAX_LINE + 1)), Err(WireError::Oversized));
    }
    #[test]
    fn builders_emit_only_protocol_fields() {
        assert_eq!(
            decode(ready("id", "name", &["h".into()])),
            json!({"type":"ready","protocol":1,"id":"id","name":"name","harnesses":["h"]})
        );
        let nodes = [Node::Section {
            title: "T".into(),
            collapsible: true,
            collapsed: false,
            color: None,
            icon_color: Some(Color::Cyan),
            children: vec![
                Node::Text {
                    text: "x".into(),
                    tone: Tone::Normal,
                    color: None,
                },
                Node::Row {
                    label: "L".into(),
                    detail: None,
                    color: None,
                    detail_color: Some(Color::Red),
                },
                Node::Action {
                    id: "a".into(),
                    label: "A".into(),
                    color: None,
                },
            ],
        }];
        assert_eq!(
            decode(space("s", &nodes)),
            json!({"type":"space","session":"s","nodes":[{"type":"section","title":"T","collapsible":true,"collapsed":false,"iconColor":"cyan","children":[{"type":"text","text":"x","tone":"normal"},{"type":"row","label":"L","detail":null,"detailColor":"red"},{"type":"action","id":"a","label":"A"}]}]})
        );
        let cmd = Command {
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
        assert_eq!(
            decode(commands("s", &[cmd])),
            json!({"type":"commands","session":"s","commands":[{"id":"c","label":"C","slash":"/c","choice":{"title":"T","options":[{"id":"o","label":"O","detail":null,"marked":true,"next":null}]}}]})
        );
        assert_eq!(
            decode(claims(
                "s",
                &[Claim {
                    command: "c".into(),
                    harness_command: "c".into()
                }]
            )),
            json!({"type":"claims","session":"s","claims":[{"command":"c","harnessCommand":"c"}]})
        );
        assert_eq!(
            decode(notify(None, "T", "B")),
            json!({"type":"notify","session":null,"title":"T","body":"B"})
        );
        assert_eq!(decode(notify(Some("s"), "T", "B"))["session"], "s");
        assert_eq!(
            decode(result(3, true, None, Some("c"))),
            json!({"type":"result","request":3,"ok":true,"message":null,"forward":{"harnessCommand":"c"}})
        );
    }
    #[test]
    fn truncates_large_text_and_collections() {
        let huge = "😀\"".repeat(MAX_LINE);
        assert!(
            decode(notify(Some("s"), "T", &huge))["body"]
                .as_str()
                .unwrap()
                .ends_with('…')
        );
        assert!(
            decode(result(7, false, Some(&huge), None))["message"]
                .as_str()
                .unwrap()
                .ends_with('…')
        );
        let node = Node::Text {
            text: huge,
            tone: Tone::Muted,
            color: None,
        };
        assert_eq!(decode(space("s", &[node]))["nodes"], json!([]));
    }
}

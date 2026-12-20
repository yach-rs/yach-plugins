//! Change-aware publication and picker holds, per host session.
use crate::wire::{self, Claim, Command, Node};
use std::{
    collections::HashMap,
    io::{self, Write},
    time::{Duration, Instant},
};

pub const HOLD_WINDOW: Duration = Duration::from_secs(60);

#[derive(Clone)]
struct Contribution {
    space: Vec<Node>,
    commands: Vec<Command>,
    claims: Vec<Claim>,
}
#[derive(Default)]
struct Session {
    space: Option<Vec<Node>>,
    commands: Option<Vec<Command>>,
    claims: Option<Vec<Claim>>,
    hold: Option<Instant>,
    pending: Option<Contribution>,
}
#[derive(Default)]
pub struct Publisher {
    sessions: HashMap<String, Session>,
}

impl Publisher {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn publish(
        &mut self,
        session: &str,
        space: Vec<Node>,
        commands: Vec<Command>,
        claims: Vec<Claim>,
        now: Instant,
        out: &mut dyn Write,
    ) -> io::Result<()> {
        let state = self.sessions.entry(session.to_owned()).or_default();
        let contribution = Contribution {
            space,
            commands,
            claims,
        };
        if let Some(start) = state.hold {
            state.pending = Some(contribution);
            if now.saturating_duration_since(start) < HOLD_WINDOW {
                return Ok(());
            }
            state.hold = None;
            return Self::flush_pending(session, state, out);
        }
        Self::send(session, state, contribution, out)
    }

    pub fn begin_hold(&mut self, session: &str, now: Instant) {
        self.sessions.entry(session.to_owned()).or_default().hold = Some(now);
    }

    pub fn end_hold(&mut self, session: &str, out: &mut dyn Write) -> io::Result<()> {
        if let Some(state) = self.sessions.get_mut(session) {
            state.hold = None;
            Self::flush_pending(session, state, out)?;
        }
        Ok(())
    }

    pub fn expire(&mut self, now: Instant, out: &mut dyn Write) -> io::Result<()> {
        for (session, state) in &mut self.sessions {
            if state
                .hold
                .is_some_and(|start| now.saturating_duration_since(start) >= HOLD_WINDOW)
            {
                state.hold = None;
                Self::flush_pending(session, state, out)?;
            }
        }
        Ok(())
    }

    pub fn forget(&mut self, session: &str) {
        self.sessions.remove(session);
    }

    fn flush_pending(session: &str, state: &mut Session, out: &mut dyn Write) -> io::Result<()> {
        if let Some(pending) = state.pending.take() {
            Self::send(session, state, pending, out)?;
        }
        Ok(())
    }

    fn send(session: &str, state: &mut Session, contribution: Contribution, out: &mut dyn Write) -> io::Result<()> {
        let mut changed = false;
        if state.space.as_ref() != Some(&contribution.space) {
            out.write_all(wire::space(session, &contribution.space).as_bytes())?;
            state.space = Some(contribution.space);
            changed = true;
        }
        if state.commands.as_ref() != Some(&contribution.commands) {
            out.write_all(wire::commands(session, &contribution.commands).as_bytes())?;
            state.commands = Some(contribution.commands);
            changed = true;
        }
        if state.claims.as_ref() != Some(&contribution.claims) {
            out.write_all(wire::claims(session, &contribution.claims).as_bytes())?;
            state.claims = Some(contribution.claims);
            changed = true;
        }
        if changed {
            out.flush()?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wire::Tone;
    fn node(text: &str) -> Node {
        Node::Text {
            text: text.into(),
            tone: Tone::Normal,
            color: None,
        }
    }
    fn kinds(out: &[u8]) -> Vec<String> {
        std::str::from_utf8(out)
            .unwrap()
            .lines()
            .map(|line| {
                serde_json::from_str::<serde_json::Value>(line).unwrap()["type"]
                    .as_str()
                    .unwrap()
                    .to_owned()
            })
            .collect()
    }
    #[test]
    fn publishes_only_changed_kinds_and_forget_resets() {
        let mut publisher = Publisher::new();
        let mut out = Vec::new();
        let now = Instant::now();
        publisher
            .publish("s", vec![node("a")], vec![], vec![], now, &mut out)
            .unwrap();
        assert_eq!(kinds(&out), ["space", "commands", "claims"]);
        out.clear();
        publisher
            .publish("s", vec![node("a")], vec![], vec![], now, &mut out)
            .unwrap();
        assert!(out.is_empty());
        publisher
            .publish("s", vec![node("b")], vec![], vec![], now, &mut out)
            .unwrap();
        assert_eq!(kinds(&out), ["space"]);
        out.clear();
        let command = Command {
            id: "c".into(),
            label: "C".into(),
            slash: "/c".into(),
            choice: None,
        };
        publisher
            .publish("s", vec![node("b")], vec![command.clone()], vec![], now, &mut out)
            .unwrap();
        assert_eq!(kinds(&out), ["commands"]);
        out.clear();
        let claim = Claim {
            command: "c".into(),
            harness_command: "c".into(),
        };
        publisher
            .publish("s", vec![node("b")], vec![command], vec![claim], now, &mut out)
            .unwrap();
        assert_eq!(kinds(&out), ["claims"]);
        publisher.forget("s");
        out.clear();
        publisher
            .publish("s", vec![node("b")], vec![], vec![], now, &mut out)
            .unwrap();
        assert_eq!(kinds(&out), ["space", "commands", "claims"]);
    }
    #[test]
    fn hold_flushes_latest_and_expiry_is_session_specific() {
        let mut publisher = Publisher::new();
        let mut out = Vec::new();
        let now = Instant::now();
        publisher.begin_hold("s", now);
        publisher
            .publish("s", vec![node("old")], vec![], vec![], now, &mut out)
            .unwrap();
        publisher
            .publish("s", vec![node("new")], vec![], vec![], now, &mut out)
            .unwrap();
        assert!(out.is_empty());
        publisher.end_hold("s", &mut out).unwrap();
        assert_eq!(kinds(&out), ["space", "commands", "claims"]);
        assert!(std::str::from_utf8(&out).unwrap().contains("new"));
        out.clear();
        publisher.begin_hold("s", now);
        publisher.begin_hold("other", now + Duration::from_secs(1));
        publisher
            .publish("s", vec![node("expired")], vec![], vec![], now, &mut out)
            .unwrap();
        publisher
            .publish("other", vec![], vec![], vec![], now, &mut out)
            .unwrap();
        publisher.expire(now + HOLD_WINDOW, &mut out).unwrap();
        assert_eq!(kinds(&out), ["space"]);
        out.clear();
        publisher
            .expire(now + HOLD_WINDOW + Duration::from_secs(1), &mut out)
            .unwrap();
        assert_eq!(kinds(&out), ["space", "commands", "claims"]);
    }
}

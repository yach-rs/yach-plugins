//! Binding tickets, picker lifetimes, and in-flight request ownership.
use std::{
    collections::HashMap,
    time::{Duration, Instant},
};

use crate::events::ServerId;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Ticket {
    pub native: String,
    pub generation: u64,
    pub endpoint: ServerId,
}

#[derive(Default)]
pub struct Generations {
    sessions: HashMap<String, u64>,
}

impl Generations {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn bump(&mut self, session: &str) -> u64 {
        let generation = self.sessions.entry(session.to_owned()).or_default();
        *generation = generation
            .checked_add(1)
            .expect("binding generation exhausted");
        *generation
    }

    pub fn current(&self, session: &str) -> u64 {
        self.sessions.get(session).copied().unwrap_or_default()
    }

    pub fn ticket(&self, session: &str, native: &str, endpoint: &ServerId) -> Ticket {
        Ticket {
            native: native.to_owned(),
            generation: self.current(session),
            endpoint: endpoint.clone(),
        }
    }

    pub fn valid(&self, session: &str, ticket: &Ticket, native: Option<&str>, endpoint: Option<&ServerId>) -> bool {
        self.current(session) == ticket.generation
            && native == Some(ticket.native.as_str())
            && endpoint == Some(&ticket.endpoint)
    }
}

struct Picker {
    command: String,
    ticket: Ticket,
    started: Instant,
}

#[derive(Default)]
pub struct Pickers {
    sessions: HashMap<String, Picker>,
}

impl Pickers {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn begin_picker(&mut self, session: &str, command: &str, ticket: Ticket, now: Instant) {
        self.sessions.insert(
            session.to_owned(),
            Picker {
                command: command.to_owned(),
                ticket,
                started: now,
            },
        );
    }

    pub fn take_picker(
        &mut self,
        session: &str,
        command: &str,
        now: Instant,
        current: &Generations,
        native: Option<&str>,
        endpoint: Option<&ServerId>,
    ) -> Option<Ticket> {
        let picker = self.sessions.remove(session)?;
        let age = now.checked_duration_since(picker.started)?;
        (picker.command == command
            && age < Duration::from_secs(60)
            && current.valid(session, &picker.ticket, native, endpoint))
        .then_some(picker.ticket)
    }

    pub fn drop_session(&mut self, session: &str) {
        self.sessions.remove(session);
    }
}

pub struct Pending<T> {
    requests: HashMap<u64, (String, Ticket, T)>,
}

impl<T> Default for Pending<T> {
    fn default() -> Self {
        Self {
            requests: HashMap::new(),
        }
    }
}

impl<T> Pending<T> {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register(&mut self, request: u64, session: &str, ticket: Ticket, tag: T) {
        // Reusing an outstanding host request would make its first result unanswerable.
        assert!(!self.requests.contains_key(&request), "duplicate pending request");
        self.requests
            .insert(request, (session.to_owned(), ticket, tag));
    }

    pub fn take(&mut self, request: u64) -> Option<(String, Ticket, T)> {
        self.requests.remove(&request)
    }

    pub fn drain_session(&mut self, session: &str) -> Vec<(u64, T)> {
        let ids: Vec<_> = self
            .requests
            .iter()
            .filter_map(|(&id, (owner, _, _))| (owner == session).then_some(id))
            .collect();
        ids.into_iter()
            .filter_map(|id| self.requests.remove(&id).map(|(_, _, tag)| (id, tag)))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn server(port: u16) -> ServerId {
        ServerId {
            instance: "instance".into(),
            pid: 1,
            port,
        }
    }

    #[test]
    fn tickets_check_generation_native_and_endpoint() {
        let mut generations = Generations::new();
        let endpoint = server(1);
        let ticket = generations.ticket("chat", "native", &endpoint);
        assert!(generations.valid("chat", &ticket, Some("native"), Some(&endpoint)));
        assert!(!generations.valid("chat", &ticket, Some("other"), Some(&endpoint)));
        assert!(!generations.valid("chat", &ticket, Some("native"), Some(&server(2))));
        assert!(!generations.valid("chat", &ticket, None, None));
        generations.bump("chat");
        assert!(!generations.valid("chat", &ticket, Some("native"), Some(&endpoint)));
        let ticket = generations.ticket("chat", "native", &endpoint);
        generations.bump("chat");
        assert!(!generations.valid("chat", &ticket, Some("native"), Some(&endpoint)));
    }

    #[test]
    fn detach_drains_once_and_late_reply_is_dropped() {
        let generations = Generations::new();
        let ticket = generations.ticket("chat", "native", &server(1));
        let mut pending = Pending::new();
        pending.register(1, "chat", ticket.clone(), "first");
        pending.register(2, "chat", ticket.clone(), "second");
        pending.register(3, "other", ticket, "other");
        let mut drained = pending.drain_session("chat");
        drained.sort_unstable();
        assert_eq!(drained, [(1, "first"), (2, "second")]);
        assert!(pending.drain_session("chat").is_empty());
        assert!(pending.take(1).is_none());
        assert!(pending.take(2).is_none());
        assert_eq!(pending.take(3).map(|(_, _, tag)| tag), Some("other"));
        assert!(pending.take(3).is_none());
    }

    #[test]
    fn picker_rejects_stale_replaced_detached_and_expired_choices() {
        let mut generations = Generations::new();
        let endpoint = server(1);
        let now = Instant::now();
        let mut pickers = Pickers::new();
        let ticket = generations.ticket("chat", "native", &endpoint);
        pickers.begin_picker("chat", "recomp", ticket.clone(), now);
        generations.bump("chat");
        assert!(
            pickers
                .take_picker("chat", "recomp", now, &generations, Some("native"), Some(&endpoint))
                .is_none()
        );
        let ticket = generations.ticket("chat", "native", &endpoint);
        pickers.begin_picker("chat", "recomp", ticket.clone(), now);
        assert!(
            pickers
                .take_picker("chat", "recomp", now, &generations, Some("native"), Some(&server(2)))
                .is_none()
        );
        pickers.begin_picker("chat", "recomp", ticket.clone(), now);
        assert!(
            pickers
                .take_picker("chat", "recomp", now, &generations, Some("other"), Some(&endpoint))
                .is_none()
        );
        pickers.begin_picker("chat", "recomp", ticket.clone(), now);
        pickers.begin_picker("chat", "embed", ticket.clone(), now);
        assert!(
            pickers
                .take_picker("chat", "recomp", now, &generations, Some("native"), Some(&endpoint))
                .is_none()
        );
        pickers.begin_picker("chat", "recomp", ticket.clone(), now);
        pickers.drop_session("chat");
        assert!(
            pickers
                .take_picker("chat", "recomp", now, &generations, Some("native"), Some(&endpoint))
                .is_none()
        );
        pickers.begin_picker("chat", "recomp", ticket.clone(), now);
        assert!(
            pickers
                .take_picker(
                    "chat",
                    "recomp",
                    now + Duration::from_secs(60),
                    &generations,
                    Some("native"),
                    Some(&endpoint)
                )
                .is_none()
        );
        pickers.begin_picker("chat", "recomp", ticket.clone(), now);
        assert_eq!(
            pickers.take_picker("chat", "recomp", now, &generations, Some("native"), Some(&endpoint)),
            Some(ticket)
        );
    }
}

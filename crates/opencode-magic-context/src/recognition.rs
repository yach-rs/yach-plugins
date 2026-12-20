//! Recognition for one native session; callers filter replay and session IDs.
use std::collections::{HashMap, HashSet};

use crate::events::ServerId;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Evidence {
    HandshakeFailed(ServerId),
    Handshaken(ServerId),
    Incompatible(ServerId),
    Unambiguous(ServerId),
    Fresh { server: ServerId, recomp_dialog: bool },
    WorkStarted(ServerId),
    WorkFinished(ServerId),
    ServerLost(ServerId),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decision {
    NoChange,
    Recognised(ServerId),
    Dropped,
    Lost,
}

#[derive(Default)]
pub struct Recognizer {
    handshaken: HashSet<ServerId>,
    incompatible: HashSet<ServerId>,
    work: HashMap<ServerId, usize>,
    owner: Option<ServerId>,
    conflict: HashSet<ServerId>,
}

impl Recognizer {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn owner(&self) -> Option<&ServerId> {
        self.owner.as_ref()
    }
    pub fn is_conflicted(&self) -> bool {
        !self.conflict.is_empty()
    }
    pub fn is_incompatible(&self, server: &ServerId) -> bool {
        self.incompatible.contains(server)
    }
    pub fn is_handshaken(&self, server: &ServerId) -> bool {
        self.handshaken.contains(server)
    }

    pub fn observe(&mut self, evidence: Evidence) -> Decision {
        match evidence {
            Evidence::Handshaken(server) => {
                self.incompatible.remove(&server);
                self.handshaken.insert(server);
            }
            Evidence::Incompatible(server) => {
                self.handshaken.remove(&server);
                self.incompatible.insert(server.clone());
                if self.owner.as_ref() == Some(&server) {
                    self.owner = None;
                    return Decision::Lost;
                }
            }
            Evidence::HandshakeFailed(server) => {
                self.handshaken.remove(&server);
                if self.owner.as_ref() == Some(&server) {
                    self.owner = None;
                    return Decision::Lost;
                }
            }
            Evidence::ServerLost(server) => {
                self.handshaken.remove(&server);
                self.incompatible.remove(&server);
                self.work.remove(&server);
                self.conflict.remove(&server);
                if self.owner.as_ref() == Some(&server) {
                    self.owner = None;
                    return Decision::Lost;
                }
            }
            Evidence::WorkStarted(server) => {
                *self.work.entry(server).or_default() += 1;
            }
            Evidence::WorkFinished(server) => {
                if let Some(count) = self.work.get_mut(&server) {
                    *count -= 1;
                    if *count == 0 {
                        self.work.remove(&server);
                    }
                }
            }
            Evidence::Unambiguous(server) => {
                if self.owner.is_none()
                    && !self.is_conflicted()
                    && self.handshaken.contains(&server)
                    && !self.incompatible.contains(&server)
                {
                    self.owner = Some(server.clone());
                    return Decision::Recognised(server);
                }
            }
            Evidence::Fresh {
                server,
                recomp_dialog: _,
            } => {
                if !self.handshaken.contains(&server)
                    || self.incompatible.contains(&server)
                    || self.work.contains_key(&server)
                {
                    return Decision::NoChange;
                }
                if self.is_conflicted() {
                    self.conflict.insert(server);
                } else if let Some(owner) = self.owner.as_ref() {
                    if owner != &server {
                        self.conflict.insert(owner.clone());
                        self.conflict.insert(server);
                        self.owner = None;
                        return Decision::Dropped;
                    }
                } else {
                    self.owner = Some(server.clone());
                    return Decision::Recognised(server);
                }
            }
        }
        Decision::NoChange
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn server(pid: u32) -> ServerId {
        ServerId {
            instance: pid.to_string(),
            pid,
            port: 1,
        }
    }
    fn fresh(server: &ServerId) -> Evidence {
        Evidence::Fresh {
            server: server.clone(),
            recomp_dialog: false,
        }
    }

    #[test]
    fn fresh_requires_compatible_handshake() {
        let mut r = Recognizer::new();
        let s = server(1);
        assert_eq!(r.observe(fresh(&s)), Decision::NoChange);
        r.observe(Evidence::Handshaken(s.clone()));
        // Replay is filtered by the caller, so no evidence is delivered.
        assert_eq!(r.owner(), None);
        assert_eq!(r.observe(fresh(&s)), Decision::Recognised(s.clone()));
        assert_eq!(r.owner(), Some(&s));
        assert_eq!(r.observe(Evidence::Incompatible(s.clone())), Decision::Lost);
        assert!(r.is_incompatible(&s));
        assert_eq!(r.observe(fresh(&s)), Decision::NoChange);
    }

    #[test]
    fn successful_handshake_clears_incompatibility() {
        let mut r = Recognizer::new();
        let s = server(1);
        r.observe(Evidence::Incompatible(s.clone()));
        assert!(r.is_incompatible(&s));
        r.observe(Evidence::Handshaken(s.clone()));
        assert!(!r.is_incompatible(&s));
        assert_eq!(r.owner(), None);
        assert_eq!(r.observe(fresh(&s)), Decision::Recognised(s.clone()));
        assert_eq!(r.owner(), Some(&s));
    }

    #[test]
    fn conflict_requires_all_participants_lost() {
        let mut r = Recognizer::new();
        let (a, b, c) = (server(1), server(2), server(3));
        for s in [&a, &b, &c] {
            r.observe(Evidence::Handshaken(s.clone()));
        }
        r.observe(fresh(&a));
        assert_eq!(r.observe(fresh(&b)), Decision::Dropped);
        assert!(r.is_conflicted());
        assert_eq!(r.observe(fresh(&c)), Decision::NoChange);
        r.observe(Evidence::HandshakeFailed(b.clone()));
        r.observe(Evidence::ServerLost(a));
        r.observe(Evidence::ServerLost(b));
        assert!(r.is_conflicted());
        r.observe(Evidence::ServerLost(c));
        assert!(!r.is_conflicted());
    }

    #[test]
    fn in_flight_work_is_not_independent() {
        let mut r = Recognizer::new();
        let (a, b) = (server(1), server(2));
        r.observe(Evidence::Handshaken(a.clone()));
        r.observe(Evidence::Handshaken(b.clone()));
        r.observe(Evidence::WorkStarted(b.clone()));
        r.observe(Evidence::WorkStarted(b.clone()));
        r.observe(fresh(&a));
        assert_eq!(r.observe(fresh(&b)), Decision::NoChange);
        r.observe(Evidence::WorkFinished(b.clone()));
        assert_eq!(r.observe(fresh(&b)), Decision::NoChange);
        r.observe(Evidence::WorkFinished(b.clone()));
        assert_eq!(r.observe(fresh(&b)), Decision::Dropped);
    }

    #[test]
    fn lost_owner_can_be_recognised_again() {
        let mut r = Recognizer::new();
        let s = server(1);
        r.observe(Evidence::Handshaken(s.clone()));
        r.observe(Evidence::Fresh {
            server: s.clone(),
            recomp_dialog: true,
        });
        assert_eq!(r.observe(Evidence::HandshakeFailed(s.clone())), Decision::Lost);
        assert!(!r.is_conflicted());
        assert_eq!(r.observe(fresh(&s)), Decision::NoChange);
        r.observe(Evidence::Handshaken(s.clone()));
        assert_eq!(r.observe(fresh(&s)), Decision::Recognised(s.clone()));
        assert_eq!(r.observe(Evidence::ServerLost(s)), Decision::Lost);
        assert_eq!(r.owner(), None);
    }

    #[test]
    fn unambiguous_candidate_recognises_and_still_drops_on_conflicting_fresh() {
        let mut r = Recognizer::new();
        let (a, b) = (server(1), server(2));
        assert_eq!(r.observe(Evidence::Unambiguous(a.clone())), Decision::NoChange);
        r.observe(Evidence::Handshaken(a.clone()));
        r.observe(Evidence::Handshaken(b.clone()));
        assert_eq!(
            r.observe(Evidence::Unambiguous(a.clone())),
            Decision::Recognised(a.clone())
        );
        assert_eq!(r.observe(Evidence::Unambiguous(b.clone())), Decision::NoChange);
        assert_eq!(r.observe(fresh(&b)), Decision::Dropped);
        assert!(r.is_conflicted());
        assert_eq!(r.owner(), None);
    }
}

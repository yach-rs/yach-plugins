//! Session bindings, recognition, and non-blocking service coordination.
use crate::{
    discovery::{self, ServerRecord},
    dispatch::{Generations, Pending, Pickers, Ticket},
    events::{self, Completion, Event, EventTx, Flow, Handler, JobMeta, JobResult, ServerId, ServiceEvent, StreamId},
    notify_map::{self, NotificationKind},
    publish::Publisher,
    recognition::{Decision, Evidence, Recognizer},
    rpc::{self, OwnerAnswer, RpcOutcome},
    sink::{self, SinkHandle},
    snapshot,
    view::{Capabilities, ChatState, ChatView, CommandPlan, Presenter, ReplyKind},
    wire::{self, Incoming},
};
use serde_json::json;
use std::{
    collections::HashMap,
    io::{self, Write},
    path::PathBuf,
    time::{Duration, Instant},
};

#[derive(Clone, Copy)]
pub struct Timeouts {
    pub health: Duration,
    pub owner: Duration,
    pub rpc: Duration,
    pub probe: Duration,
}
impl Default for Timeouts {
    fn default() -> Self {
        Self {
            health: Duration::from_secs(1),
            owner: Duration::from_secs(3),
            rpc: Duration::from_secs(5),
            probe: Duration::from_secs(3),
        }
    }
}
#[cfg(test)]
impl Timeouts {
    pub(crate) fn for_tests() -> Self {
        Self {
            health: Duration::from_millis(100),
            owner: Duration::from_millis(200),
            rpc: Duration::from_millis(300),
            probe: Duration::from_millis(200),
        }
    }
}

#[derive(Clone, Copy)]
enum CandidateProbe {
    InFlight,
    Done { hygiene: bool },
}

struct Listener {
    epoch: u64,
    handle: SinkHandle,
    token: String,
}
struct Native {
    recognizer: Recognizer,
    listeners: HashMap<ServerId, Listener>,
    state: ChatState,
    snapshot: Option<snapshot::Snapshot>,
    error: Option<snapshot::SnapshotError>,
    capabilities: Capabilities,
    probes: Vec<(&'static str, RpcOutcome)>,
    probe_remaining: usize,
    probe_epoch: u64,
    cycle: u64,
    pending_owners: usize,
    candidates: Vec<ServerId>,
    candidate_snapshots: HashMap<ServerId, CandidateProbe>,
    owner_failure: Option<(bool, String)>,
}
impl Native {
    fn new() -> Self {
        Self {
            recognizer: Recognizer::new(),
            listeners: HashMap::new(),
            state: ChatState::Waiting,
            snapshot: None,
            error: None,
            capabilities: Capabilities::default(),
            probes: Vec::new(),
            probe_remaining: 0,
            probe_epoch: 0,
            cycle: 0,
            pending_owners: 0,
            candidates: Vec::new(),
            candidate_snapshots: HashMap::new(),
            owner_failure: None,
        }
    }
}
enum Job {
    Discovery(u64),
    Owner {
        native: String,
        cycle: u64,
        record: ServerRecord,
    },
    Snapshot {
        session: String,
        ticket: Ticket,
    },
    CandidateSnapshot {
        native: String,
        cycle: u64,
        endpoint: ServerId,
    },
    Probe {
        native: String,
        endpoint: ServerId,
        method: &'static str,
        epoch: u64,
    },
    Call {
        request: u64,
        native: String,
        endpoint: ServerId,
        epoch: u64,
    },
}
pub struct Hub<P: Presenter> {
    presenter: P,
    storage: Option<PathBuf>,
    tx: EventTx,
    timeouts: Timeouts,
    clock: Box<dyn Fn() -> Instant + Send>,
    chats: HashMap<String, Option<String>>,
    natives: HashMap<String, Native>,
    servers: HashMap<ServerId, ServerRecord>,
    generations: Generations,
    pending: Pending<ReplyKind>,
    pickers: Pickers,
    publisher: Publisher,
    jobs: HashMap<u64, Job>,
    active_requests: HashMap<u64, u64>,
    capability_cache: HashMap<ServerId, Capabilities>,
    snapshots: HashMap<String, (u64, bool)>,
    next_job: u64,
    epoch: u64,
    discovery_cycle: u64,
    last_applied_discovery: u64,
}
impl<P: Presenter> Hub<P> {
    pub fn new(presenter: P, storage: Option<PathBuf>, tx: EventTx, timeouts: Timeouts) -> Self {
        Self {
            presenter,
            storage,
            tx,
            timeouts,
            clock: Box::new(Instant::now),
            chats: HashMap::new(),
            natives: HashMap::new(),
            servers: HashMap::new(),
            generations: Generations::new(),
            pending: Pending::new(),
            pickers: Pickers::new(),
            publisher: Publisher::new(),
            jobs: HashMap::new(),
            active_requests: HashMap::new(),
            capability_cache: HashMap::new(),
            snapshots: HashMap::new(),
            next_job: 0,
            epoch: 0,
            discovery_cycle: 0,
            last_applied_discovery: 0,
        }
    }
    #[cfg(test)]
    pub(crate) fn with_clock(mut self, clock: Box<dyn Fn() -> Instant + Send>) -> Self {
        self.clock = clock;
        self
    }
    fn job(&mut self, purpose: Job, work: impl FnOnce() -> JobResult + Send + 'static) -> u64 {
        self.next_job += 1;
        let job = self.next_job;
        self.jobs.insert(job, purpose);
        events::spawn_job(self.tx.clone(), JobMeta { job }, work);
        job
    }
    fn view(&self, chat: &str) -> Option<ChatView> {
        let native = self.chats.get(chat)?.clone();
        let state = native.as_ref().and_then(|id| self.natives.get(id));
        Some(ChatView {
            session: chat.to_owned(),
            native: native.clone(),
            state: state.map_or(ChatState::Waiting, |s| s.state.clone()),
            snapshot: state.and_then(|s| s.snapshot.clone()),
            snapshot_error: state.and_then(|s| s.error.clone()),
            capabilities: state.map_or(Capabilities::default(), |s| s.capabilities),
            generation: self.generations.current(chat),
        })
    }
    fn publish(&mut self, chat: &str, out: &mut dyn Write) -> io::Result<()> {
        if let Some(view) = self.view(chat) {
            self.publisher.publish(
                chat,
                self.presenter.space(&view),
                self.presenter.commands(&view),
                self.presenter.claims(&view),
                (self.clock)(),
                out,
            )?;
        }
        Ok(())
    }
    fn chats_for(&self, native: &str) -> Vec<String> {
        self.chats
            .iter()
            .filter_map(|(chat, id)| (id.as_deref() == Some(native)).then_some(chat.clone()))
            .collect()
    }
    fn publish_native(&mut self, native: &str, out: &mut dyn Write) -> io::Result<()> {
        for chat in self.chats_for(native) {
            self.publish(&chat, out)?;
        }
        Ok(())
    }
    fn result(out: &mut dyn Write, request: u64, ok: bool, message: Option<&str>) -> io::Result<()> {
        out.write_all(wire::result(request, ok, message, None).as_bytes())?;
        out.flush()
    }
    fn invalidate(&mut self, chat: &str, lost: &str, out: &mut dyn Write) -> io::Result<()> {
        self.generations.bump(chat);
        self.pickers.drop_session(chat);
        self.publisher.forget(chat);
        let message = ["Session lost: ", lost].concat();
        for (request, _) in self.pending.drain_session(chat) {
            self.active_requests.remove(&request);
            Self::result(out, request, false, Some(&message))?;
        }
        Ok(())
    }
    fn remove_chat(&mut self, chat: &str, out: &mut dyn Write) -> io::Result<()> {
        if let Some(native) = self.chats.remove(chat) {
            self.invalidate(chat, native.as_deref().unwrap_or(chat), out)?;
            if let Some(native) = native
                && self.chats_for(&native).is_empty()
                && let Some(state) = self.natives.remove(&native)
            {
                for listener in state.listeners.into_values() {
                    listener.handle.close();
                }
            }
        }
        Ok(())
    }
    fn ticket(&self, chat: &str) -> Option<Ticket> {
        let view = self.view(chat)?;
        let ChatState::Live { endpoint } = view.state else {
            return None;
        };
        Some(
            self.generations
                .ticket(chat, view.native.as_deref()?, &endpoint),
        )
    }
    fn valid(&self, chat: &str, ticket: &Ticket) -> bool {
        let Some(view) = self.view(chat) else { return false };
        let endpoint = match &view.state {
            ChatState::Live { endpoint } => Some(endpoint),
            _ => None,
        };
        self.generations
            .valid(chat, ticket, view.native.as_deref(), endpoint)
    }
    fn discover(&mut self) {
        self.discovery_cycle += 1;
        let cycle = self.discovery_cycle;
        let storage = self.storage.clone();
        let timeout = self.timeouts.health;
        self.job(Job::Discovery(cycle), move || {
            JobResult::Discovery(
                storage
                    .as_deref()
                    .map_or_else(Vec::new, |path| discovery::live_servers(path, timeout)),
            )
        });
    }
    fn snapshot(&mut self, chat: &str) {
        let Some(ticket) = self.ticket(chat) else { return };
        let Some(record) = self.servers.get(&ticket.endpoint).cloned() else {
            return;
        };
        if !self.valid(chat, &ticket) {
            return;
        }
        let native = ticket.native.clone();
        if let Some((_, follow_up)) = self.snapshots.get_mut(&native) {
            *follow_up = true;
            return;
        }
        let timeout = self.timeouts.rpc;
        let query_native = native.clone();
        let job = self.job(
            Job::Snapshot {
                session: chat.to_owned(),
                ticket,
            },
            move || {
                JobResult::Rpc(rpc::call(
                    &record,
                    "sidebar-snapshot",
                    &json!({"sessionId":query_native}),
                    timeout,
                ))
            },
        );
        self.snapshots.insert(native, (job, false));
    }
    fn begin_probes(&mut self, native: &str, endpoint: &ServerId) {
        if let Some(capabilities) = self.capability_cache.get(endpoint).copied() {
            let Some(state) = self.natives.get_mut(native) else {
                return;
            };
            state.capabilities = capabilities;
            return;
        }
        let Some(record) = self.servers.get(endpoint).cloned() else {
            return;
        };
        let methods = self.presenter.probe_methods();
        self.epoch += 1;
        let epoch = self.epoch;
        if let Some(state) = self.natives.get_mut(native) {
            state.probes.clear();
            state.probe_remaining = methods.len();
            state.probe_epoch = epoch;
        }
        for method in methods {
            let record = record.clone();
            let timeout = self.timeouts.probe;
            let native = native.to_owned();
            let endpoint = endpoint.clone();
            self.job(
                Job::Probe {
                    native,
                    endpoint,
                    method,
                    epoch,
                },
                move || JobResult::Rpc(rpc::call(&record, method, &json!({}), timeout)),
            );
        }
    }
    fn decision(&mut self, native: &str, decision: Decision, out: &mut dyn Write) -> io::Result<()> {
        match decision {
            Decision::Recognised(endpoint) => {
                if let Some(state) = self.natives.get_mut(native) {
                    state.state = ChatState::Live {
                        endpoint: endpoint.clone(),
                    };
                    state.capabilities = Capabilities::default();
                }
                self.begin_probes(native, &endpoint);
                if let Some(chat) = self.chats_for(native).first().cloned() {
                    self.snapshot(&chat);
                }
            }
            Decision::Dropped | Decision::Lost => {
                let chats = self.chats_for(native);
                for chat in &chats {
                    self.invalidate(chat, native, out)?;
                }
                if let Some(state) = self.natives.get_mut(native) {
                    state.state = if decision == Decision::Lost {
                        ChatState::Stopped
                    } else {
                        ChatState::Waiting
                    };
                    state.capabilities = Capabilities::default();
                    state.snapshot = None;
                    state.error = None;
                    state.candidate_snapshots.clear();
                }
            }
            Decision::NoChange => return Ok(()),
        }
        self.publish_native(native, out)
    }
    fn observe(&mut self, native: &str, evidence: Evidence, out: &mut dyn Write) -> io::Result<()> {
        if let Some(state) = self.natives.get_mut(native) {
            let decision = state.recognizer.observe(evidence);
            self.decision(native, decision, out)?;
        }
        Ok(())
    }
    fn owner_jobs(&mut self, native: &str) {
        let records: Vec<_> = self.servers.values().cloned().collect();
        self.epoch += 1;
        let cycle = self.epoch;
        let Some(state) = self.natives.get_mut(native) else {
            return;
        };
        state.cycle = cycle;
        state.pending_owners = records.len();
        state.candidates.clear();
        state.candidate_snapshots.clear();
        state.owner_failure = None;
        if records.is_empty()
            && state.recognizer.owner().is_none()
            && self.discovery_cycle == self.last_applied_discovery
        {
            state.state = ChatState::ServiceMissing;
        }
        for record in records {
            let query_record = record.clone();
            let id = native.to_owned();
            let timeout = self.timeouts.owner;
            self.job(
                Job::Owner {
                    native: id.clone(),
                    cycle,
                    record,
                },
                move || JobResult::Owner(rpc::owner_query(&query_record, &id, timeout)),
            );
        }
    }
    fn completion(&mut self, completion: Completion, out: &mut dyn Write) -> io::Result<()> {
        let Some(job) = self.jobs.remove(&completion.meta.job) else {
            return Ok(());
        };
        match (job, completion.result) {
            (Job::Discovery(cycle), JobResult::Discovery(records)) if cycle > self.last_applied_discovery => {
                self.last_applied_discovery = cycle;
                self.servers = records
                    .into_iter()
                    .map(|record| (server_id(&record), record))
                    .collect();
                let natives: Vec<_> = self.natives.keys().cloned().collect();
                for native in natives {
                    let gone: Vec<_> = self.natives[&native]
                        .listeners
                        .iter()
                        .filter_map(|(id, l)| {
                            (!self.servers.get(id).is_some_and(|r| r.token == l.token)).then_some(id.clone())
                        })
                        .collect();
                    for id in gone {
                        if let Some(l) = self
                            .natives
                            .get_mut(&native)
                            .and_then(|s| s.listeners.remove(&id))
                        {
                            l.handle.close();
                        }
                        self.observe(&native, Evidence::ServerLost(id), out)?;
                    }
                    self.owner_jobs(&native);
                    self.publish_native(&native, out)?;
                }
            }
            (Job::Owner { native, cycle, record }, JobResult::Owner(answer)) => {
                let id = server_id(&record);
                let Some(state) = self.natives.get_mut(&native) else {
                    return Ok(());
                };
                if state.cycle != cycle {
                    return Ok(());
                }
                state.pending_owners -= 1;
                let mut lost = false;
                match answer {
                    OwnerAnswer::Owner(true) => {
                        state.candidates.push(id.clone());
                        if !state.listeners.contains_key(&id) {
                            self.epoch += 1;
                            let handle = sink::spawn_sink(&record, &native, self.epoch, self.tx.clone());
                            state.listeners.insert(
                                id.clone(),
                                Listener {
                                    epoch: self.epoch,
                                    handle,
                                    token: record.token,
                                },
                            );
                        }
                    }
                    OwnerAnswer::Owner(false) => {
                        if let Some(listener) = state.listeners.remove(&id) {
                            listener.handle.close();
                            lost = true;
                        }
                    }
                    OwnerAnswer::Unavailable(message) => {
                        state.owner_failure = Some((false, message));
                    }
                    OwnerAnswer::Unauthorized => {
                        state.owner_failure = Some((false, "Service access denied".into()));
                    }
                    OwnerAnswer::Incompatible(message) => {
                        if state.owner_failure.is_none() {
                            state.owner_failure = Some((true, message));
                        }
                        if let Some(listener) = state.listeners.remove(&id) {
                            listener.handle.close();
                            lost = true;
                        }
                    }
                }
                if lost {
                    self.observe(&native, Evidence::ServerLost(id), out)?;
                }
                if let Some(state) = self.natives.get_mut(&native)
                    && state.pending_owners == 0
                    && state.recognizer.owner().is_none()
                    && !state.recognizer.is_conflicted()
                {
                    state.state = if state
                        .candidates
                        .iter()
                        .any(|id| !state.recognizer.is_incompatible(id))
                    {
                        ChatState::Waiting
                    } else if let Some((incompatible, message)) = &state.owner_failure {
                        ChatState::Unavailable {
                            message: message.clone(),
                            incompatible: *incompatible,
                        }
                    } else if !state.candidates.is_empty() {
                        ChatState::Unavailable {
                            message: "Incompatible Magic Context service".into(),
                            incompatible: true,
                        }
                    } else {
                        ChatState::ServiceMissing
                    };
                }
                self.reconcile_candidates(&native, out)?;
                self.publish_native(&native, out)?;
            }
            (
                Job::CandidateSnapshot {
                    native,
                    cycle,
                    endpoint,
                },
                JobResult::Rpc(reply),
            ) => {
                let Some(state) = self.natives.get_mut(&native) else {
                    return Ok(());
                };
                if state.cycle != cycle
                    || state.recognizer.owner().is_some()
                    || state.recognizer.is_conflicted()
                    || !state.recognizer.is_handshaken(&endpoint)
                    || state.recognizer.is_incompatible(&endpoint)
                {
                    return Ok(());
                }
                let mut hygiene = false;
                match reply {
                    RpcOutcome::Ok(body) => match snapshot::parse(&body) {
                        Ok(snap) => {
                            hygiene = snap.tail_hygiene.is_some();
                            if state
                                .snapshot
                                .as_ref()
                                .is_none_or(|held| held.tail_hygiene.is_none() || hygiene)
                            {
                                state.snapshot = Some(snap);
                            }
                            state.error = None;
                        }
                        Err(error) => {
                            if state.snapshot.is_none() {
                                state.error = Some(error);
                            }
                        }
                    },
                    RpcOutcome::Error { message, .. } | RpcOutcome::Unavailable(message) => {
                        if state.snapshot.is_none() {
                            state.error = Some(snapshot::SnapshotError::ServiceError(message));
                        }
                    }
                    RpcOutcome::Invalid(message) => {
                        if state.snapshot.is_none() {
                            state.error = Some(snapshot::SnapshotError::Incompatible(message));
                        }
                    }
                    RpcOutcome::Unauthorized => {
                        if state.snapshot.is_none() {
                            state.error = Some(snapshot::SnapshotError::ServiceError("Service access denied".into()));
                        }
                    }
                }
                state
                    .candidate_snapshots
                    .insert(endpoint, CandidateProbe::Done { hygiene });
                self.reconcile_candidates(&native, out)?;
                self.publish_native(&native, out)?;
            }
            (Job::Snapshot { session, ticket }, JobResult::Rpc(reply)) => {
                let Some((job, follow_up)) = self.snapshots.get(&ticket.native).copied() else {
                    return Ok(());
                };
                if job != completion.meta.job {
                    return Ok(());
                }
                self.snapshots.remove(&ticket.native);
                if self.valid(&session, &ticket)
                    && let Some(state) = self.natives.get_mut(&ticket.native)
                {
                    match reply {
                        RpcOutcome::Ok(body) => match snapshot::parse(&body) {
                            Ok(snapshot) => {
                                state.snapshot = Some(snapshot);
                                state.error = None;
                            }
                            Err(error) => state.error = Some(error),
                        },
                        RpcOutcome::Error { message, .. } => {
                            state.error = Some(snapshot::SnapshotError::ServiceError(message))
                        }
                        RpcOutcome::Unavailable(message) => {
                            if state.snapshot.is_none() {
                                state.error = Some(snapshot::SnapshotError::ServiceError(message));
                            }
                        }
                        RpcOutcome::Invalid(message) => {
                            state.error = Some(snapshot::SnapshotError::Incompatible(message))
                        }
                        RpcOutcome::Unauthorized => {
                            state.error = Some(snapshot::SnapshotError::ServiceError("Service access denied".into()))
                        }
                    }
                }
                self.publish_native(&ticket.native, out)?;
                if follow_up && let Some(chat) = self.chats_for(&ticket.native).first().cloned() {
                    self.snapshot(&chat);
                }
            }
            (
                Job::Probe {
                    native,
                    endpoint,
                    method,
                    epoch,
                },
                JobResult::Rpc(reply),
            ) => {
                let mut clean_capabilities = None;
                if let Some(state) = self.natives.get_mut(&native)
                    && state.probe_epoch == epoch
                    && state.recognizer.owner() == Some(&endpoint)
                    && state.probe_remaining > 0
                {
                    state.probes.push((method, reply));
                    state.probe_remaining -= 1;
                    if state.probe_remaining == 0 {
                        state.capabilities = self.presenter.capabilities_from(&state.probes);
                        if state
                            .probes
                            .iter()
                            .all(|(_, reply)| matches!(reply, RpcOutcome::Ok(_) | RpcOutcome::Error { .. }))
                        {
                            clean_capabilities = Some(state.capabilities);
                        }
                    }
                }
                if let Some(capabilities) = clean_capabilities {
                    self.capability_cache.insert(endpoint.clone(), capabilities);
                    let affected: Vec<_> = self
                        .natives
                        .iter_mut()
                        .filter_map(|(id, state)| {
                            if matches!(&state.state, ChatState::Live { endpoint: live } if live == &endpoint) {
                                state.capabilities = capabilities;
                                Some(id.clone())
                            } else {
                                None
                            }
                        })
                        .collect();
                    for id in affected {
                        self.publish_native(&id, out)?;
                    }
                }
                self.publish_native(&native, out)?;
            }
            (
                Job::Call {
                    request,
                    native,
                    endpoint,
                    epoch,
                },
                JobResult::Rpc(reply),
            ) => {
                if self.current_stream(&StreamId {
                    native: native.clone(),
                    server: endpoint.clone(),
                    epoch,
                }) {
                    self.observe(&native, Evidence::WorkFinished(endpoint), out)?;
                }
                if self.active_requests.get(&request) != Some(&completion.meta.job) {
                    return Ok(());
                }
                self.active_requests.remove(&request);
                if let Some((chat, ticket, kind)) = self.pending.take(request) {
                    if self.valid(&chat, &ticket) {
                        let outcome = self.presenter.map_reply(kind, &reply);
                        Self::result(out, request, outcome.ok, outcome.message.as_deref())?;
                        if let Some((title, body)) = outcome.notify {
                            out.write_all(wire::notify(Some(&chat), &title, &body).as_bytes())?;
                            out.flush()?;
                        }
                    } else {
                        Self::result(out, request, false, Some("Session or owner changed"))?;
                    }
                }
            }
            _ => {}
        }
        Ok(())
    }
    fn service(&mut self, event: ServiceEvent, out: &mut dyn Write) -> io::Result<()> {
        let stream = match &event {
            ServiceEvent::Handshaken { stream }
            | ServiceEvent::Incompatible { stream }
            | ServiceEvent::Notification { stream, .. }
            | ServiceEvent::SocketDown { stream }
            | ServiceEvent::HandshakeFailed { stream } => stream.clone(),
        };
        if !self.current_stream(&stream) {
            return Ok(());
        }
        let native = &stream.native;
        let server = &stream.server;
        match event {
            ServiceEvent::Handshaken { .. } => {
                self.observe(native, Evidence::Handshaken(server.clone()), out)?;
                if self.natives[native].recognizer.owner() == Some(server) {
                    if let Some(chat) = self.chats_for(native).first().cloned() {
                        self.snapshot(&chat);
                    }
                } else {
                    self.reconcile_candidates(native, out)?;
                }
            }
            ServiceEvent::Incompatible { .. } => {
                self.observe(native, Evidence::Incompatible(server.clone()), out)?;
                if let Some(state) = self.natives.get_mut(native)
                    && state.recognizer.owner().is_none()
                    && !state
                        .candidates
                        .iter()
                        .any(|id| !state.recognizer.is_incompatible(id))
                {
                    state.state = ChatState::Unavailable {
                        message: "Incompatible Magic Context service".into(),
                        incompatible: true,
                    };
                }
                self.publish_native(native, out)?;
            }
            ServiceEvent::HandshakeFailed { .. } => {
                self.observe(native, Evidence::HandshakeFailed(server.clone()), out)?
            }
            ServiceEvent::SocketDown { .. } => {}
            ServiceEvent::Notification {
                notification, fresh, ..
            } => {
                if !fresh || notification.session.as_deref() != Some(native) {
                    return Ok(());
                }
                let kind = notify_map::classify(&notification);
                self.observe(
                    native,
                    Evidence::Fresh {
                        server: server.clone(),
                        recomp_dialog: kind == NotificationKind::RecompDialog,
                    },
                    out,
                )?;
                if self.natives[native].recognizer.owner() != Some(server) {
                    return Ok(());
                }
                let notice = if kind == NotificationKind::RecompDialog {
                    Some(notify_map::recomp_diverted_notice())
                } else {
                    notify_map::notify_for(&kind)
                };
                if let Some((title, body)) = notice {
                    for chat in self.chats_for(native) {
                        out.write_all(wire::notify(Some(&chat), &title, &body).as_bytes())?;
                    }
                    out.flush()?;
                }
                if matches!(
                    kind,
                    NotificationKind::Toast { .. } | NotificationKind::ResultDialog { .. } | NotificationKind::Refresh
                ) && let Some(chat) = self.chats_for(native).first().cloned()
                {
                    self.snapshot(&chat);
                }
            }
        }
        Ok(())
    }
    fn current_stream(&self, stream: &StreamId) -> bool {
        self.natives
            .get(&stream.native)
            .and_then(|s| s.listeners.get(&stream.server))
            .is_some_and(|l| l.epoch == stream.epoch)
    }
    fn reconcile_candidates(&mut self, native: &str, out: &mut dyn Write) -> io::Result<()> {
        let (sole, to_query, hygiene_owner) = {
            let Some(state) = self.natives.get(native) else {
                return Ok(());
            };
            if state.pending_owners > 0
                || self.discovery_cycle > self.last_applied_discovery
                || state.recognizer.owner().is_some()
                || state.recognizer.is_conflicted()
            {
                return Ok(());
            }
            let compatible: Vec<ServerId> = state
                .candidates
                .iter()
                .filter(|id| !state.recognizer.is_incompatible(id))
                .cloned()
                .collect();
            if compatible.is_empty() {
                return Ok(());
            }
            if state.candidates.len() == 1 && compatible.len() == 1 && state.owner_failure.is_none() {
                let sole = compatible[0].clone();
                (state.recognizer.is_handshaken(&sole).then_some(sole), Vec::new(), None)
            } else {
                let to_query: Vec<ServerId> = compatible
                    .iter()
                    .filter(|id| state.recognizer.is_handshaken(id) && !state.candidate_snapshots.contains_key(*id))
                    .cloned()
                    .collect();
                let all_done = state.owner_failure.is_none()
                    && state.candidates.len() == compatible.len()
                    && compatible.iter().all(|id| {
                        state.recognizer.is_handshaken(id)
                            && matches!(state.candidate_snapshots.get(id), Some(CandidateProbe::Done { .. }))
                    });
                let hygiene_owner = if all_done {
                    let mut live = compatible.iter().filter(|id| {
                        matches!(
                            state.candidate_snapshots.get(*id),
                            Some(CandidateProbe::Done { hygiene: true })
                        )
                    });
                    match (live.next(), live.next()) {
                        (Some(only), None) => Some(only.clone()),
                        _ => None,
                    }
                } else {
                    None
                };
                (None, to_query, hygiene_owner)
            }
        };
        if let Some(server) = sole.or(hygiene_owner) {
            return self.observe(native, Evidence::Unambiguous(server), out);
        }
        let cycle = self.natives[native].cycle;
        for endpoint in to_query {
            let Some(record) = self.servers.get(&endpoint).cloned() else {
                continue;
            };
            if let Some(state) = self.natives.get_mut(native) {
                state
                    .candidate_snapshots
                    .insert(endpoint.clone(), CandidateProbe::InFlight);
            }
            let timeout = self.timeouts.rpc;
            let query_native = native.to_owned();
            let job_native = native.to_owned();
            self.job(
                Job::CandidateSnapshot {
                    native: job_native,
                    cycle,
                    endpoint,
                },
                move || {
                    JobResult::Rpc(rpc::call(
                        &record,
                        "sidebar-snapshot",
                        &json!({"sessionId": query_native}),
                        timeout,
                    ))
                },
            );
        }
        Ok(())
    }
    fn execute_plan(
        &mut self,
        chat: &str,
        request: u64,
        plan: CommandPlan,
        ticket: Option<Ticket>,
        out: &mut dyn Write,
    ) -> io::Result<()> {
        match plan {
            CommandPlan::Done { ok, message } => Self::result(out, request, ok, message.as_deref()),
            CommandPlan::Call { method, params, reply } => {
                let Some(ticket) = ticket.or_else(|| self.ticket(chat)) else {
                    return Self::result(out, request, false, Some("Session is not live"));
                };
                if !self.valid(chat, &ticket) {
                    return Self::result(out, request, false, Some("Session or owner changed"));
                }
                let Some(record) = self.servers.get(&ticket.endpoint).cloned() else {
                    return Self::result(out, request, false, Some("Service unavailable"));
                };
                self.pending.register(request, chat, ticket.clone(), reply);
                self.observe(&ticket.native, Evidence::WorkStarted(ticket.endpoint.clone()), out)?;
                if !self.valid(chat, &ticket) {
                    self.pending.take(request);
                    self.observe(&ticket.native, Evidence::WorkFinished(ticket.endpoint), out)?;
                    return Self::result(out, request, false, Some("Session or owner changed"));
                }
                let native = ticket.native.clone();
                let endpoint = ticket.endpoint.clone();
                let timeout = self.timeouts.rpc;
                let Some(epoch) = self
                    .natives
                    .get(&native)
                    .and_then(|state| state.listeners.get(&endpoint))
                    .map(|listener| listener.epoch)
                else {
                    self.pending.take(request);
                    return Self::result(out, request, false, Some("Service unavailable"));
                };
                let job = self.job(
                    Job::Call {
                        request,
                        native,
                        endpoint,
                        epoch,
                    },
                    move || JobResult::Rpc(rpc::call(&record, method, &params, timeout)),
                );
                self.active_requests.insert(request, job);
                Ok(())
            }
        }
    }
}
fn server_id(record: &ServerRecord) -> ServerId {
    ServerId {
        instance: record.instance.clone(),
        pid: record.pid,
        port: record.port,
    }
}
impl<P: Presenter> Handler for Hub<P> {
    fn handle(&mut self, event: Event, out: &mut dyn Write) -> io::Result<Flow> {
        match event {
            Event::Host(Incoming::Initialize { protocol: 1 }) => self.discover(),
            Event::Host(Incoming::AttachSession {
                session,
                harness,
                acp_session_id,
            }) if harness == "opencode" => {
                if self.chats.get(&session) != Some(&acp_session_id) {
                    self.remove_chat(&session, out)?;
                    self.generations.bump(&session);
                    self.chats.insert(session.clone(), acp_session_id.clone());
                    if let Some(native) = acp_session_id {
                        let is_new = !self.natives.contains_key(&native);
                        self.natives
                            .entry(native.clone())
                            .or_insert_with(Native::new);
                        if is_new {
                            self.discover();
                        } else {
                            self.owner_jobs(&native);
                        }
                    }
                }
                self.publish(&session, out)?;
            }
            Event::Host(Incoming::DetachSession { session }) => self.remove_chat(&session, out)?,
            Event::Host(Incoming::InvokeCommand {
                session,
                command,
                request,
            }) => {
                let Some(view) = self.view(&session) else {
                    Self::result(out, request, false, Some("Chat is not attached"))?;
                    return Ok(Flow::Continue);
                };
                let picker = self
                    .presenter
                    .commands(&view)
                    .iter()
                    .any(|c| c.id == command && c.choice.is_some());
                if picker {
                    if let Some(ticket) = self.ticket(&session) {
                        let now = (self.clock)();
                        self.pickers.begin_picker(&session, &command, ticket, now);
                        self.publisher.begin_hold(&session, now);
                        Self::result(out, request, true, None)?;
                    } else {
                        Self::result(out, request, false, Some("Session is not live"))?;
                    }
                } else {
                    let plan = self.presenter.plan_command(&view, &command);
                    self.execute_plan(&session, request, plan, None, out)?;
                }
            }
            Event::Host(Incoming::InvokeAction {
                session,
                action,
                path,
                request,
            }) => {
                let Some(view) = self.view(&session) else {
                    Self::result(out, request, false, Some("Chat is not attached"))?;
                    return Ok(Flow::Continue);
                };
                let endpoint = match &view.state {
                    ChatState::Live { endpoint } => Some(endpoint),
                    _ => None,
                };
                let ticket = self.pickers.take_picker(
                    &session,
                    &action,
                    (self.clock)(),
                    &self.generations,
                    view.native.as_deref(),
                    endpoint,
                );
                self.publisher.end_hold(&session, out)?;
                if let Some(ticket) = ticket {
                    let plan = self.presenter.plan_action(&view, &action, &path);
                    self.execute_plan(&session, request, plan, Some(ticket), out)?;
                } else {
                    Self::result(out, request, false, Some("Picker expired or session changed"))?;
                }
            }
            Event::DiscoveryTick => self.discover(),
            Event::RefreshTick => {
                self.publisher.expire((self.clock)(), out)?;
                let natives: Vec<_> = self.natives.keys().cloned().collect();
                for native in natives {
                    if let ChatState::Live { endpoint } = &self.natives[&native].state {
                        let endpoint = endpoint.clone();
                        if let Some(capabilities) = self.capability_cache.get(&endpoint).copied() {
                            self.natives.get_mut(&native).unwrap().capabilities = capabilities;
                            self.publish_native(&native, out)?;
                        } else if self.natives[&native].probe_remaining == 0 {
                            self.begin_probes(&native, &endpoint);
                        }
                        if let Some(chat) = self.chats_for(&native).first().cloned() {
                            self.snapshot(&chat);
                        }
                    } else if self.natives[&native].pending_owners == 0
                        && self.natives[&native].recognizer.owner().is_none()
                        && !self.natives[&native].recognizer.is_conflicted()
                        && self.natives[&native]
                            .candidate_snapshots
                            .values()
                            .all(|probe| matches!(probe, CandidateProbe::Done { .. }))
                    {
                        self.natives
                            .get_mut(&native)
                            .unwrap()
                            .candidate_snapshots
                            .clear();
                        self.reconcile_candidates(&native, out)?;
                    }
                }
            }
            Event::Service(event) => self.service(event, out)?,
            Event::Completed(completion) => self.completion(completion, out)?,
            Event::HostClosed => return Ok(Flow::Stop),
            Event::Host(_) => {}
        }
        Ok(Flow::Continue)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        view::Outcome,
        wire::{Claim, Command, Node},
    };
    use std::sync::mpsc;

    struct Stub;
    impl Presenter for Stub {
        fn space(&self, view: &ChatView) -> Vec<Node> {
            let text = match view.state {
                ChatState::Unavailable { .. } => "unavailable",
                ChatState::Waiting => "waiting",
                _ => "other",
            };
            vec![Node::Text {
                text: text.into(),
                tone: wire::Tone::Normal,
                color: None,
            }]
        }
        fn commands(&self, _: &ChatView) -> Vec<Command> {
            Vec::new()
        }
        fn claims(&self, _: &ChatView) -> Vec<Claim> {
            Vec::new()
        }
        fn plan_command(&self, _: &ChatView, _: &str) -> CommandPlan {
            CommandPlan::Done {
                ok: true,
                message: None,
            }
        }
        fn plan_action(&self, _: &ChatView, _: &str, _: &[String]) -> CommandPlan {
            CommandPlan::Done {
                ok: true,
                message: None,
            }
        }
        fn map_reply(&self, _: ReplyKind, _: &RpcOutcome) -> Outcome {
            Outcome {
                ok: true,
                message: None,
                notify: None,
            }
        }
        fn capabilities_from(&self, replies: &[(&'static str, RpcOutcome)]) -> Capabilities {
            crate::commands::capabilities_from(replies)
        }
        fn probe_methods(&self) -> [&'static str; 5] {
            ["recomp", "flush", "dream", "embed", "wrapup"]
        }
    }

    #[test]
    fn unbound_chat_waits_and_unattached_command_is_answered() {
        let (tx, rx) = mpsc::channel();
        let mut hub = Hub::new(Stub, None, tx, Timeouts::for_tests());
        let mut out = Vec::new();
        hub.handle(
            Event::Host(Incoming::AttachSession {
                session: "chat".into(),
                harness: "opencode".into(),
                acp_session_id: None,
            }),
            &mut out,
        )
        .unwrap();
        assert_eq!(hub.view("chat").unwrap().state, ChatState::Waiting);
        assert!(hub.natives.is_empty());
        assert!(rx.try_recv().is_err());
        out.clear();
        hub.handle(
            Event::Host(Incoming::InvokeCommand {
                session: "missing".into(),
                command: "ctx-status".into(),
                request: 7,
            }),
            &mut out,
        )
        .unwrap();
        let result: serde_json::Value = serde_json::from_slice(&out).unwrap();
        assert_eq!(result["request"], 7);
        assert_eq!(result["ok"], false);
    }

    #[test]
    fn loss_stays_stopped_until_owner_cycle() {
        let (tx, _) = mpsc::channel();
        let mut hub = Hub::new(Stub, None, tx, Timeouts::for_tests());
        hub.chats.insert("chat".into(), Some("native".into()));
        hub.natives.insert("native".into(), Native::new());
        let mut out = Vec::new();
        hub.decision("native", Decision::Lost, &mut out).unwrap();
        assert_eq!(hub.view("chat").unwrap().state, ChatState::Stopped);
        hub.owner_jobs("native");
        assert_eq!(hub.view("chat").unwrap().state, ChatState::ServiceMissing);
    }

    #[test]
    fn socket_down_does_not_discard_recognised_owner() {
        let (tx, _) = mpsc::channel();
        let mut hub = Hub::new(Stub, None, tx.clone(), Timeouts::for_tests());
        let record = ServerRecord {
            instance: "server".into(),
            pid: 1,
            port: 0,
            token: "token".into(),
            started_at: None,
            kind: None,
            port_file: PathBuf::new(),
        };
        let endpoint = server_id(&record);
        let stream = StreamId {
            server: endpoint.clone(),
            native: "native".into(),
            epoch: 1,
        };
        let mut state = Native::new();
        state
            .recognizer
            .observe(Evidence::Handshaken(endpoint.clone()));
        state.recognizer.observe(Evidence::Fresh {
            server: endpoint.clone(),
            recomp_dialog: false,
        });
        state.state = ChatState::Live {
            endpoint: endpoint.clone(),
        };
        state.listeners.insert(
            endpoint.clone(),
            Listener {
                epoch: 1,
                handle: sink::spawn_sink(&record, "native", 1, tx),
                token: record.token,
            },
        );
        hub.natives.insert("native".into(), state);
        hub.service(ServiceEvent::SocketDown { stream }, &mut Vec::new())
            .unwrap();
        assert_eq!(hub.natives["native"].recognizer.owner(), Some(&endpoint));
        assert_eq!(
            hub.natives["native"].state,
            ChatState::Live {
                endpoint: endpoint.clone()
            }
        );
        hub.natives["native"].listeners[&endpoint].handle.close();
    }

    #[test]
    fn incompatible_owner_cycles_do_not_flicker() {
        let (tx, _) = mpsc::channel();
        let mut hub = Hub::new(Stub, None, tx.clone(), Timeouts::for_tests());
        let record = ServerRecord {
            instance: "server".into(),
            pid: 1,
            port: 0,
            token: "token".into(),
            started_at: None,
            kind: None,
            port_file: PathBuf::new(),
        };
        let endpoint = server_id(&record);
        let stream = StreamId {
            server: endpoint.clone(),
            native: "native".into(),
            epoch: 1,
        };
        let mut state = Native::new();
        state.listeners.insert(
            endpoint.clone(),
            Listener {
                epoch: 1,
                handle: sink::spawn_sink(&record, "native", 1, tx),
                token: record.token.clone(),
            },
        );
        hub.chats.insert("chat".into(), Some("native".into()));
        hub.natives.insert("native".into(), state);
        let mut out = Vec::new();
        hub.service(ServiceEvent::Incompatible { stream: stream.clone() }, &mut out)
            .unwrap();
        for cycle in 1..=2 {
            out.clear();
            let state = hub.natives.get_mut("native").unwrap();
            state.cycle = cycle;
            state.pending_owners = 1;
            state.candidates.clear();
            hub.jobs.insert(
                cycle,
                Job::Owner {
                    native: "native".into(),
                    cycle,
                    record: record.clone(),
                },
            );
            hub.completion(
                Completion {
                    meta: JobMeta { job: cycle },
                    result: JobResult::Owner(OwnerAnswer::Owner(true)),
                },
                &mut out,
            )
            .unwrap();
            assert!(matches!(
                hub.view("chat").unwrap().state,
                ChatState::Unavailable { incompatible: true, .. }
            ));
            hub.service(ServiceEvent::Incompatible { stream: stream.clone() }, &mut out)
                .unwrap();
            assert!(out.is_empty());
        }
        hub.natives["native"].listeners[&endpoint].handle.close();
    }

    #[test]
    fn transport_failure_keeps_snapshot_and_handler_error_is_shown() {
        let (tx, _) = mpsc::channel();
        let mut hub = Hub::new(Stub, None, tx, Timeouts::for_tests());
        let endpoint = ServerId {
            instance: "server".into(),
            pid: 1,
            port: 1,
        };
        hub.chats.insert("chat".into(), Some("native".into()));
        let mut state = Native::new();
        state.state = ChatState::Live {
            endpoint: endpoint.clone(),
        };
        let body = json!({"usagePercentage": 1.0, "executeThreshold": 90.0, "inputTokens": 1, "contextLimit": 100, "systemPromptTokens": 1, "docsTokens": 1, "compartmentTokens": 1, "compartmentCount": 1, "factTokens": 1, "memoryTokens": 1, "memoryBlockCount": 1, "profileTokens": 1, "conversationTokens": 1, "toolCallTokens": 1, "toolDefinitionTokens": 1, "pendingOpsCount": 1, "memoryCount": 1});
        state.snapshot = Some(snapshot::parse(&body).unwrap());
        hub.natives.insert("native".into(), state);
        let ticket = hub.generations.ticket("chat", "native", &endpoint);
        let mut out = Vec::new();
        for (job, reply) in [
            (1, RpcOutcome::Unavailable("timeout".into())),
            (
                2,
                RpcOutcome::Error {
                    message: "handler".into(),
                    not_found: false,
                },
            ),
            (3, RpcOutcome::Invalid("malformed".into())),
        ] {
            hub.jobs.insert(
                job,
                Job::Snapshot {
                    session: "chat".into(),
                    ticket: ticket.clone(),
                },
            );
            hub.snapshots.insert("native".into(), (job, false));
            hub.completion(
                Completion {
                    meta: JobMeta { job },
                    result: JobResult::Rpc(reply),
                },
                &mut out,
            )
            .unwrap();
            let state = &hub.natives["native"];
            assert!(state.snapshot.is_some());
            if job == 1 {
                assert_eq!(state.error, None);
            } else if job == 2 {
                assert_eq!(
                    state.error,
                    Some(snapshot::SnapshotError::ServiceError("handler".into()))
                );
            } else {
                assert_eq!(
                    state.error,
                    Some(snapshot::SnapshotError::Incompatible("malformed".into()))
                );
            }
        }
    }

    fn record() -> ServerRecord {
        ServerRecord {
            instance: "server".into(),
            pid: 1,
            port: 1,
            token: "token".into(),
            started_at: None,
            kind: None,
            port_file: PathBuf::new(),
        }
    }

    #[test]
    fn discovery_applies_completed_scans_in_order_of_completion() {
        let (tx, _) = mpsc::channel();
        let mut hub = Hub::new(Stub, None, tx, Timeouts::for_tests());
        hub.discovery_cycle = 2;
        for cycle in [1, 2, 3] {
            hub.jobs
                .insert(cycle, Job::Discovery(if cycle == 3 { 1 } else { cycle }));
        }
        let mut out = Vec::new();
        hub.completion(
            Completion {
                meta: JobMeta { job: 1 },
                result: JobResult::Discovery(vec![record()]),
            },
            &mut out,
        )
        .unwrap();
        assert_eq!(hub.servers.len(), 1);
        hub.completion(
            Completion {
                meta: JobMeta { job: 2 },
                result: JobResult::Discovery(vec![]),
            },
            &mut out,
        )
        .unwrap();
        hub.completion(
            Completion {
                meta: JobMeta { job: 3 },
                result: JobResult::Discovery(vec![record()]),
            },
            &mut out,
        )
        .unwrap();
        assert!(hub.servers.is_empty());
    }

    #[test]
    fn snapshots_coalesce_and_ignore_obsolete_completion() {
        let (tx, _) = mpsc::channel();
        let mut hub = Hub::new(Stub, None, tx, Timeouts::for_tests());
        let record = record();
        let endpoint = server_id(&record);
        hub.servers.insert(endpoint.clone(), record);
        hub.chats.insert("chat".into(), Some("native".into()));
        let mut state = Native::new();
        state.state = ChatState::Live {
            endpoint: endpoint.clone(),
        };
        hub.natives.insert("native".into(), state);
        hub.snapshot("chat");
        hub.snapshot("chat");
        hub.snapshot("chat");
        let first = hub.snapshots["native"].0;
        assert_eq!(hub.jobs.len(), 1);
        assert!(hub.snapshots["native"].1);
        let ticket = hub.generations.ticket("chat", "native", &endpoint);
        hub.completion(
            Completion {
                meta: JobMeta { job: first },
                result: JobResult::Rpc(RpcOutcome::Unavailable("first".into())),
            },
            &mut Vec::new(),
        )
        .unwrap();
        let second = hub.snapshots["native"].0;
        assert_ne!(first, second);
        assert!(!hub.snapshots["native"].1);
        hub.jobs.insert(
            first,
            Job::Snapshot {
                session: "chat".into(),
                ticket,
            },
        );
        hub.completion(
            Completion {
                meta: JobMeta { job: first },
                result: JobResult::Rpc(RpcOutcome::Unavailable("stale".into())),
            },
            &mut Vec::new(),
        )
        .unwrap();
        assert_eq!(hub.snapshots["native"].0, second);
        assert_ne!(
            hub.natives["native"].error,
            Some(snapshot::SnapshotError::ServiceError("stale".into()))
        );
    }

    #[test]
    fn failed_probe_retries_and_not_found_is_cached() {
        let (tx, _) = mpsc::channel();
        let mut hub = Hub::new(Stub, None, tx, Timeouts::for_tests());
        let record = record();
        let endpoint = server_id(&record);
        hub.servers.insert(endpoint.clone(), record);
        let mut state = Native::new();
        state
            .recognizer
            .observe(Evidence::Handshaken(endpoint.clone()));
        state.recognizer.observe(Evidence::Fresh {
            server: endpoint.clone(),
            recomp_dialog: false,
        });
        state.state = ChatState::Live {
            endpoint: endpoint.clone(),
        };
        hub.natives.insert("native".into(), state);
        for pass in 0..3 {
            hub.begin_probes("native", &endpoint);
            let jobs: Vec<_> = hub.jobs.keys().copied().collect();
            for (index, job) in jobs.into_iter().enumerate() {
                let reply = if pass == 0 && index == 0 {
                    RpcOutcome::Unavailable("timeout".into())
                } else if pass == 1 && index == 0 {
                    RpcOutcome::Invalid("malformed".into())
                } else {
                    RpcOutcome::Error {
                        message: "missing".into(),
                        not_found: true,
                    }
                };
                hub.completion(
                    Completion {
                        meta: JobMeta { job },
                        result: JobResult::Rpc(reply),
                    },
                    &mut Vec::new(),
                )
                .unwrap();
            }
            assert_eq!(hub.capability_cache.contains_key(&endpoint), pass == 2);
            if pass < 2 {
                hub.handle(Event::RefreshTick, &mut Vec::new()).unwrap();
                assert_eq!(hub.natives["native"].probe_remaining, 5);
                hub.jobs.clear();
                hub.natives.get_mut("native").unwrap().probe_remaining = 0;
            }
        }
    }

    #[test]
    fn probe_results_propagate_and_cached_capabilities_are_adopted() {
        let (tx, _) = mpsc::channel();
        let mut hub = Hub::new(Stub, None, tx, Timeouts::for_tests());
        let record = record();
        let endpoint = server_id(&record);
        hub.servers.insert(endpoint.clone(), record);
        for native in ["first", "second"] {
            let mut state = Native::new();
            state
                .recognizer
                .observe(Evidence::Handshaken(endpoint.clone()));
            state.recognizer.observe(Evidence::Fresh {
                server: endpoint.clone(),
                recomp_dialog: false,
            });
            state.state = ChatState::Live {
                endpoint: endpoint.clone(),
            };
            hub.natives.insert(native.into(), state);
        }
        hub.begin_probes("first", &endpoint);
        let jobs: Vec<_> = hub.jobs.keys().copied().collect();
        for job in jobs {
            hub.completion(
                Completion {
                    meta: JobMeta { job },
                    result: JobResult::Rpc(RpcOutcome::Error {
                        message: "no session".into(),
                        not_found: false,
                    }),
                },
                &mut Vec::new(),
            )
            .unwrap();
        }
        assert!(hub.natives["first"].capabilities.flush && hub.natives["second"].capabilities.flush);
        hub.natives.get_mut("second").unwrap().capabilities = Capabilities::default();
        hub.handle(Event::RefreshTick, &mut Vec::new()).unwrap();
        assert!(hub.natives["second"].capabilities.flush);
        assert!(hub.jobs.is_empty());
    }

    #[test]
    fn invalid_probe_preserves_other_commands_and_retries() {
        let (tx, _) = mpsc::channel();
        let mut hub = Hub::new(Stub, None, tx, Timeouts::for_tests());
        let record = record();
        let endpoint = server_id(&record);
        hub.servers.insert(endpoint.clone(), record);
        hub.chats.insert("chat".into(), Some("native".into()));
        let mut state = Native::new();
        state
            .recognizer
            .observe(Evidence::Handshaken(endpoint.clone()));
        state.recognizer.observe(Evidence::Fresh {
            server: endpoint.clone(),
            recomp_dialog: false,
        });
        state.state = ChatState::Live {
            endpoint: endpoint.clone(),
        };
        hub.natives.insert("native".into(), state);
        hub.begin_probes("native", &endpoint);
        let jobs: Vec<_> = hub
            .jobs
            .iter()
            .map(|(id, job)| (*id, matches!(job, Job::Probe { method: "dream", .. })))
            .collect();
        for (job, invalid) in jobs {
            let reply = if invalid {
                RpcOutcome::Invalid("bad reply".into())
            } else {
                RpcOutcome::Error {
                    message: "no session".into(),
                    not_found: false,
                }
            };
            hub.completion(
                Completion {
                    meta: JobMeta { job },
                    result: JobResult::Rpc(reply),
                },
                &mut Vec::new(),
            )
            .unwrap();
        }
        let view = hub.view("chat").unwrap();
        assert!(view.capabilities.flush && !view.capabilities.dream);
        assert!(
            crate::commands::claim_list(&view)
                .iter()
                .any(|claim| claim.command == "ctx-flush")
        );
        assert!(!hub.capability_cache.contains_key(&endpoint));
        hub.handle(Event::RefreshTick, &mut Vec::new()).unwrap();
        assert_eq!(hub.natives["native"].probe_remaining, 5);
    }

    #[test]
    fn incompatible_candidate_does_not_override_compatible_candidate() {
        let (tx, _) = mpsc::channel();
        let mut hub = Hub::new(Stub, None, tx.clone(), Timeouts::for_tests());
        let record = record();
        let endpoint = server_id(&record);
        let other = ServerId {
            instance: "other".into(),
            pid: 2,
            port: 2,
        };
        let stream = StreamId {
            native: "native".into(),
            server: endpoint.clone(),
            epoch: 1,
        };
        let mut state = Native::new();
        state.candidates = vec![endpoint.clone(), other.clone()];
        state.listeners.insert(
            endpoint.clone(),
            Listener {
                epoch: 1,
                handle: sink::spawn_sink(&record, "native", 1, tx),
                token: record.token.clone(),
            },
        );
        hub.natives.insert("native".into(), state);
        hub.service(ServiceEvent::Incompatible { stream: stream.clone() }, &mut Vec::new())
            .unwrap();
        assert_eq!(hub.natives["native"].state, ChatState::Waiting);
        hub.natives
            .get_mut("native")
            .unwrap()
            .recognizer
            .observe(Evidence::Incompatible(other));
        hub.service(ServiceEvent::Incompatible { stream }, &mut Vec::new())
            .unwrap();
        assert!(matches!(
            hub.natives["native"].state,
            ChatState::Unavailable { incompatible: true, .. }
        ));
        hub.natives["native"].listeners[&endpoint].handle.close();
    }

    #[test]
    fn owner_failures_preserve_listener_and_classify_unavailable() {
        let (tx, _) = mpsc::channel();
        let mut hub = Hub::new(Stub, None, tx.clone(), Timeouts::for_tests());
        let record = record();
        let endpoint = server_id(&record);
        let mut state = Native::new();
        state
            .recognizer
            .observe(Evidence::Handshaken(endpoint.clone()));
        state.recognizer.observe(Evidence::Fresh {
            server: endpoint.clone(),
            recomp_dialog: false,
        });
        state.state = ChatState::Live {
            endpoint: endpoint.clone(),
        };
        state.listeners.insert(
            endpoint.clone(),
            Listener {
                epoch: 1,
                handle: sink::spawn_sink(&record, "native", 1, tx),
                token: record.token.clone(),
            },
        );
        hub.natives.insert("native".into(), state);
        for (job, answer) in [
            (1, OwnerAnswer::Unavailable("timeout".into())),
            (2, OwnerAnswer::Unauthorized),
        ] {
            let state = hub.natives.get_mut("native").unwrap();
            state.cycle = job;
            state.pending_owners = 1;
            hub.jobs.insert(
                job,
                Job::Owner {
                    native: "native".into(),
                    cycle: job,
                    record: record.clone(),
                },
            );
            hub.completion(
                Completion {
                    meta: JobMeta { job },
                    result: JobResult::Owner(answer),
                },
                &mut Vec::new(),
            )
            .unwrap();
            assert_eq!(hub.natives["native"].recognizer.owner(), Some(&endpoint));
            assert!(hub.natives["native"].listeners.contains_key(&endpoint));
        }
        hub.natives["native"].listeners[&endpoint].handle.close();
        hub.natives.insert("native".into(), Native::new());
        for (job, answer, incompatible, message) in [
            (3, OwnerAnswer::Unavailable("timeout".into()), false, "timeout"),
            (4, OwnerAnswer::Unauthorized, false, "Service access denied"),
            (5, OwnerAnswer::Incompatible("malformed".into()), true, "malformed"),
        ] {
            let state = hub.natives.get_mut("native").unwrap();
            state.cycle = job;
            state.pending_owners = 1;
            state.owner_failure = None;
            hub.jobs.insert(
                job,
                Job::Owner {
                    native: "native".into(),
                    cycle: job,
                    record: record.clone(),
                },
            );
            hub.completion(
                Completion {
                    meta: JobMeta { job },
                    result: JobResult::Owner(answer),
                },
                &mut Vec::new(),
            )
            .unwrap();
            assert_eq!(
                hub.natives["native"].state,
                ChatState::Unavailable {
                    message: message.into(),
                    incompatible
                }
            );
        }
    }
}
